// Millow — tek mikrofon akışı, WebRTC VAD ve WAV dönüşümü.
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use parking_lot::Mutex;
use rubato::Resampler;
use std::{sync::Arc, time::Instant};
use webrtc_vad::{SampleRate, Vad, VadMode};

// Sürekli arka plan gürültüsü konuşma sayılırsa belleğin büyümesini sınırla.
// 48 kHz mono i16 için yaklaşık 16,5 MiB. Elle kayıt bu sınıra tabi değil.
const MAX_WAKE_SECONDS: usize = 180;

// fvad yalnızca InputBuffer kilidiyle, aynı anda tek yerden kullanılır.
struct SendVad(Vad);
unsafe impl Send for SendVad {}

/// Örnekler ve bu örneklere ait VAD kararı tek kilit altında tutulur.
struct InputBuffer {
    samples: Vec<i16>,
    rate: u32,
    vad: SendVad,
    frame_size: usize,
    pending: Vec<i16>,
    last_voice: Instant,
    voice_activity_count: u64,
    over_limit: bool,
    noise_tolerance: f32,
    failed: bool,
}

impl InputBuffer {
    fn new(rate: u32) -> Self {
        let vad_rate = SampleRate::try_from(rate as i32).unwrap_or(SampleRate::Rate48kHz);
        let frame_size = (rate as usize / 100).max(1);
        Self {
            samples: Vec::new(),
            rate,
            vad: SendVad(Vad::new_with_rate_and_mode(vad_rate, VadMode::Aggressive)),
            frame_size,
            pending: Vec::with_capacity(frame_size),
            last_voice: Instant::now(),
            voice_activity_count: 0,
            over_limit: false,
            noise_tolerance: 0.15,
            failed: false,
        }
    }

    fn push(&mut self, mono: impl Iterator<Item = i16>) {
        for sample in mono {
            self.samples.push(sample);
            self.pending.push(sample);
            if self.pending.len() != self.frame_size {
                continue;
            }
            // 44,1 kHz gibi hızlarda genlik tek başına konuşma kanıtı olamaz.
            // Yalnız VAD için 10 ms'lik çerçeveyi 48 kHz'e örnekle.
            // Asıl kayıt orijinal hızında kalır, WAV dönüşümü rubato ile yapılır.
            let mut converted = [0i16; 480];
            let native = matches!(self.rate, 8_000 | 16_000 | 32_000 | 48_000);
            let frame = if native {
                self.pending.as_slice()
            } else {
                for (i, out) in converted.iter_mut().enumerate() {
                    let pos = i * self.frame_size;
                    let left = pos / 480;
                    let right = (left + 1).min(self.frame_size - 1);
                    let fraction = (pos % 480) as i32;
                    *out = ((self.pending[left] as i32 * (480 - fraction)
                        + self.pending[right] as i32 * fraction)
                        / 480) as i16;
                }
                &converted[..]
            };
            // Desteklenmeyen hızlarda önceki gürültü eşiği ek filtre olarak kalır.
            let loud = native
                || self
                    .pending
                    .iter()
                    .any(|s| s.unsigned_abs() > (self.noise_tolerance * 32767.0) as u16);
            if self.vad.0.is_voice_segment(frame).unwrap_or(false) && loud {
                self.last_voice = Instant::now();
                self.voice_activity_count += 1;
            }
            self.pending.clear();
        }
    }

    /// Watchdog kararı ve tamponu ayırma aynı VAD anlık görüntüsüne aittir.
    fn poll(&mut self, background: bool, silence: f64, auto_stop: f64) -> Poll {
        let quiet = self.last_voice.elapsed().as_secs_f64();
        let rate = self.rate as usize;
        let duration = self.samples.len() as f64 / rate as f64;
        if background {
            if self.voice_activity_count == 0 {
                // Uzun sessizlikte yalnızca başlangıç hecelerini koruyacak ön pay.
                if self.samples.len() > rate / 2 {
                    self.samples.drain(..self.samples.len() - rate / 3);
                }
                return Poll::Waiting;
            }
            if self.samples.len() >= rate * MAX_WAKE_SECONDS || self.over_limit {
                // Uzun konuşmayı ortadan kesip sonradan geçen "Milov"u
                // yeni bir komuta dönüştürme. İlk gerçek duraklamayı bekle.
                self.samples.clear();
                self.over_limit = true;
                if quiet >= 1.0 {
                    self.drain();
                    return Poll::Discard;
                }
                return Poll::Waiting;
            }
        }
        if self.voice_activity_count > 0
            && duration >= 0.25
            && quiet >= crate::adaptive_flush_silence(duration, silence)
        {
            return Poll::Ready(self.drain());
        }
        if !background && quiet >= auto_stop {
            return Poll::AutoStop;
        }
        Poll::Waiting
    }

    fn drain(&mut self) -> Vec<i16> {
        self.voice_activity_count = 0;
        self.over_limit = false;
        self.pending.clear();
        std::mem::take(&mut self.samples)
    }
}

pub enum Poll {
    Waiting,
    Ready(Vec<i16>),
    Discard,
    AutoStop,
}

pub struct AudioEngine {
    buffer: Arc<Mutex<InputBuffer>>,
    active_stream: Option<cpal::Stream>,
}

impl AudioEngine {
    pub fn new() -> Self {
        Self {
            buffer: Arc::new(Mutex::new(InputBuffer::new(16000))),
            active_stream: None,
        }
    }

    pub fn get_actual_sample_rate(&self) -> u32 {
        self.buffer.lock().rate
    }

    pub fn start_recording(&mut self, noise_tolerance: f32) -> Result<(), String> {
        if self.active_stream.is_some() {
            return Err("Zaten kayıt yapılıyor".into());
        }
        let device = cpal::default_host()
            .default_input_device()
            .ok_or("Mikrofon bulunamadı")?;
        let input = device
            .default_input_config()
            .map_err(|e| format!("Mikrofon yapılandırması alınamadı: {e}"))?;
        let config = input.config();
        let channels = config.channels as usize;
        let buffer = Arc::new(Mutex::new(InputBuffer::new(config.sample_rate.0)));
        buffer.lock().noise_tolerance = noise_tolerance;
        let callback = Arc::clone(&buffer);
        let error_buffer = Arc::clone(&buffer);
        let failed = move |_| error_buffer.lock().failed = true;
        let stream = match input.sample_format() {
            cpal::SampleFormat::I16 => device.build_input_stream(
                &config,
                move |data: &[i16], _| callback.lock().push(data.iter().step_by(channels).copied()),
                failed,
                None,
            ),
            cpal::SampleFormat::F32 => device.build_input_stream(
                &config,
                move |data: &[f32], _| {
                    callback
                        .lock()
                        .push(data.iter().step_by(channels).map(|s| (s * 32767.0) as i16))
                },
                failed,
                None,
            ),
            format => return Err(format!("Desteklenmeyen ses formatı: {format:?}")),
        }
        .map_err(|e| format!("Ses akışı oluşturulamadı: {e}"))?;
        stream
            .play()
            .map_err(|e| format!("Akış başlatılamadı: {e}"))?;
        // play başarısız olursa akış açık görünmez, sonraki deneme serbesttir.
        self.buffer = buffer;
        self.active_stream = Some(stream);
        Ok(())
    }

    /// Akış açık kalırken basılı tutma ve arka plan arasında yalıtılmış
    /// bir sınır oluştur. WebRTC'nin iç geçmişi de eski kayıttan taşınmaz.
    pub fn boundary(&mut self, keep_open: bool) -> Vec<i16> {
        if !keep_open {
            self.active_stream = None;
        }
        let mut buffer = self.buffer.lock();
        let mut next = InputBuffer::new(buffer.rate);
        next.noise_tolerance = buffer.noise_tolerance;
        next.failed = buffer.failed;
        std::mem::replace(&mut *buffer, next).samples
    }

    pub fn poll(&self, background: bool, config: &crate::config::MillowConfig) -> Poll {
        let mut buffer = self.buffer.lock();
        buffer.noise_tolerance = config.noise_tolerance;
        buffer.poll(
            background,
            config.silence_duration as f64,
            config.auto_stop_duration as f64,
        )
    }

    #[cfg(test)]
    pub fn feed(&self, samples: &[i16], quiet_for: std::time::Duration) {
        let mut buffer = self.buffer.lock();
        buffer.push(samples.iter().copied());
        buffer.last_voice -= quiet_for;
    }

    pub fn failed(&self) -> bool {
        self.buffer.lock().failed
    }

    pub fn trim_tail(samples: &mut Vec<i16>, rate: u32) {
        let rate = rate as usize;
        let tail = rate * 120 / 1000;
        if samples.len() > rate * 400 / 1000 + tail {
            samples.truncate(samples.len() - tail);
        }
    }

    pub fn is_silent(samples: &[i16]) -> bool {
        if samples.is_empty() {
            return true;
        }
        let peak = samples.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        let energy = samples.iter().map(|&s| (s as f64).powi(2)).sum::<f64>();
        peak < 400 && (energy / samples.len() as f64).sqrt() < 200.0
    }

    /// PCM örneklerini WAV bytes'a çevir (16kHz mono çıktı)
    pub fn samples_to_wav(samples: &[i16], source_rate: u32) -> Result<Vec<u8>, String> {
        let target_rate: u32 = 16000;

        let final_samples = if source_rate != target_rate && source_rate > 0 {
            let f32_samples: Vec<f32> = samples.iter().map(|&s| s as f32 / 32768.0).collect();

            let params = rubato::SincInterpolationParameters {
                sinc_len: 64,
                f_cutoff: 0.95,
                oversampling_factor: 32,
                interpolation: rubato::SincInterpolationType::Linear,
                window: rubato::WindowFunction::BlackmanHarris2,
            };

            let ratio = target_rate as f64 / source_rate as f64;
            let chunk_size = 1024;
            let mut resampler = rubato::SincFixedIn::<f32>::new(
                ratio, 1.0, params, chunk_size, 1, // 1 channel
            )
            .map_err(|e| format!("Resampler başlatılamadı: {:?}", e))?;

            let output_delay = resampler.output_delay();
            let input_delay = (output_delay as f64 / ratio) as usize;

            // Gecikmeyi kurtarmak için sonuna sessizlik ekliyoruz
            let mut padded_samples = f32_samples;
            padded_samples.resize(padded_samples.len() + input_delay, 0.0);

            // chunk_size katı olacak şekilde sıfırlarla tamamlıyoruz
            let rem = padded_samples.len() % chunk_size;
            if rem > 0 {
                padded_samples.resize(padded_samples.len() + (chunk_size - rem), 0.0);
            }

            let mut output_samples = Vec::new();
            let mut input_buffer = vec![vec![0.0f32; chunk_size]; 1];

            let mut pos = 0;
            while pos < padded_samples.len() {
                input_buffer[0].copy_from_slice(&padded_samples[pos..pos + chunk_size]);
                let processed = resampler
                    .process(&input_buffer, None)
                    .map_err(|e| format!("Resampling hatası: {:?}", e))?;
                output_samples.extend_from_slice(&processed[0]);
                pos += chunk_size;
            }

            let target_len = (samples.len() as f64 * ratio) as usize;
            let mut final_resampled = Vec::with_capacity(target_len);

            // Gecikmeyi telafi edip target_len kadarını alıyoruz
            let start_idx = output_delay;
            let end_idx = start_idx + target_len;

            if output_samples.len() >= end_idx {
                for &s in &output_samples[start_idx..end_idx] {
                    let s_val = s as f32;
                    final_resampled.push((s_val * 32767.0).clamp(-32768.0, 32767.0) as i16);
                }
            } else {
                for &s in output_samples.iter().skip(start_idx) {
                    let s_val = s as f32;
                    final_resampled.push((s_val * 32767.0).clamp(-32768.0, 32767.0) as i16);
                }
            }

            final_resampled
        } else {
            samples.to_vec()
        };

        let mut cursor = std::io::Cursor::new(Vec::new());
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: target_rate,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };

        let mut writer = hound::WavWriter::new(&mut cursor, spec)
            .map_err(|e| format!("WAV yazıcı oluşturulamadı: {}", e))?;

        for &sample in &final_samples {
            writer
                .write_sample(sample)
                .map_err(|e| format!("Örnek yazılamadı: {}", e))?;
        }

        writer
            .finalize()
            .map_err(|e| format!("WAV sonlandırılamadı: {}", e))?;

        Ok(cursor.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_requires_vad_and_a_real_pause_even_after_long_silence() {
        let mut buffer = InputBuffer::new(16000);
        buffer.last_voice -= std::time::Duration::from_secs(3600);
        buffer.samples = vec![1000; 32000]; // RMS yeterli olsa bile VAD onayı yok
        assert!(matches!(buffer.poll(true, 0.7, 30.0), Poll::Waiting));
        assert!(buffer.samples.len() <= 8000);
        buffer.voice_activity_count = 1;
        buffer.last_voice = Instant::now();
        assert!(matches!(buffer.poll(true, 0.7, 30.0), Poll::Waiting));
        buffer.last_voice -= std::time::Duration::from_secs(2);
        assert!(matches!(buffer.poll(true, 0.7, 30.0), Poll::Ready(_)));
        buffer.samples = vec![500; 16000];
        assert!(matches!(buffer.poll(true, 0.7, 30.0), Poll::Waiting));
        buffer.last_voice -= std::time::Duration::from_secs(40);
        assert!(matches!(buffer.poll(false, 0.7, 30.0), Poll::AutoStop));
    }

    #[test]
    fn oversized_wake_speech_is_discarded_through_the_next_pause() {
        let mut buffer = InputBuffer::new(16000);
        buffer.samples = vec![700; 16000 * MAX_WAKE_SECONDS];
        buffer.voice_activity_count = 5;
        assert!(matches!(buffer.poll(true, 0.7, 30.0), Poll::Waiting));
        assert!(buffer.samples.is_empty());
        buffer.samples = vec![700; 8000];
        buffer.last_voice -= std::time::Duration::from_secs(2);
        assert!(matches!(buffer.poll(true, 0.7, 30.0), Poll::Discard));
        assert_eq!(buffer.voice_activity_count, 0);
    }

    #[test]
    fn manual_boundary_resets_previous_samples_and_vad() {
        let mut engine = AudioEngine::new();
        engine.buffer.lock().push([10, 20, 30].into_iter());
        engine.buffer.lock().voice_activity_count = 1;
        assert_eq!(engine.boundary(true), [10, 20, 30]);
        assert_eq!(engine.buffer.lock().voice_activity_count, 0);
        assert!(engine.buffer.lock().pending.is_empty());
        engine.buffer.lock().push([99].into_iter());
        assert_eq!(engine.boundary(true), [99]);
        assert!(engine.boundary(false).is_empty());
    }

    #[test]
    fn rms_peak_and_full_scale_negative_samples() {
        assert!(AudioEngine::is_silent(&[]));
        assert!(AudioEngine::is_silent(&[199; 400]));
        assert!(!AudioEngine::is_silent(&[200; 400]));
        assert!(!AudioEngine::is_silent(&[0, 0, 0, 0, -400]));
        assert!(!AudioEngine::is_silent(&[i16::MIN]));
    }

    #[test]
    fn vad_sees_complete_frames_across_callbacks_at_device_rates() {
        for rate in [8_000, 16_000, 32_000, 44_100, 48_000] {
            let mut buffer = InputBuffer::new(rate);
            buffer.push(std::iter::repeat_n(0, rate as usize));
            assert_eq!(buffer.voice_activity_count, 0);
            let samples = (0..rate / 2)
                .map(|i| (12000.0 * (i as f32 * 1500.0 / rate as f32).sin()) as i16)
                .collect::<Vec<_>>();
            for chunk in samples.chunks(173) {
                buffer.push(chunk.iter().copied());
            }
            assert!(buffer.voice_activity_count > 0, "{rate}");
            let full = buffer.drain();
            assert_eq!(&full[rate as usize..], &samples);
            assert!(buffer.pending.is_empty());
            assert!(buffer.drain().is_empty());
        }
    }
}

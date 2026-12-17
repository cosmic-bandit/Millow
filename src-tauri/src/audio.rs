// Millow — tek mikrofon akışı, WebRTC VAD ve WAV dönüşümü.
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use parking_lot::Mutex;
use rubato::Resampler;
use std::{sync::Arc, time::Instant};
use webrtc_vad::{SampleRate, Vad, VadMode};

// macOS'ta CoreAudio akışının tek sahibi AudioEngine'dir.
struct StreamHolder {
    _stream: cpal::Stream,
}
unsafe impl Send for StreamHolder {}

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
            let frame = if matches!(self.rate, 8_000 | 16_000 | 32_000 | 48_000) {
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
            if self.vad.0.is_voice_segment(frame).unwrap_or(false) {
                self.last_voice = Instant::now();
                self.voice_activity_count += 1;
            }
            self.pending.clear();
        }
    }

    fn drain(&mut self) -> Vec<i16> {
        self.pending.clear();
        std::mem::take(&mut self.samples)
    }
}

pub struct AudioEngine {
    buffer: Arc<Mutex<InputBuffer>>,
    active_stream: Option<StreamHolder>,
}

impl AudioEngine {
    pub fn new(_sample_rate: u32) -> Self {
        Self {
            buffer: Arc::new(Mutex::new(InputBuffer::new(16000))),
            active_stream: None,
        }
    }

    pub fn get_actual_sample_rate(&self) -> u32 {
        self.buffer.lock().rate
    }

    pub fn start_recording(&mut self) -> Result<(), String> {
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
        let callback = Arc::clone(&buffer);
        let failed = |err| eprintln!("Ses akışı hatası: {err}");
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
        self.active_stream = Some(StreamHolder { _stream: stream });
        Ok(())
    }

    pub fn stop_recording(&mut self) -> Vec<i16> {
        self.active_stream = None;
        let mut buffer = self.buffer.lock();
        let mut samples = buffer.drain();
        // Kısa komutlarda tuş bırakma sesini kes, en az 400 ms kalsın.
        let rate = buffer.rate as usize;
        let tail = rate * 120 / 1000;
        if samples.len() > rate * 400 / 1000 + tail {
            samples.truncate(samples.len() - tail);
        }
        samples
    }

    pub fn drain_samples(&self) -> Vec<i16> {
        self.buffer.lock().drain()
    }

    pub fn samples_len(&self) -> usize {
        self.buffer.lock().samples.len()
    }

    pub fn seconds_since_voice(&self) -> f64 {
        self.buffer.lock().last_voice.elapsed().as_secs_f64()
    }

    pub fn voice_activity_count(&self) -> u64 {
        self.buffer.lock().voice_activity_count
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

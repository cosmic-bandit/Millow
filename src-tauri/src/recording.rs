// Tek mikrofon sahibi. Tuş ve arayüz olayları geldikleri sırada işlenir.
// Ağ gecikmesi ne tuş bırakmayı ne de mikrofonu kapatmayı engeller.
use crate::audio::{AudioEngine, Poll};
use crate::transcriber::{GeminiTranscriber, TranscribeMode, TranscribeResult, WakeInput};
use crate::{
    build_context, configured_transcribe_mode, get_active_app, is_unknown_command, notify, typer,
    AppState, APP_HANDLE,
};
use parking_lot::{Condvar, Mutex};
use std::collections::VecDeque;
use std::sync::{atomic::Ordering, mpsc, Arc};
use std::time::{Duration, Instant};
use tauri::Emitter;
use tokio::sync::oneshot;

type Reply<T> = oneshot::Sender<Result<T, String>>;

pub enum Input {
    Press,
    Release,
    Toggle,
    Start(Reply<()>),
    Finish(Reply<TranscribeResult>),
    SetWake(bool, Option<Reply<()>>),
    StopWake(u64, &'static str, mpsc::Sender<()>),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Idle,
    Wake,
    Hold,
    Toggle,
    Ui,
}

impl Mode {
    fn manual(self) -> bool {
        matches!(self, Self::Hold | Self::Toggle | Self::Ui)
    }
}

enum Destination {
    Wake(u64),
    Segment,
    Paste(Option<String>),
    Ui(Reply<TranscribeResult>),
}

struct Job {
    samples: Vec<i16>,
    rate: u32,
    mode: TranscribeMode,
    destination: Destination,
}

/// Birikmiş arka plan parçaları tuşla kaydı engellememeli.
#[derive(Default)]
struct Pending {
    queue: Mutex<VecDeque<Job>>,
    ready: Condvar,
}

impl Pending {
    fn next(&self) -> Job {
        let mut queue = self.queue.lock();
        loop {
            if let Some(job) = queue.pop_front() {
                return job;
            }
            self.ready.wait(&mut queue);
        }
    }

    fn push(&self, job: Job) -> Result<(), Destination> {
        let mut queue = self.queue.lock();
        if queue.len() >= 3 {
            return Err(job.destination);
        }
        queue.push_back(job);
        self.ready.notify_one();
        Ok(())
    }

    fn clear_wake(&self) {
        self.queue
            .lock()
            .retain(|job| !matches!(job.destination, Destination::Wake(_)));
    }
}

struct Capture {
    state: Arc<AppState>,
    audio: AudioEngine,
    mode: Mode,
    target: Option<String>,
    jobs: Arc<Pending>,
    publish: Box<dyn Fn(bool)>,
    persist: fn(&crate::MillowConfig) -> Result<(), String>,
}

pub fn start(
    state: Arc<AppState>,
    inputs: mpsc::Receiver<Input>,
    stop_menu: tauri::menu::MenuItem<tauri::Wry>,
) {
    // Sınırlı kuyruk. Aynı anda tek transkripsiyon ve tek yapıştırma.
    let jobs = Arc::new(Pending::default());
    let pending = jobs.clone();
    let worker = state.clone();
    std::thread::spawn(move || loop {
        process(&worker, pending.next());
    });
    std::thread::spawn(move || {
        let mut capture = Capture {
            state,
            audio: AudioEngine::new(),
            mode: Mode::Idle,
            target: None,
            jobs,
            publish: Box::new(move |active| {
                let _ = stop_menu.set_enabled(active);
                if let Some(handle) = APP_HANDLE.get() {
                    let _ = handle.emit("wakeword-changed", active);
                }
            }),
            persist: crate::MillowConfig::try_save,
        };
        let resume = capture.state.config.lock().wakeword_enabled;
        if resume {
            capture.handle(Input::SetWake(true, None));
        }
        loop {
            let input = if capture.mode == Mode::Idle {
                inputs
                    .recv()
                    .map_err(|_| mpsc::RecvTimeoutError::Disconnected)
            } else {
                inputs.recv_timeout(Duration::from_millis(100))
            };
            match input {
                Ok(event) => capture.handle(event),
                Err(mpsc::RecvTimeoutError::Timeout) => capture.watchdog(),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });
}

impl Capture {
    fn transition(&mut self, next: Mode) {
        self.mode = next;
        self.state
            .manual_active
            .store(next.manual(), Ordering::Release);
        // Eski dinleme oturumuna ait bekleyen sonuçlar kullanılamaz.
        self.state.wake_epoch.fetch_add(1, Ordering::AcqRel);
        self.jobs.clear_wake();
    }

    fn handle(&mut self, input: Input) {
        let result = match input {
            Input::Press if !self.mode.manual() => self.begin(Mode::Hold),
            Input::Release if self.mode == Mode::Hold => self.finish(None),
            Input::Toggle if self.mode == Mode::Toggle => self.finish(None),
            Input::Toggle if !self.mode.manual() => self.begin(Mode::Toggle),
            Input::Start(reply) => {
                let _ = reply.send(self.begin(Mode::Ui));
                return;
            }
            Input::Finish(reply) => {
                if self.mode != Mode::Ui {
                    let _ = reply.send(Err("Arayüzden başlatılmış kayıt yok".into()));
                    return;
                }
                self.finish(Some(reply))
            }
            Input::SetWake(enabled, reply) => {
                let result = self.set_wake(enabled);
                if let Some(reply) = reply {
                    let _ = reply.send(result);
                    return;
                }
                result
            }
            Input::StopWake(epoch, reason, ack) => {
                if self.mode != Mode::Wake || !current(&self.state, epoch) {
                    return;
                }
                let result = self.set_wake(false);
                let _ = ack.send(());
                if APP_HANDLE.get().is_some() {
                    notify("Uyandırma Kelimesi", reason);
                }
                result
            }
            _ => return, // Tekrarlanan keydown veya gecikmiş keyup.
        };
        if let Err(error) = result {
            notify("Millow", &error);
        }
    }

    fn set_wake(&mut self, enabled: bool) -> Result<(), String> {
        let started = if enabled { self.enable_wake() } else { Ok(()) };
        let active = enabled && started.is_ok();
        if !active && self.mode == Mode::Wake {
            self.transition(Mode::Idle);
            self.audio.boundary(false);
        }
        // Elle kayıt sırasında yalnızca kayıt bitimindeki dönüş hedefi değişir.
        let saved = {
            let mut config = self.state.config.lock();
            if config.wakeword_enabled == active {
                Ok(())
            } else {
                config.wakeword_enabled = active;
                (self.persist)(&config)
            }
        };
        if active && saved.is_err() {
            if self.mode == Mode::Wake {
                self.transition(Mode::Idle);
                self.audio.boundary(false);
            }
            self.state.config.lock().wakeword_enabled = false;
        }
        let active = active && saved.is_ok();
        (self.publish)(active);
        started.and(saved)
    }

    fn enable_wake(&mut self) -> Result<(), String> {
        if crate::secrets::get_secret(crate::secrets::SecretKind::Groq)?.is_none() {
            return Err("Uyandırma kelimesi için önce Groq anahtarını kaydedin.".into());
        }
        if self.mode == Mode::Idle {
            let noise = self.state.config.lock().noise_tolerance;
            self.audio.start_recording(noise)?;
            self.transition(Mode::Wake);
        }
        Ok(())
    }

    fn begin(&mut self, mode: Mode) -> Result<(), String> {
        if self.mode.manual() {
            return Err("Zaten kayıt yapılıyor".into());
        }
        if self.mode == Mode::Wake {
            self.audio.boundary(true);
        } else {
            let noise = self.state.config.lock().noise_tolerance;
            self.audio.start_recording(noise)?;
        }
        self.transition(mode);
        self.target = if mode != Mode::Ui && APP_HANDLE.get().is_some() {
            get_active_app()
        } else {
            None
        };
        if mode == Mode::Toggle {
            notify("Kayıt", "Konuşma bitince yazar, sessizlikte kapanır");
        }
        Ok(())
    }

    fn end_manual(&mut self) -> Vec<i16> {
        let resume = self.state.config.lock().wakeword_enabled;
        let samples = self.audio.boundary(resume);
        self.transition(if resume { Mode::Wake } else { Mode::Idle });
        samples
    }

    fn finish(&mut self, reply: Option<Reply<TranscribeResult>>) -> Result<(), String> {
        let mut samples = self.end_manual();
        AudioEngine::trim_tail(&mut samples, self.audio.get_actual_sample_rate());
        let destination = match reply {
            Some(reply) => Destination::Ui(reply),
            None => Destination::Paste(self.target.take()),
        };
        self.enqueue(samples, destination)
    }

    fn watchdog(&mut self) {
        if self.audio.failed() {
            self.transition(Mode::Idle);
            self.audio.boundary(false);
            let _ = self.set_wake(false);
            notify("Mikrofon", "Ses akışı kesildi. Mikrofonu kontrol edin.");
            return;
        }
        if !matches!(self.mode, Mode::Wake | Mode::Toggle) {
            return;
        }
        let background = self.mode == Mode::Wake;
        let poll = self.audio.poll(background, &self.state.config.lock());
        match poll {
            Poll::Ready(samples) => {
                let destination = if background {
                    Destination::Wake(self.state.wake_epoch.load(Ordering::Acquire))
                } else {
                    Destination::Segment
                };
                if let Err(error) = self.enqueue(samples, destination) {
                    notify("Millow", &error);
                }
            }
            Poll::AutoStop => {
                // Watchdog konuşmayı zaten ayırdı. VAD onaysız kuyruğu gönderme.
                self.end_manual();
                self.target = None;
                notify("Sessizlik", "Kayıt otomatik durduruldu");
            }
            Poll::Discard => println!("🔇 segment atıldı"),
            Poll::Waiting => {}
        }
    }

    fn enqueue(&self, samples: Vec<i16>, destination: Destination) -> Result<(), String> {
        if AudioEngine::is_silent(&samples) {
            if let Destination::Ui(reply) = destination {
                let _ = reply.send(Ok(TranscribeResult {
                    local: false,
                    result_type: "dictation".into(),
                    text: String::new(),
                    action: None,
                    params: None,
                }));
            }
            return Ok(());
        }
        let mode =
            configured_transcribe_mode(&self.state.current_mode.lock(), &self.state.config.lock());
        let job = Job {
            samples,
            rate: self.audio.get_actual_sample_rate(),
            mode,
            destination,
        };
        if let Err(destination) = self.jobs.push(job) {
            let message = "İşlem kuyruğu dolu. Lütfen tekrar söyleyin.";
            match destination {
                Destination::Wake(_) => println!("🔇 segment atıldı"),
                Destination::Ui(reply) => {
                    let _ = reply.send(Err(message.into()));
                }
                _ => return Err(message.into()),
            }
        }
        Ok(())
    }
}

fn current(state: &AppState, epoch: u64) -> bool {
    state.wake_epoch.load(Ordering::Acquire) == epoch
}

fn current_result(
    state: &AppState,
    job: &Job,
    run: impl FnOnce(&AppState, &Job, Option<u64>) -> Result<Option<TranscribeResult>, String>,
) -> Result<Option<TranscribeResult>, String> {
    let wake = match job.destination {
        Destination::Wake(id) => Some(id),
        _ => None,
    };
    let stale = || wake.is_some_and(|id| !current(state, id));
    if stale() {
        return Ok(None);
    }
    let result = run(state, job, wake);
    if stale() {
        return Ok(None);
    }
    result
}

fn process(state: &AppState, job: Job) {
    let result = match current_result(state, &job, transcribe) {
        Ok(Some(result)) => result,
        Ok(None) => return,
        Err(error) => {
            match job.destination {
                Destination::Ui(reply) => {
                    let _ = reply.send(Err(error));
                }
                Destination::Wake(_) => notify("Uyandırma Kelimesi", "Komut işlenemedi"),
                _ => notify("Transkripsiyon hatası", &error),
            }
            return;
        }
    };
    let outcome = deliver(state, &result, &job.destination);
    if let Destination::Ui(reply) = job.destination {
        let _ = reply.send(outcome.map(|_| result));
    } else if let Err(error) = outcome {
        notify("Millow", &error);
    }
}

fn transcribe(
    state: &AppState,
    job: &Job,
    wake: Option<u64>,
) -> Result<Option<TranscribeResult>, String> {
    let config = state.config.lock().clone();
    let wav = AudioEngine::samples_to_wav(&job.samples, job.rate)?;
    let transcriber = GeminiTranscriber::new(&config.model);
    if let Some(epoch) = wake {
        if !config.wakeword_enabled || !current(state, epoch) {
            return Ok(None);
        }
        // Sesli durdurmanın ardından sıradaki iş, mikrofon yöneticisi
        // oturumu iptal etmeden Groq isteği gönderemez.
        let stop = |reason| {
            let (ack, done) = mpsc::channel();
            if state
                .inputs
                .send(Input::StopWake(epoch, reason, ack))
                .is_ok()
            {
                let _ = done.recv();
            }
        };
        let started = Instant::now();
        let input = transcriber.listen(&wav, &config);
        if !current(state, epoch) {
            return Ok(None);
        }
        match input {
            Ok(WakeInput::Speech(text)) => {
                // Uyandırma yolu yalnızca dikte ve komut işler. Çeviri, elle kayıtta kalır.
                let mode = match job.mode {
                    TranscribeMode::Command => TranscribeMode::Command,
                    _ => TranscribeMode::Dictation,
                };
                let mut ctx = build_context(&config, state);
                if matches!(job.mode, TranscribeMode::Translate { .. }) {
                    ctx.voice_control = false;
                }
                if !current(state, epoch) {
                    return Ok(None);
                }
                return transcriber
                    .process_groq_text(text, true, &mode, &ctx, started)
                    .map(Some);
            }
            Ok(WakeInput::Stop) => stop("Dinleme durduruldu"),
            Ok(WakeInput::Discard) => println!("🔇 segment atıldı"),
            Err(_) => stop("Groq'a erişilemedi. Dinleme kapatıldı."),
        }
        return Ok(None);
    }
    transcriber
        .transcribe(&wav, &job.mode, &build_context(&config, state))
        .map(Some)
}

fn deliver(
    state: &AppState,
    result: &TranscribeResult,
    destination: &Destination,
) -> Result<(), String> {
    if result.result_type == "command" {
        if is_unknown_command(result) {
            if !matches!(destination, Destination::Ui(_)) {
                notify("Komut anlaşılamadı", &result.text);
            }
        } else {
            let message = state.execute_command(result)?;
            if !matches!(destination, Destination::Ui(_)) {
                notify("Komut çalıştırıldı", &message);
            }
        }
    } else if !result.text.is_empty() {
        *state.last_transcription.lock() = Some(result.text.clone());
        if matches!(destination, Destination::Ui(_)) {
            return Ok(());
        }
        let mut text = result.text.clone();
        let target = match destination {
            Destination::Paste(app) => app.as_deref(),
            _ => {
                if state.config.lock().newline_after_segment {
                    text.push('\n');
                }
                None
            }
        };
        typer::AutoTyper::new()?.type_text_to_app(&text, target)?;
        if matches!(destination, Destination::Paste(_)) {
            notify("Yazıldı", &text);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Gerçek mikrofon, Keychain, disk ve ağ kullanmadan etkin bir oturumu sür.
    fn listening() -> Capture {
        let (inputs, _) = mpsc::channel();
        let config = crate::MillowConfig {
            wakeword_enabled: true,
            ..Default::default()
        };
        Capture {
            state: Arc::new(AppState::new(config, inputs)),
            mode: Mode::Wake,
            audio: AudioEngine::new(),
            target: None,
            jobs: Arc::new(Pending::default()),
            publish: Box::new(|_| {}),
            persist: |_| Ok(()),
        }
    }

    fn speak(capture: &Capture) {
        let tone = (0..8000)
            .map(|i| (16000.0 * (i as f32 * 0.15).sin()) as i16)
            .collect::<Vec<_>>();
        capture.audio.feed(&tone, Duration::from_secs(2));
    }

    #[test]
    fn watchdog_only_submits_vad_confirmed_audio_once() {
        let mut capture = listening();
        capture.audio.feed(&[0; 16000], Duration::from_secs(40));
        capture.watchdog();
        assert!(capture.jobs.queue.lock().is_empty());
        assert_eq!(capture.mode, Mode::Wake);
        speak(&capture);
        capture.watchdog();
        capture.watchdog();
        assert_eq!(capture.jobs.queue.lock().len(), 1);
        assert!(matches!(
            capture.jobs.next().destination,
            Destination::Wake(0)
        ));
    }

    #[test]
    fn hold_preempts_queued_speech_and_resumes_without_mixing_audio() {
        let mut capture = listening();
        for _ in 0..3 {
            capture
                .enqueue(vec![500; 8000], Destination::Wake(0))
                .unwrap();
        }
        capture.audio.feed(&[600; 8000], Duration::ZERO);
        capture.handle(Input::Press);
        assert_eq!(capture.mode, Mode::Hold);
        assert!(capture.state.manual_active.load(Ordering::Acquire));
        assert!(capture.jobs.queue.lock().is_empty());
        capture.audio.feed(&[700; 16000], Duration::ZERO);
        capture.handle(Input::Press); // tuş tekrarı kaydı sıfırlamamalı
        capture.handle(Input::Release);
        capture.handle(Input::Release);
        assert_eq!(capture.mode, Mode::Wake);
        assert!(!capture.state.manual_active.load(Ordering::Acquire));
        let mut jobs = capture.jobs.queue.lock();
        assert_eq!(jobs.len(), 1);
        let job = jobs.pop_front().unwrap();
        assert!(matches!(job.destination, Destination::Paste(_)));
        assert_eq!(job.samples, vec![700; 16000 - 1920]);
        assert!(!current(&capture.state, 0));
    }

    #[test]
    fn ui_silence_returns_without_a_request_and_wake_resumes() {
        let mut capture = listening();
        let (start, mut started) = oneshot::channel();
        capture.handle(Input::Start(start));
        started.try_recv().unwrap().unwrap();
        assert_eq!(capture.mode, Mode::Ui);
        capture.audio.feed(&[20; 16000], Duration::ZERO);
        let (finish, mut finished) = oneshot::channel();
        capture.handle(Input::Finish(finish));
        let result = finished.try_recv().unwrap().unwrap();
        assert!(result.text.is_empty());
        assert!(capture.jobs.queue.lock().is_empty());
        assert_eq!(capture.mode, Mode::Wake);
    }

    #[test]
    fn tray_stop_during_hold_does_not_cancel_manual_dictation_or_restart_listening() {
        let mut capture = listening();
        capture.handle(Input::Press);
        capture.handle(Input::SetWake(false, None));
        capture.audio.feed(&[900; 8000], Duration::ZERO);
        capture.handle(Input::Release);
        assert_eq!(capture.mode, Mode::Idle);
        assert!(!capture.state.config.lock().wakeword_enabled);
        assert_eq!(capture.jobs.queue.lock().len(), 1);
    }

    #[test]
    fn wake_stop_purges_pending_audio_and_stale_stop_cannot_cancel_a_new_session() {
        let mut capture = listening();
        speak(&capture);
        capture.watchdog();
        let (ack, done) = mpsc::channel();
        capture.handle(Input::StopWake(0, "dur", ack));
        assert!(done.try_recv().is_ok());
        assert_eq!(capture.mode, Mode::Idle);
        assert!(capture.jobs.queue.lock().is_empty());
        assert!(!capture.state.config.lock().wakeword_enabled);
        capture.transition(Mode::Wake);
        capture.state.config.lock().wakeword_enabled = true;
        let (ack, _) = mpsc::channel();
        capture.handle(Input::StopWake(0, "eski", ack));
        assert_eq!(capture.mode, Mode::Wake);
        assert!(capture.state.config.lock().wakeword_enabled);
    }

    #[test]
    fn stale_work_is_skipped_before_and_after_a_slow_request() {
        let mut capture = listening();
        let job = || Job {
            samples: vec![900; 8000],
            rate: 16000,
            mode: TranscribeMode::Dictation,
            destination: Destination::Wake(0),
        };
        let worker = capture.state.clone();
        let (waiting, ready) = mpsc::channel();
        let (release, response) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let result = current_result(&worker, &job(), |_, _, _| {
                waiting.send(()).unwrap();
                response.recv_timeout(Duration::from_secs(3)).unwrap();
                Ok(Some(TranscribeResult {
                    local: false,
                    result_type: "dictation".into(),
                    text: "eski işlem".into(),
                    action: None,
                    params: None,
                }))
            });
            assert!(matches!(result, Ok(None)));
        });
        ready.recv_timeout(Duration::from_secs(3)).unwrap();
        capture.handle(Input::SetWake(false, None));
        release.send(()).unwrap();
        thread.join().unwrap();
        assert!(capture.state.last_transcription.lock().is_none());
        let stale = current_result(&capture.state, &job(), |_, _, _| {
            panic!("eski ses gönderildi")
        });
        assert!(matches!(stale, Ok(None)));
    }
}

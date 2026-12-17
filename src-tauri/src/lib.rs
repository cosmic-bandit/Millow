// Millow — Ana Uygulama Modülü
// Tüm modülleri birleştirir, tray menü ve global kısayolu Rust tarafında yönetir

mod audio;
mod commander;
mod config;
mod recording;
mod secrets;
mod transcriber;
mod typer;
mod voice_control;

use recording::Input;
use config::MillowConfig;
use parking_lot::Mutex;
use std::sync::OnceLock;
static APP_HANDLE: OnceLock<tauri::AppHandle> = OnceLock::new();

use std::sync::Arc;
use tauri::{
    menu::{MenuBuilder, MenuEvent, MenuItemBuilder},
    tray::TrayIconBuilder,
    AppHandle, Manager,
};
use tauri_plugin_global_shortcut::GlobalShortcutExt;

// macOS Dock gizleme/gösterme
#[cfg(target_os = "macos")]
use cocoa::appkit::{NSApp, NSApplication, NSApplicationActivationPolicy};

/// Dock'ta görünür yap
#[cfg(target_os = "macos")]
fn show_dock() {
    unsafe {
        let app = NSApp();
        app.setActivationPolicy_(NSApplicationActivationPolicy::NSApplicationActivationPolicyRegular);
    }
}

/// Dock'tan gizle (sadece menü bar)
#[cfg(target_os = "macos")]
fn hide_dock() {
    unsafe {
        let app = NSApp();
        app.setActivationPolicy_(NSApplicationActivationPolicy::NSApplicationActivationPolicyAccessory);
    }
}

use transcriber::{GeminiTranscriber, TranscribeContext, TranscribeMode, TranscribeResult};

/// Uygulama durumu
pub struct AppState {
    inputs: std::sync::mpsc::Sender<Input>,
    manual_active: std::sync::atomic::AtomicBool,
    wake_epoch: std::sync::atomic::AtomicU64,
    config: Mutex<MillowConfig>,
    /// Mevcut mod: "dictation", "translate", "command"
    current_mode: Mutex<String>,
    /// Pencere görünür mü (rdev crash fix)
    window_visible: std::sync::atomic::AtomicBool,
    /// Oturum Bağlamı (son transkript edilen metin)
    last_transcription: Mutex<Option<String>>,
    last_scroll: Mutex<Option<voice_control::LastScroll>>,
}

impl AppState {
    fn new(config: MillowConfig, inputs: std::sync::mpsc::Sender<Input>) -> Self {
        Self {
            inputs,
            manual_active: std::sync::atomic::AtomicBool::new(false),
            wake_epoch: std::sync::atomic::AtomicU64::new(0),
            config: Mutex::new(config),
            current_mode: Mutex::new("dictation".into()),
            window_visible: std::sync::atomic::AtomicBool::new(false),
            last_transcription: Mutex::new(None),
            last_scroll: Mutex::new(None),
        }
    }

    fn execute_command(&self, result: &TranscribeResult) -> Result<String, String> {
        let action = result
            .action
            .as_deref()
            .ok_or("Komut eylemi belirlenemedi")?;
        if result.local && !self.config.lock().voice_control {
            return Err("Sesli kontrol kapalı".into());
        }
        let message = commander::execute_command(action, result.params.as_deref())?;
        *self.last_scroll.lock() = voice_control::LastScroll::after_success(action);
        Ok(message)
    }
}

/// P6: macOS'ta aktif uygulamanın adını al
fn get_active_app() -> Option<String> {
    let output = std::process::Command::new("osascript")
        .args([
            "-e",
            r#"tell application "System Events" to get name of first application process whose frontmost is true"#,
        ])
        .output()
        .ok()?;

    if output.status.success() {
        let name = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !name.is_empty() {
            return Some(name);
        }
    }
    None
}

/// Config'den TranscribeContext oluştur
fn build_context(config: &MillowConfig, state: &AppState) -> TranscribeContext {
    TranscribeContext {
        ai_editing: config.ai_editing,
        editing_mode: config.editing_mode.clone(),
        format_commands: config.format_commands,
        voice_control: config.voice_control,
        hallucination_filters: config.hallucination_filters.clone(),
        dictionary: config.custom_dictionary.clone(),
        writing_style: config.writing_style.clone(),
        active_app: get_active_app(),
        whisper_mode: config.whisper_mode,
        last_transcription: state.last_transcription.lock().clone(),
        previous_scroll: state.last_scroll.lock().take(),
    }
}

fn configured_transcribe_mode(current_mode: &str, config: &MillowConfig) -> TranscribeMode {
    match current_mode {
        "translate" => TranscribeMode::Translate {
            target_lang: config.translation_target.clone(),
        },
        "command" => TranscribeMode::Command,
        _ => TranscribeMode::Dictation,
    }
}

fn is_unknown_command(result: &TranscribeResult) -> bool {
    result.result_type == "command"
        && result
            .action
            .as_deref()
            .map(|action| action == "unknown")
            .unwrap_or(true)
}

/// Kullanıcı ayarını üst sınır olarak koruyup konuşma uzunluğuna göre daha hızlı
/// bir bitiş eşiği seçer. Karar yalnızca WebRTC VAD gerçek ses algıladıktan sonra
/// kullanılır; kayıt başlangıcındaki sessizlik segment üretmez.
fn adaptive_flush_silence(audio_duration: f64, configured_silence: f64) -> f64 {
    let configured = configured_silence.clamp(0.5, 5.0);
    let adaptive_target = if audio_duration < 2.0 {
        0.7
    } else if audio_duration < 6.0 {
        0.85
    } else {
        1.0
    };

    configured.min(adaptive_target).max(0.5)
}

/// macOS bildirimi göster
fn notify(title: &str, message: &str) {
    if let Some(handle) = APP_HANDLE.get() {
        use tauri_plugin_notification::NotificationExt;
        let _ = handle.notification()
            .builder()
            .title(title)
            .body(message)
            .show();
        return;
    }
    let _ = std::process::Command::new("osascript")
        .args(["-e", &format!(
            "display notification \"{}\" with title \"{}\"",
            message.replace('"', "'"), title.replace('"', "'")
        )])
        .output();
}

async fn capture_request<T>(
    state: &AppState,
    event: impl FnOnce(tokio::sync::oneshot::Sender<Result<T, String>>) -> Input,
) -> Result<T, String> {
    let (reply, result) = tokio::sync::oneshot::channel();
    state.inputs.send(event(reply))
        .map_err(|_| "Mikrofon yöneticisi kapalı")?;
    result.await.map_err(|_| "Kayıt işlemi yarıda kaldı")?
}

#[tauri::command]
async fn start_recording(state: tauri::State<'_, Arc<AppState>>) -> Result<(), String> {
    capture_request(&state, Input::Start).await
}

#[tauri::command]
async fn stop_and_transcribe(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<TranscribeResult, String> {
    capture_request(&state, Input::Finish).await
}

#[tauri::command]
async fn set_wakeword_enabled(
    state: tauri::State<'_, Arc<AppState>>,
    enabled: bool,
) -> Result<(), String> {
    capture_request(&state, |reply| Input::SetWake(enabled, Some(reply))).await
}

#[tauri::command]
fn is_recording_cmd(state: tauri::State<'_, Arc<AppState>>) -> bool {
    state.manual_active.load(std::sync::atomic::Ordering::Acquire)
}

#[tauri::command]
fn get_config(state: tauri::State<'_, Arc<AppState>>) -> MillowConfig {
    state.config.lock().clone()
}

#[tauri::command]
fn save_config(
    state: tauri::State<'_, Arc<AppState>>,
    mut new_config: MillowConfig,
) -> Result<(), String> {
    let mut config = state.config.lock();
    // Sesle/tray ile kapatılmış dinlemeyi eski bir ayarlar formu açamaz.
    new_config.wakeword_enabled = config.wakeword_enabled;
    new_config.wakeword_version = config.wakeword_version;
    new_config.try_save()?;
    if !new_config.voice_control {
        *state.last_scroll.lock() = None;
    }
    *config = new_config;
    Ok(())
}

#[tauri::command]
fn get_secret_status() -> Result<secrets::SecretStatus, String> {
    secrets::secret_status()
}

#[tauri::command]
fn set_api_secret(provider: String, value: String) -> Result<secrets::SecretStatus, String> {
    let kind = secrets::SecretKind::parse(&provider)?;
    secrets::set_secret(kind, &value)?;
    secrets::secret_status()
}

#[tauri::command]
async fn delete_api_secret(
    state: tauri::State<'_, Arc<AppState>>,
    provider: String,
) -> Result<secrets::SecretStatus, String> {
    let kind = secrets::SecretKind::parse(&provider)?;
    if kind == secrets::SecretKind::Groq {
        capture_request(&state, |reply| Input::SetWake(false, Some(reply))).await?;
    }
    secrets::delete_secret(kind)?;
    secrets::secret_status()
}

#[tauri::command]
fn test_api_provider(
    state: tauri::State<'_, Arc<AppState>>,
    provider: String,
) -> Result<String, String> {
    let model = state.config.lock().model.clone();
    GeminiTranscriber::test_provider(&provider, &model)
}

#[tauri::command]
fn set_mode(state: tauri::State<'_, Arc<AppState>>, mode: String) {
    *state.current_mode.lock() = mode;
}

#[tauri::command]
fn health_check() -> String {
    "Millow çalışıyor 🌿".into()
}

fn register_global_hotkey(
    app: &AppHandle,
    state: Arc<AppState>,
    hotkey: &str,
) -> Result<(), tauri_plugin_global_shortcut::Error> {
    app.global_shortcut().on_shortcut(hotkey, move |_app, _shortcut, event| {
        use tauri_plugin_global_shortcut::ShortcutState;
        let input = match event.state {
            ShortcutState::Pressed if state.config.lock().hold_to_talk => Input::Press,
            ShortcutState::Pressed => Input::Toggle,
            ShortcutState::Released => Input::Release,
        };
        let _ = state.inputs.send(input);
    })
}

#[tauri::command]
fn change_hotkey(app: AppHandle, state: tauri::State<'_, Arc<AppState>>, new_hotkey: String) -> Result<String, String> {
    use tauri_plugin_global_shortcut::GlobalShortcutExt;

    let old_hotkey = state.config.lock().hotkey.clone();
    if old_hotkey == new_hotkey {
        return Ok(format!("Kısayol zaten aktif: {}", new_hotkey));
    }

    // Fn seçimine geçerken eski kısayol kaldırılamazsa ayarı değiştirme.
    if new_hotkey == "FnDoubleTap" {
        if old_hotkey != "FnDoubleTap" {
            app.global_shortcut()
                .unregister(old_hotkey.as_str())
                .map_err(|e| format!("Eski kısayol kaldırılamadı: {e}"))?;
        }
        let mut config = state.config.lock();
        config.hotkey = new_hotkey.clone();
        config.save();
        println!("🎹 Kısayol değiştirildi: {} → {} (Fn çift dokunma)", old_hotkey, new_hotkey);
        return Ok(format!("Kısayol değiştirildi: {}", new_hotkey));
    }

    // Önce yeniyi kaydet. Başarısız olursa eski kısayol çalışmaya devam eder.
    register_global_hotkey(&app, (*state).clone(), &new_hotkey)
        .map_err(|e| format!("Yeni kısayol kaydedilemedi: {e}"))?;

    // Yenisi hazır olduktan sonra eskiyi kaldır. Kaldırma başarısızsa yeniyi geri al.
    if old_hotkey != "FnDoubleTap" {
        if let Err(error) = app.global_shortcut().unregister(old_hotkey.as_str()) {
            let _ = app.global_shortcut().unregister(new_hotkey.as_str());
            return Err(format!("Eski kısayol kaldırılamadı: {error}"));
        }
    }

    let mut config = state.config.lock();
    config.hotkey = new_hotkey.clone();
    config.save();
    println!("🎹 Kısayol değiştirildi: {} → {}", old_hotkey, new_hotkey);
    Ok(format!("Kısayol değiştirildi: {}", new_hotkey))
}

// ── Başlangıçta Çalış (LaunchAgent) ──

fn launch_agent_path() -> std::path::PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    std::path::PathBuf::from(home)
        .join("Library")
        .join("LaunchAgents")
        .join("com.millow.app.plist")
}

fn get_app_path() -> String {
    if std::path::Path::new("/Applications/Millow.app").exists() {
        "/Applications/Millow.app".to_string()
    } else {
        std::env::current_exe()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default()
    }
}

#[tauri::command]
fn get_auto_launch() -> bool {
    launch_agent_path().exists()
}

#[tauri::command]
fn set_auto_launch(state: tauri::State<'_, Arc<AppState>>, enabled: bool) -> Result<String, String> {
    let plist_path = launch_agent_path();

    if enabled {
        let app_path = get_app_path();
        if app_path.is_empty() {
            return Err("Uygulama yolu bulunamadı".into());
        }

        let plist_content = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n    <key>Label</key>\n    <string>com.millow.app</string>\n    <key>ProgramArguments</key>\n    <array>\n        <string>/usr/bin/open</string>\n        <string>-a</string>\n        <string>{}</string>\n    </array>\n    <key>RunAtLoad</key>\n    <true/>\n</dict>\n</plist>",
            app_path
        );

        if let Some(parent) = plist_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }

        std::fs::write(&plist_path, plist_content)
            .map_err(|e| format!("LaunchAgent yazılamadı: {}", e))?;

        println!("✅ Başlangıçta çalış aktif: {}", plist_path.display());
    } else {
        if plist_path.exists() {
            std::fs::remove_file(&plist_path)
                .map_err(|e| format!("LaunchAgent silinemedi: {}", e))?;
        }
        println!("❌ Başlangıçta çalış devre dışı");
    }

    let mut config = state.config.lock();
    config.auto_launch = enabled;
    config.save();

    Ok(if enabled { "Aktif".into() } else { "Devre dışı".into() })
}

// ── Uygulama Başlatma ──

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let config = MillowConfig::load();
    let (inputs, events) = std::sync::mpsc::channel();

    let app_state = Arc::new(AppState::new(config, inputs));
    let state_for_manager = app_state.clone();

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_notification::init())
        .manage(app_state.clone())
        .invoke_handler(tauri::generate_handler![
            start_recording,
            stop_and_transcribe,
            is_recording_cmd,
            set_wakeword_enabled,
            get_config,
            save_config,
            get_secret_status,
            set_api_secret,
            delete_api_secret,
            test_api_provider,
            set_mode,
            health_check,
            change_hotkey,
            get_auto_launch,
            set_auto_launch,
        ])
        .setup(move |app| {
            let _ = APP_HANDLE.set(app.handle().clone());
            
            // Bildirim izni iste
            {
                use tauri_plugin_notification::NotificationExt;
                let _ = app.notification().request_permission();
            }
            // ── Menü Oluştur ──
            let toggle = MenuItemBuilder::with_id("toggle", "Kayıt Başlat/Durdur")
                .build(app)?;
            let stop_wake = MenuItemBuilder::with_id("stop_wake", "Uyandırma Kelimesini Kapat")
                .enabled(false)
                .build(app)?;
            let mode_dictation =
                MenuItemBuilder::with_id("mode_dictation", "Yazdırma Modu").build(app)?;
            let mode_translate =
                MenuItemBuilder::with_id("mode_translate", "Çeviri Modu").build(app)?;
            let mode_command =
                MenuItemBuilder::with_id("mode_command", "Komut Modu").build(app)?;
            let sep1 = MenuItemBuilder::with_id("sep1", "───────────")
                .enabled(false)
                .build(app)?;
            let sep2 = MenuItemBuilder::with_id("sep2", "───────────")
                .enabled(false)
                .build(app)?;
            let settings = MenuItemBuilder::with_id("settings", "Ayarlar…").build(app)?;
            let quit = MenuItemBuilder::with_id("quit", "Çıkış").build(app)?;

            let menu = MenuBuilder::new(app)
                .items(&[
                    &toggle,
                    &stop_wake,
                    &sep1,
                    &mode_dictation,
                    &mode_translate,
                    &mode_command,
                    &sep2,
                    &settings,
                    &quit,
                ])
                .build()?;

            // ── Tray İkonu ──
            let state_for_tray = state_for_manager.clone();
            let _tray = TrayIconBuilder::new()
                .icon(
                    tauri::image::Image::from_bytes(include_bytes!("../icons/tray-icon.png"))
                        .expect("tray ikon yüklenemedi"),
                )
                .icon_as_template(false) // Renkli logo göster
                .menu(&menu)
                .menu_on_left_click(true)
                .on_menu_event(move |app: &AppHandle, event: MenuEvent| {
                    match event.id().as_ref() {
                        "toggle" => {
                            let _ = state_for_tray.inputs.send(Input::Toggle);
                        }
                        "stop_wake" => {
                            let _ = state_for_tray.inputs.send(Input::SetWake(false, None));
                        }
                        "mode_dictation" => {
                            *state_for_tray.current_mode.lock() = "dictation".into();
                            notify("Mod", "📝 Yazdırma modu aktif");
                        }
                        "mode_translate" => {
                            *state_for_tray.current_mode.lock() = "translate".into();
                            notify("Mod", "🌍 Çeviri modu aktif");
                        }
                        "mode_command" => {
                            *state_for_tray.current_mode.lock() = "command".into();
                            notify("Mod", "🤖 Komut modu aktif");
                        }
                        "settings" => {
                            state_for_tray.window_visible.store(true, std::sync::atomic::Ordering::Relaxed);
                            #[cfg(target_os = "macos")]
                            show_dock();
                            if let Some(window) = app.get_webview_window("main") {
                                let _ = window.show().unwrap();
                                let _ = window.set_focus().unwrap();
                            }
                        }
                        "quit" => {
                            std::process::exit(0);
                        }
                        _ => {}
                    }
                })
                .build(app)?;

            // ── P4: Global Kısayol — hold_to_talk destekli ──
            let state_for_shortcut = state_for_manager.clone();
            let hotkey_str = state_for_manager.config.lock().hotkey.clone();
            println!("🎹 Kısayol: {}", hotkey_str);
            if hotkey_str != "FnDoubleTap" {
                register_global_hotkey(app.handle(), state_for_shortcut, &hotkey_str)?;
            }

            // ── Double-Tap Fn Tuşu Dinleyicisi (NSEvent global monitor) ──
            let state_for_fn = state_for_manager.clone();
            // NSEvent.addGlobalMonitorForEvents — main-thread-safe, WKWebView ile çakışmaz
            {
                use cocoa::base::{id, nil};
                use cocoa::foundation::NSAutoreleasePool;
                use objc::runtime::Object;
                use objc::msg_send;
                use objc::sel;
                use objc::sel_impl;
                use std::sync::Arc;
                
                let state = state_for_fn.clone();
                let last_fn_press = Arc::new(parking_lot::Mutex::new(std::time::Instant::now() - std::time::Duration::from_secs(10)));
                
                let last_fn = last_fn_press.clone();
                let state_cb = state.clone();
                
                // NSEvent flagsChanged mask = 1 << 12 = 4096 = NSEventMaskFlagsChanged
                let mask: u64 = 1 << 12; // NSEventMaskFlagsChanged
                
                let block = block::ConcreteBlock::new(move |event: id| {
                    // Pencere açıkken ignore et
                    if state_cb.window_visible.load(std::sync::atomic::Ordering::Relaxed) {
                        return;
                    }
                    // Fn dinleyicisi süreç boyunca açık kalır ama yalnızca seçiliyse çalışır.
                    if state_cb.config.lock().hotkey != "FnDoubleTap" {
                        return;
                    }
                    
                    unsafe {
                        let flags: u64 = msg_send![event, modifierFlags];
                        let fn_flag: u64 = 1 << 23; // NSEventModifierFlagFunction = 0x800000
                        
                        if flags & fn_flag != 0 {
                            let now = std::time::Instant::now();
                            let mut last = last_fn.lock();
                            let elapsed = now.duration_since(*last);
                            
                            if elapsed.as_millis() < 400 && elapsed.as_millis() > 50 {
                                println!("🎹 Double-tap Fn algılandı! ({:.0}ms)", elapsed.as_millis());
                                *last = now - std::time::Duration::from_secs(10);
                                
                                let _ = state_cb.inputs.send(Input::Toggle);
                            } else {
                                *last = now;
                            }
                        }
                    }
                });
                let block = block.copy();
                
                unsafe {
                    let cls = objc::runtime::Class::get("NSEvent").unwrap();
                    let _: id = msg_send![cls, addGlobalMonitorForEventsMatchingMask:mask handler:&*block];
                }
                // block'u leak et ki yaşamaya devam etsin
                std::mem::forget(block);
                println!("🎹 NSEvent global monitor aktif — Fn double-tap dinleniyor");
            }

            recording::start(state_for_manager.clone(), events, stop_wake);
            println!("🌿 Millow başlatıldı!");
            println!("   Kısayol: {}", hotkey_str);
            println!("   Tray menüsünden de kullanabilirsiniz");

            // Release menü çubuğunda başlar; geliştirme sürümü UI testleri için açık kalır.
            if cfg!(debug_assertions) {
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.show();
                    let _ = window.set_focus();
                }
                app_state
                    .window_visible
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                #[cfg(target_os = "macos")]
                show_dock();
            } else {
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.hide();
                }
                app_state
                    .window_visible
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                #[cfg(target_os = "macos")]
                hide_dock();
            }

            // Pencere kapatma olayını yakala — gizle, çıkma
            let app_handle = app.handle().clone();
            let state_for_close = app_state.clone();
            if let Some(window) = app.get_webview_window("main") {
                window.on_window_event(move |event| {
                    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                        // Kapatmayı engelle, sadece gizle
                        api.prevent_close();
                        if let Some(w) = app_handle.get_webview_window("main") {
                            let _ = w.hide();
                        }
                        state_for_close.window_visible.store(false, std::sync::atomic::Ordering::Relaxed);
                        #[cfg(target_os = "macos")]
                        hide_dock();
                        println!("🪟 Pencere gizlendi, arka planda çalışıyor");
                    }
                });
            }

            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("Millow başlatılırken hata oluştu");

    // Son pencere kapansa bile uygulamayı arka planda çalıştır
    app.run(|_app_handle, event| {
        if let tauri::RunEvent::ExitRequested { api, .. } = event {
            // Çıkışı engelle — menü bardan "Çıkış" tıklanmadıkça kapanma
            api.prevent_exit();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{
        adaptive_flush_silence, configured_transcribe_mode, is_unknown_command, MillowConfig,
        TranscribeMode, TranscribeResult,
    };

    #[test]
    fn adaptive_silence_is_fast_for_short_utterances() {
        assert_eq!(adaptive_flush_silence(1.0, 1.5), 0.7);
    }

    #[test]
    fn adaptive_silence_grows_for_longer_utterances() {
        assert_eq!(adaptive_flush_silence(3.0, 1.5), 0.85);
        assert_eq!(adaptive_flush_silence(8.0, 1.5), 1.0);
    }

    #[test]
    fn adaptive_silence_respects_configured_lower_bound() {
        assert_eq!(adaptive_flush_silence(1.0, 0.5), 0.5);
        assert_eq!(adaptive_flush_silence(8.0, 0.6), 0.6);
    }

    #[test]
    fn ui_mode_selection_reaches_the_transcriber() {
        let config = MillowConfig {
            translation_target: "de".into(),
            ..MillowConfig::default()
        };

        assert!(matches!(
            configured_transcribe_mode("dictation", &config),
            TranscribeMode::Dictation
        ));
        assert!(matches!(
            configured_transcribe_mode("command", &config),
            TranscribeMode::Command
        ));
        assert!(matches!(
            configured_transcribe_mode("translate", &config),
            TranscribeMode::Translate { target_lang } if target_lang == "de"
        ));
    }

    #[test]
    fn unknown_commands_are_not_executed_as_errors() {
        assert!(is_unknown_command(&TranscribeResult {
            local: false,
            result_type: "command".into(),
            text: "bugün hava güzel".into(),
            action: Some("unknown".into()),
            params: None,
        }));
    }
}

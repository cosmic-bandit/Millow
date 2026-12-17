// Millow — Sesli Komut Yöneticisi
// Yerel eşleştiriciden ve Gemini'den gelen komutları macOS'ta çalıştırır

pub(crate) mod labels;
mod mouse;

use std::process::Command;

/// Komut çalıştır ve sonucu döndür
pub fn execute_command(action: &str, params: Option<&str>) -> Result<String, String> {
    match action {
        "click" | "double_click" | "right_click" | "scroll_up" | "scroll_down" => {
            mouse::execute(action)
        }

        // ── Uygulama Yönetimi ──
        "press_label" => labels::press(params.ok_or("Etiket eksik")?),
        "open_app" => {
            let app_name = params.ok_or("Uygulama adı eksik")?;
            let output = Command::new("/usr/bin/open")
                .args(["-a", app_name])
                .output()
                .map_err(|e| format!("{app_name} açılamadı: {e}"))?;
            if !output.status.success() {
                return Err(format!("{app_name} açılamadı"));
            }
            Ok(format!("{app_name} açıldı"))
        }
        "switch_app" => {
            let name = params.ok_or("Uygulama adı eksik")?;
            osascript("JavaScript", SWITCH_APP, &[name])?;
            Ok(format!("{name} öne getirildi"))
        }
        "quit_app" => {
            run_osascript(
                r#"tell application "System Events" to keystroke "q" using command down"#,
            )?;
            Ok("Öndeki uygulamaya kapatma isteği gönderildi".into())
        }
        "minimize_window" => {
            run_osascript(
                r#"tell application "System Events" to keystroke "m" using command down"#,
            )?;
            Ok("Pencere küçültme isteği gönderildi".into())
        }
        "fullscreen" => {
            run_osascript(
                r#"tell application "System Events" to keystroke "f" using {control down, command down}"#,
            )?;
            Ok("Tam ekran isteği gönderildi".into())
        }

        // ── Ekran Görüntüsü ──
        "screenshot" => {
            let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
            let timestamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            let path = format!("{}/Desktop/millow_screenshot_{}.png", home, timestamp);
            Command::new("screencapture")
                .args(["-x", &path])
                .spawn()
                .map_err(|e| format!("Ekran görüntüsü alınamadı: {}", e))?;
            Ok(format!("Ekran görüntüsü kaydedildi: {}", path))
        }

        // ── Ses Kontrolleri ──
        "volume_up" => {
            run_osascript("set volume output volume ((output volume of (get volume settings)) + 10)")?;
            Ok("Ses artırıldı".into())
        }
        "volume_down" => {
            run_osascript("set volume output volume ((output volume of (get volume settings)) - 10)")?;
            Ok("Ses azaltıldı".into())
        }
        "mute" => {
            run_osascript("set volume output muted not (output muted of (get volume settings))")?;
            Ok("Sessiz modu değiştirildi".into())
        }

        // ── Parlaklık ──
        "brightness_up" => {
            // macOS'ta parlaklık kontrolü için brightness komutu
            run_osascript("tell application \"System Events\" to key code 144")?;
            Ok("Parlaklık artırıldı".into())
        }
        "brightness_down" => {
            run_osascript("tell application \"System Events\" to key code 145")?;
            Ok("Parlaklık azaltıldı".into())
        }

        // ── Sistem ──
        "dark_mode" => {
            run_osascript(
                "tell application \"System Events\" to tell appearance preferences to set dark mode to not dark mode",
            )?;
            Ok("Karanlık mod değiştirildi".into())
        }
        "lock_screen" => {
            Command::new("pmset")
                .arg("displaysleepnow")
                .spawn()
                .map_err(|e| format!("Ekran kilitlenemedi: {}", e))?;
            Ok("Ekran kilitlendi".into())
        }
        "wifi_toggle" => {
            // Wi-Fi durumunu kontrol et ve değiştir
            let output = Command::new("networksetup")
                .args(["-getairportpower", "en0"])
                .output()
                .map_err(|e| format!("Wi-Fi kontrolü başarısız: {}", e))?;
            let status = String::from_utf8_lossy(&output.stdout);
            let new_state = if status.contains("On") { "off" } else { "on" };
            Command::new("networksetup")
                .args(["-setairportpower", "en0", new_state])
                .spawn()
                .map_err(|e| format!("Wi-Fi değiştirilemedi: {}", e))?;
            Ok(format!("Wi-Fi {}", if new_state == "on" { "açıldı" } else { "kapatıldı" }))
        }
        "bluetooth_toggle" => {
            run_osascript(
                r#"tell application "System Preferences" to reveal pane id "com.apple.preferences.Bluetooth""#,
            )?;
            Ok("Bluetooth ayarları açıldı".into())
        }

        // ── Medya Kontrol ──
        "play_pause" => {
            run_osascript("tell application \"System Events\" to key code 49 using {}")?;
            // Alternatif: medya tuşu simülasyonu
            Command::new("osascript")
                .args(["-e", "tell application \"Music\" to playpause"])
                .spawn()
                .ok();
            Ok("Oynat/Duraklat".into())
        }
        "next_track" => {
            Command::new("osascript")
                .args(["-e", "tell application \"Music\" to next track"])
                .spawn()
                .map_err(|e| format!("Sonraki şarkı başarısız: {}", e))?;
            Ok("Sonraki şarkı".into())
        }
        "prev_track" => {
            Command::new("osascript")
                .args(["-e", "tell application \"Music\" to previous track"])
                .spawn()
                .map_err(|e| format!("Önceki şarkı başarısız: {}", e))?;
            Ok("Önceki şarkı".into())
        }

        // ── Tarayıcı ──
        "new_tab" => {
            run_osascript(
                r#"tell application "System Events" to keystroke "t" using command down"#,
            )?;
            Ok("Yeni sekme açıldı".into())
        }
        "close_tab" | "close_window" => {
            run_osascript(
                r#"tell application "System Events" to keystroke "w" using command down"#,
            )?;
            Ok(if action == "close_window" {
                "Pencereye kapatma isteği gönderildi".into()
            } else {
                "Sekme kapatıldı".into()
            })
        }
        "open_url" => {
            let url = params.unwrap_or("https://google.com");
            Command::new("open")
                .arg(url)
                .spawn()
                .map_err(|e| format!("URL açılamadı: {}", e))?;
            Ok(format!("{} açıldı", url))
        }

        // ── Metin İşlemleri (Kısayol Simülasyonu) ──
        "select_all" => {
            run_osascript(r#"tell application "System Events" to keystroke "a" using command down"#)?;
            Ok("Tümü seçildi".into())
        }
        "copy" => {
            run_osascript(r#"tell application "System Events" to keystroke "c" using command down"#)?;
            Ok("Kopyalandı".into())
        }
        "paste" => {
            run_osascript(r#"tell application "System Events" to keystroke "v" using command down"#)?;
            Ok("Yapıştırıldı".into())
        }
        "undo" => {
            run_osascript(r#"tell application "System Events" to keystroke "z" using command down"#)?;
            Ok("Geri alındı".into())
        }
        "save" => {
            run_osascript(r#"tell application "System Events" to keystroke "s" using command down"#)?;
            Ok("Kaydedildi".into())
        }

        // ── Zamanlayıcı ──
        "set_timer" => {
            let minutes = params.unwrap_or("5");
            let secs: u64 = minutes.parse::<u64>().unwrap_or(5) * 60;
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(secs));
                let _ = Command::new("osascript")
                    .args([
                        "-e",
                        &format!(
                            r#"display notification "⏰ {} dakika zamanlayıcı doldu!" with title "Millow""#,
                            secs / 60
                        ),
                    ])
                    .output();
                // Ses çal
                let _ = Command::new("afplay")
                    .arg("/System/Library/Sounds/Glass.aiff")
                    .output();
            });
            Ok(format!("{} dakika zamanlayıcı kuruldu", minutes))
        }

        // ── AI Destekli Panodan İşleme ──
        "translate_clipboard" | "rewrite_clipboard" | "summarize_clipboard" | "generate_code" => {
            // Bu komutlar frontend tarafından özel olarak işlenecek
            // Panodan metin al → Gemini'ye gönder → sonucu panoya koy
            Ok(format!("ai_action:{}", action))
        }

        _ => Err(format!("Bilinmeyen komut: {}", action)),
    }
}

// Yalnızca yüklenmiş bir uygulamanın tam adı eşleşiyorsa komut yap.
// "Şimdi Safari'yi aç" gibi metinlerde son sözcükle tekrar deneme.
pub fn resolve_app(names: &[String]) -> Option<String> {
    if names.is_empty() {
        return None;
    }
    let candidates: Vec<&str> = names
        .iter()
        .map(
            |name| match name.replace('İ', "i").to_lowercase().as_str() {
                "chrome" => "Google Chrome",
                "notlar" => "Notes",
                "mesajlar" => "Messages",
                "takvim" => "Calendar",
                "müzik" => "Music",
                "sistem ayarları" => "System Settings",
                "metin düzenleyici" => "TextEdit",
                "hesap makinesi" => "Calculator",
                "önizleme" => "Preview",
                _ => name.as_str(),
            },
        )
        .collect();
    let result = osascript("JavaScript", RESOLVE_APP, &candidates).ok()?;
    candidates.contains(&result.as_str()).then_some(result)
}

const RESOLVE_APP: &str = r#"
ObjC.import("AppKit")
function run(names) {
    const workspace = $.NSWorkspace.sharedWorkspace
    const found = names.filter(name => !!ObjC.unwrap(workspace.fullPathForApplication(name)))
    return found.length === 1 ? found[0] : ""
}"#;

// Ad değişikliği olan süreçleri de paket kimliği ile bul. "Geç" yeni süreç açmaz.
const SWITCH_APP: &str = r#"
ObjC.import("AppKit")
function run(argv) {
    const path = $.NSWorkspace.sharedWorkspace.fullPathForApplication(argv[0])
    if (!ObjC.unwrap(path)) throw Error("Uygulama bulunamadı")
    const bundleID = ObjC.unwrap($.NSBundle.bundleWithPath(path).bundleIdentifier)
    if (!bundleID) throw Error("Uygulama kimliği bulunamadı")
    const processes = Application("System Events").applicationProcesses.whose({bundleIdentifier: bundleID})()
    if (!processes.length) throw Error("Uygulama açık değil")
    processes[0].frontmost = true
}"#;

fn run_osascript(script: &str) -> Result<(), String> {
    osascript("AppleScript", script, &[]).map(drop)
}

/// Betik sabittir. Tanınan adları yalnızca ayrı argv değerleri olarak geçir.
fn osascript(language: &str, script: &str, args: &[&str]) -> Result<String, String> {
    let output = Command::new("/usr/bin/osascript")
        .args(["-l", language, "-e", script])
        .args(args)
        .output()
        .map_err(|e| format!("osascript başlatılamadı: {e}"))?;
    if !output.status.success() {
        let reason = String::from_utf8_lossy(&output.stderr);
        if ["-1743", "-25211", "1002"]
            .iter()
            .any(|code| reason.contains(code))
        {
            return Err("Millow'un Erişilebilirlik ve Otomasyon izinlerini kontrol edin".into());
        }
        // JXA'nın hata sarmalayıcısını bildirimde gösterme.
        if let Some((_, message)) = reason.trim().split_once("execution error: ") {
            let message = message.trim_start_matches("Error: ");
            return Err(message.trim_end_matches(" (-2700)").to_owned());
        }
        return Err(format!("macOS komutu başarısız: {}", reason.trim()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osascript_passes_arguments_verbatim_and_reports_failures() {
        let text = "Sınama \" & return & \"";
        assert_eq!(
            osascript(
                "JavaScript",
                "function run(argv) { return argv[0] }",
                &[text]
            )
            .unwrap(),
            text
        );
        assert!(run_osascript("error \"Sınama\"").is_err());
        let error = osascript("JavaScript", SWITCH_APP, &["MillowNoSuchAppXYZ"]).unwrap_err();
        assert!(error.contains("Uygulama bulunamadı"), "{error}");
        assert!(!error.contains("Error: Error:"));
    }
}

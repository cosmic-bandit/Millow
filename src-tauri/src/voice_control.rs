// Millow — Groq'un özgün Türkçe sözünü, yalnızca bütünü komutsa yönlendir.

use crate::transcriber::TranscribeResult;
use std::time::{Duration, Instant};

/// Yalnızca başarıyla gönderilen kaydırma bir sonraki söze bağlam sağlar.
#[derive(Clone, Copy, Debug)]
pub struct LastScroll {
    action: &'static str,
    when: Instant,
}

impl LastScroll {
    pub fn after_success(action: &str) -> Option<Self> {
        let action = match action {
            "scroll_up" => "scroll_up",
            "scroll_down" => "scroll_down",
            _ => return None,
        };
        Some(Self {
            action,
            when: Instant::now(),
        })
    }
}

fn lowercase(text: &str) -> String {
    text.replace('İ', "i").replace('I', "ı").to_lowercase()
}

fn normalize(text: &str) -> String {
    // Adın özgün yazımını koru, sonraki bir cümleyi kırpma.
    text.trim_matches(|c: char| c.is_whitespace() || ".,!?;:…“”\"".contains(c))
        .replace(['’', '‘', 'ʼ'], "'")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

const ACCUSATIVE: &[&str] = &["yı", "yi", "yu", "yü", "ı", "i", "u", "ü"];
const DATIVE: &[&str] = &["ya", "ye", "a", "e"];

/// Kesme işareti yoksa "Spotifyı" gibi adlarda y, ada da eke de ait
/// olabilir. Adaylar ancak tam hedef adı doğrulandığında kullanılabilir.
fn target_names(phrase: &str, suffixes: &[&str]) -> Vec<String> {
    let mut names = Vec::new();
    let mut add = |name: &str| {
        let name = name.trim();
        if name.starts_with(char::is_alphanumeric)
            && name.ends_with(char::is_alphanumeric)
            && name
                .chars()
                .all(|c| c.is_alphanumeric() || " -+&".contains(c))
        {
            names.push(name.to_owned());
        }
    };
    if let Some((name, suffix)) = phrase.rsplit_once('\'') {
        if suffixes.contains(&lowercase(suffix.trim()).as_str()) {
            add(name);
        }
    } else {
        let folded = lowercase(phrase);
        for suffix in suffixes {
            if folded.ends_with(suffix) {
                if let Some((end, _)) = phrase.char_indices().rev().nth(suffix.chars().count() - 1)
                {
                    add(&phrase[..end]);
                }
            }
        }
    }
    names
}

pub fn recognize(text: &str, previous_scroll: Option<LastScroll>) -> Option<TranscribeResult> {
    recognize_with(text, previous_scroll, crate::commander::labels::resolve)
}

fn recognize_with(
    text: &str,
    previous_scroll: Option<LastScroll>,
    resolve_label: impl Fn(&[String], bool) -> Option<String>,
) -> Option<TranscribeResult> {
    let normalized = normalize(text);
    let mut params = None;
    let action = match lowercase(&normalized).as_str() {
        "uygulamayı kapat" => "quit_app",
        "pencereyi kapat" => "close_window",
        "küçült" | "simge durumuna küçült" => "minimize_window",
        "tam ekran" => "fullscreen",
        "tıkla" => "click",
        "çift tıkla" => "double_click",
        "sağ tıkla" => "right_click",
        "aşağı kaydır" => "scroll_down",
        "yukarı kaydır" => "scroll_up",
        "biraz daha" => {
            previous_scroll
                .filter(|scroll| scroll.when.elapsed() <= Duration::from_secs(15))?
                .action
        }
        "sesi artır" | "sesi arttır" | "sesi yükselt" | "sesi aç" => "volume_up",
        "sesi azalt" | "sesi kıs" | "sesi düşür" => "volume_down",
        "sessize al" | "sesi kapat" | "sessiz modu değiştir" => "mute",
        "parlaklığı artır" | "parlaklığı arttır" | "parlaklığı yükselt" => {
            "brightness_up"
        }
        "parlaklığı azalt" | "parlaklığı kıs" | "parlaklığı düşür" => {
            "brightness_down"
        }
        "ekran görüntüsü al" | "ekran görüntüsü çek" => "screenshot",
        _ => {
            let (phrase, verb) = normalized.rsplit_once(' ')?;
            let (action, suffixes) = match lowercase(verb).as_str() {
                "aç" => ("open_app", ACCUSATIVE),
                "geç" => ("switch_app", DATIVE),
                "tıkla" | "bas" => ("press_label", DATIVE),
                _ => return None,
            };
            let names = target_names(phrase, suffixes);
            params = Some(if action == "press_label" {
                resolve_label(&names, phrase.contains('\''))?
            } else {
                crate::commander::resolve_app(&names)?
            });
            action
        }
    };
    Some(TranscribeResult {
        local: true,
        result_type: "command".into(),
        text: text.to_owned(),
        action: Some(action.into()),
        params,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn without_ui(text: &str) -> Option<TranscribeResult> {
        recognize_with(text, None, |names, explicit| {
            crate::commander::labels::resolve_with(names, explicit, |_| false)
        })
    }

    #[test]
    fn routes_complete_system_commands_to_existing_actions() {
        for (text, action) in [
            ("  SESİ   ARTIR! ", "volume_up"),
            ("Sesi kıs.", "volume_down"),
            ("Sessize al", "mute"),
            ("PARLAKLIĞI ARTIR", "brightness_up"),
            ("Parlaklığı azalt…", "brightness_down"),
            ("“Ekran görüntüsü al.”", "screenshot"),
        ] {
            let command = recognize(text, None).unwrap();
            assert_eq!(command.result_type, "command");
            assert_eq!(command.action.as_deref(), Some(action));
            assert!(command.params.is_none());
        }
    }

    #[test]
    fn window_controls_are_exact() {
        for (text, action) in [
            ("UYGULAMAYI KAPAT!", "quit_app"),
            ("Pencereyi kapat.", "close_window"),
            ("Küçült", "minimize_window"),
            ("Simge durumuna küçült", "minimize_window"),
            ("Tam ekran", "fullscreen"),
        ] {
            assert_eq!(
                recognize(text, None).unwrap().action.as_deref(),
                Some(action)
            );
            assert!(recognize(&format!("Önce {text}"), None).is_none());
        }
    }

    #[test]
    fn strips_only_the_case_required_by_the_verb() {
        for (phrase, suffixes, expected) in [
            ("Safari'yi", ACCUSATIVE, "Safari"),
            ("Google Chrome'u", ACCUSATIVE, "Google Chrome"),
            ("Word'ü", ACCUSATIVE, "Word"),
            ("WhatsApp'ı", ACCUSATIVE, "WhatsApp"),
            ("Visual Studio Code'a", DATIVE, "Visual Studio Code"),
            ("Finder'A", DATIVE, "Finder"),
            ("Notlar'a", DATIVE, "Notlar"),
            ("Safari'ye", DATIVE, "Safari"),
            ("Pages'e", DATIVE, "Pages"),
        ] {
            assert_eq!(target_names(phrase, suffixes), [expected]);
        }
        assert_eq!(target_names("Spotifyı", ACCUSATIVE), ["Spotif", "Spotify"]);
        assert!(target_names("Safari'ye", ACCUSATIVE).is_empty());
        assert!(target_names("Safari'yi", DATIVE).is_empty());
        assert!(target_names("tıklamadan", DATIVE).is_empty());
    }

    #[test]
    fn application_commands_require_exact_installed_names_without_opening_them() {
        for (text, action, expected) in [
            ("Safari’yi aç!", "open_app", "Safari"),
            ("Safariyi aç", "open_app", "Safari"),
            ("Finder'a geç", "switch_app", "Finder"),
            ("FINDER’A GEÇ.", "switch_app", "FINDER"),
            ("Notlar'ı aç.", "open_app", "Notes"),
        ] {
            let command = recognize(text, None).expect(text);
            assert_eq!(command.action.as_deref(), Some(action));
            assert_eq!(command.params.as_deref(), Some(expected));
        }
    }

    #[test]
    fn labels_require_a_dative_ending_and_complete_name() {
        for (text, name) in [
            ("Tamam'a tıkla.", "Tamam"),
            ("İptal’e bas!", "İptal"),
            ("Kaydet'e bas", "Kaydet"),
            ("Farklı Kaydet'e tıkla", "Farklı Kaydet"),
            ("OK'ye bas", "OK"),
            ("Save As'e tıkla", "Save As"),
            ("Tamama bas", "Tamam"),
            ("Seçenekler'e bas", "Seçenekler"),
        ] {
            let command = recognize(text, None).expect(text);
            assert_eq!(command.action.as_deref(), Some("press_label"));
            assert_eq!(command.params.as_deref(), Some(name));
        }
        for text in [
            "Kaydet'i tıkla",
            "Tamam'a bas dedim",
            "Sil'e bas",
            "Delete'e tıkla",
            "Kaydetme'ye bas",
            "Aç'a bas ve çık",
            "Kaydet'; hata 'e tıkla",
        ] {
            assert!(recognize(text, None).is_none(), "{text}");
        }
    }

    #[test]
    fn pointer_commands_require_the_whole_utterance() {
        for (text, action) in [
            ("TIKLA!", "click"),
            ("ÇİFT  TIKLA.", "double_click"),
            ("Sağ tıkla", "right_click"),
            ("AŞAĞI KAYDIR", "scroll_down"),
            ("Yukarı kaydır.", "scroll_up"),
        ] {
            assert_eq!(
                recognize(text, None).unwrap().action.as_deref(),
                Some(action)
            );
            for sentence in [format!("Önce {text}"), format!("{text} sonra bekle")] {
                assert!(without_ui(&sentence).is_none(), "{sentence}");
            }
        }
    }

    #[test]
    fn repeat_requires_a_recent_scroll_and_keeps_its_direction() {
        assert!(recognize("biraz daha", None).is_none());
        assert!(LastScroll::after_success("click").is_none());
        for action in ["scroll_up", "scroll_down"] {
            let mut scroll = LastScroll::after_success(action).unwrap();
            assert_eq!(
                recognize("Biraz daha.", Some(scroll))
                    .unwrap()
                    .action
                    .as_deref(),
                Some(action)
            );
            assert!(recognize("Biraz daha bekle", Some(scroll)).is_none());
            scroll.when -= Duration::from_secs(16);
            assert!(recognize("biraz daha", Some(scroll)).is_none());
        }
    }

    #[test]
    fn dictation_cannot_trigger_a_command() {
        for text in [
            "",
            "...",
            "önemli bir nokta var",
            "tıklamadan geç",
            "uygulamayı kapatmayı düşünüyorum",
            "tıkla dedim",
            "Safari'yi aç dedim",
            "Şimdi Safari'yi aç",
            "Eve geç",
            "Pencereyi aç",
            "Bir şey söyle. Finder'a geç",
            "Safari'yi aç ve Finder'a geç",
            "/bin/sh'ı aç",
            "-a Safari'yi aç",
            "Safari'yi; aç",
            "buraya tıkla",
            "Şimdi Tamam'a bas",
            "Önce Kaydet'e tıkla",
            "Bu metni yaz. Tamam'a tıkla",
            "Biraz daha anlat.",
            "Lütfen sesi kıs",
            "Sesi artır. Devam et.",
            "Parlaklığı azalt ve ekran görüntüsü al",
            "“Ekran görüntüsü al” yaz.",
            "ekran görüntüsü alınacak",
            "tıkla, sağ tıkla",
            "sağ tıkla mı?",
        ] {
            assert!(without_ui(text).is_none(), "{text}");
        }
    }
}

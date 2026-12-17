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
    // Sözcükleri birleştirme ve ikinci bir cümleyi kırpma.
    let text = text.trim_matches(|c: char| c.is_whitespace() || ".,!?;:…“”\"".contains(c));
    lowercase(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn recognize(text: &str, previous_scroll: Option<LastScroll>) -> Option<TranscribeResult> {
    let action = match normalize(text).as_str() {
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
        _ => return None,
    };
    Some(TranscribeResult {
        local: true,
        result_type: "command".into(),
        text: text.to_owned(),
        action: Some(action.into()),
        params: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
                assert!(recognize(&sentence, None).is_none(), "{sentence}");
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
            "buraya tıkla",
            "Biraz daha anlat.",
            "Lütfen sesi kıs",
            "Sesi artır. Devam et.",
            "Parlaklığı azalt ve ekran görüntüsü al",
            "“Ekran görüntüsü al” yaz.",
            "ekran görüntüsü alınacak",
            "tıkla, sağ tıkla",
            "sağ tıkla mı?",
        ] {
            assert!(recognize(text, None).is_none(), "{text}");
        }
    }
}

// Millow — Groq'un özgün Türkçe sözünü, yalnızca bütünü komutsa yönlendir.

use crate::transcriber::TranscribeResult;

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

pub fn recognize(text: &str) -> Option<TranscribeResult> {
    let action = match normalize(text).as_str() {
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
            let command = recognize(text).unwrap();
            assert_eq!(command.result_type, "command");
            assert_eq!(command.action.as_deref(), Some(action));
            assert!(command.params.is_none());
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
            assert!(recognize(text).is_none(), "{text}");
        }
    }
}

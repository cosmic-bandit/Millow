// Etiketleri yalnızca tam adlarıyla ve açıkça tanımlanmış çevirileriyle eşleştir.
use super::osascript;

const SCRIPT: &str = include_str!("press_label.js");
const GROUPS: &[&[&str]] = &[
    &["Tamam", "OK"],
    &["İptal", "Cancel", "Vazgeç"],
    &["Evet", "Yes"],
    &["Hayır", "No"],
    &["Kaydet", "Save"],
    &["Farklı Kaydet", "Save As"],
    &["Aç", "Open"],
    &["Kapat", "Close"],
    &["Yeni", "New"],
    &["Yeni Pencere", "New Window"],
    &["Yeni Sekme", "New Tab"],
    &["Ayarlar", "Settings", "Preferences", "Tercihler"],
    &["Dosya", "File"],
    &["Düzen", "Düzenle", "Edit"],
    &["Görüntü", "Görünüm", "View"],
    &["Pencere", "Window"],
    &["Yardım", "Help"],
    &["Geri", "Back"],
    &["İleri", "Next"],
    &["Devam", "Continue"],
    &["Bitti", "Done"],
    &["Uygula", "Apply"],
    &["Paylaş", "Share"],
    &["Gönder", "Send"],
    &["Ara", "Search"],
    &["Bul", "Find"],
    &["Yazdır", "Print"],
    &["Kopyala", "Copy"],
    &["Yapıştır", "Paste"],
    &["Geri Al", "Undo"],
    &["Tümünü Seç", "Select All"],
];

fn folded(name: &str) -> String {
    name.replace(['İ', 'ı'], "i").to_lowercase()
}

fn aliases(name: &str) -> Option<&'static [&'static str]> {
    let key = folded(name);
    GROUPS
        .iter()
        .copied()
        .find(|group| group.iter().any(|candidate| folded(candidate) == key))
}

// Genel etiket komutu üzerinden silme ve kaydetmeden çıkma ekleme.
fn allowed(name: &str) -> bool {
    let key = folded(name);
    !key.split(|c: char| !c.is_alphanumeric()).any(|word| {
        matches!(
            word,
            "sil"
                | "silinsin"
                | "kaldir"
                | "çöpe"
                | "çöpü"
                | "boşalt"
                | "sifirla"
                | "kaydetme"
                | "delete"
                | "erase"
                | "remove"
                | "trash"
                | "discard"
                | "reset"
                | "uninstall"
                | "format"
                | "restart"
                | "shutdown"
        )
    }) && ![
        "zorla çık",
        "bilgisayarı kapat",
        "satın al",
        "force quit",
        "shut down",
        "yeniden başlat",
        "kaydetmeden",
    ]
    .iter()
    .any(|phrase| key.contains(&folded(phrase)))
}

fn query(mode: &str, name: &str) -> Result<String, String> {
    if !allowed(name) {
        return Err("Bu etiket sesli kontrole kapalı".into());
    }
    let mut args = vec![mode];
    if let Some(group) = aliases(name) {
        args.extend_from_slice(group);
    } else {
        args.push(name);
    }
    osascript("JavaScript", SCRIPT, &args)
}

pub(crate) fn resolve(names: &[String], explicit: bool) -> Option<String> {
    resolve_with(names, explicit, |name| {
        query("find", name).as_deref() == Ok("found")
    })
}

pub(crate) fn resolve_with(
    names: &[String],
    explicit: bool,
    exists: impl Fn(&str) -> bool,
) -> Option<String> {
    // Belirsiz ek ya da serbest çok sözcüklü hedef ancak bütün adı öndeki
    // arayüzde varsa komuttur. "Önce Tamam'a bas" içinden "Tamam" çıkarma.
    let mut matches = names.iter().filter(|name| {
        allowed(name)
            && (aliases(name).is_some() || (explicit && !name.contains(' ')) || exists(name))
    });
    let name = matches.next()?;
    matches.next().is_none().then(|| name.clone())
}

pub(super) fn press(name: &str) -> Result<String, String> {
    match query("press", name)?.as_str() {
        "pressed" => Ok(format!("{name} öğesine basıldı")),
        _ => Err(format!("Öndeki uygulamada “{name}” bulunamadı")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_translated_labels_but_never_substrings() {
        assert_eq!(aliases("İPTAL"), aliases("Cancel"));
        assert!(aliases("TAMAM").unwrap().contains(&"OK"));
        assert!(aliases("Save As").unwrap().contains(&"Farklı Kaydet"));
        assert!(aliases("Önce Tamam").is_none());
        assert!(aliases("Save A").is_none());
    }

    #[test]
    fn ambiguous_targets_need_one_exact_control() {
        let names = ["Özel Hedef".into()];
        assert!(resolve_with(&names, true, |_| false).is_none());
        assert_eq!(
            resolve_with(&names, true, |n| n == "Özel Hedef"),
            Some("Özel Hedef".into())
        );
        let ambiguous = ["Özel".into(), "Özely".into()];
        assert!(resolve_with(&ambiguous, false, |_| true).is_none());
    }

    #[test]
    fn rejects_destructive_labels_before_lookup_or_execution() {
        for label in [
            "Sil",
            "Kalıcı Olarak Sil",
            "Delete",
            "Move to Trash",
            "Discard Changes",
            "Kaydetme",
            "Çöpü Boşalt",
            "Force Quit",
            "ZORLA ÇIK",
            "Bilgisayarı Kapat",
        ] {
            assert!(!allowed(label), "{label}");
            assert!(resolve_with(&[label.into()], true, |_| true).is_none());
        }
    }
}

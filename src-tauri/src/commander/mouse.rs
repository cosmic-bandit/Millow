// CGEvent ile işaretçinin o anki konumunda tıkla veya dikey kaydır.
use core_graphics::event::{
    CGEvent, CGEventFlags, CGEventTapLocation, CGEventType, CGMouseButton, EventField,
    ScrollEventUnit,
};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};

extern "C" {
    fn CGPreflightPostEventAccess() -> bool;
}

pub(super) fn execute(action: &str) -> Result<String, String> {
    // SAFETY: CoreGraphics'in parametresiz izin sorgusu, istem göstermez.
    if !unsafe { CGPreflightPostEventAccess() } {
        return Err("Fare kontrolü için Millow'a Erişilebilirlik izni verin".into());
    }

    let (events, message) = prepare(action)?;
    for event in events {
        event.post(CGEventTapLocation::HID);
    }
    Ok(message.into())
}

// Her çiftin iki olayını da gönderimden önce hazırla. Oluşturma hatasında
// fare basılı kalmaz, testler de masaüstüne olay göndermeden çalışabilir.
fn prepare(action: &str) -> Result<(Vec<CGEvent>, &'static str), String> {
    let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState)
        .map_err(|_| "Fare olay kaynağı oluşturulamadı")?;
    let mut events = Vec::new();
    let message = match action {
        "scroll_up" | "scroll_down" => {
            let up = action == "scroll_up";
            let lines = if up { 6 } else { -6 };
            let event = CGEvent::new_scroll_event(source, ScrollEventUnit::LINE, 1, lines, 0, 0)
                .map_err(|_| "Kaydırma olayı oluşturulamadı")?;
            events.push(event);
            if up {
                "Yukarı kaydırıldı"
            } else {
                "Aşağı kaydırıldı"
            }
        }
        "click" | "double_click" | "right_click" => {
            use CGEventType::*;
            let position = CGEvent::new(source.clone())
                .map_err(|_| "İşaretçi konumu alınamadı")?
                .location();
            let (button, pair) = if action == "right_click" {
                (CGMouseButton::Right, [RightMouseDown, RightMouseUp])
            } else {
                (CGMouseButton::Left, [LeftMouseDown, LeftMouseUp])
            };
            let count = if action == "double_click" { 2 } else { 1 };
            for click in 1..=count {
                for kind in pair {
                    let event = CGEvent::new_mouse_event(source.clone(), kind, position, button)
                        .map_err(|_| "Tıklama olayı oluşturulamadı")?;
                    event.set_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE, click);
                    events.push(event);
                }
            }
            match action {
                "right_click" => "Sağ tıklandı",
                "double_click" => "Çift tıklandı",
                _ => "Tıklandı",
            }
        }
        _ => return Err("Bilinmeyen fare komutu".into()),
    };
    for event in &events {
        event.set_flags(CGEventFlags::empty());
    }
    Ok((events, message))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn click_events_are_paired_at_one_position() {
        use CGEventType::*;
        for (action, down, up, count) in [
            ("click", LeftMouseDown, LeftMouseUp, 1),
            ("double_click", LeftMouseDown, LeftMouseUp, 2),
            ("right_click", RightMouseDown, RightMouseUp, 1),
        ] {
            let (events, _) = prepare(action).unwrap();
            assert_eq!(events.len(), 2 * count);
            for (i, event) in events.iter().enumerate() {
                let kind = if i % 2 == 0 { down } else { up };
                assert_eq!(event.get_type() as u32, kind as u32);
                assert_eq!(event.location().x, events[0].location().x);
                assert_eq!(event.location().y, events[0].location().y);
                assert_eq!(
                    event.get_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE),
                    1 + i as i64 / 2
                );
                assert!(event.get_flags().is_empty());
            }
        }
    }

    #[test]
    fn scroll_is_vertical_and_signed() {
        for (action, delta) in [("scroll_up", 6), ("scroll_down", -6)] {
            let (events, _) = prepare(action).unwrap();
            assert_eq!(events.len(), 1);
            assert_eq!(
                events[0].get_integer_value_field(EventField::SCROLL_WHEEL_EVENT_DELTA_AXIS_1),
                delta
            );
            assert_eq!(
                events[0].get_integer_value_field(EventField::SCROLL_WHEEL_EVENT_DELTA_AXIS_2),
                0
            );
        }
    }
}

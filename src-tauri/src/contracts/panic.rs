//! Panic-payload rendering shared by the dispatch guard and the no-progress
//! watchdog (issue #321). Pure: no domain state, so it can sit in the contract
//! layer while both consumers depend on it in the inward direction.

/// Extract a human-readable message from a panic payload (the `Err` variant of
/// `catch_unwind`, issue #321). Covers `&str` and `String` — the two common
/// payload types; anything else degrades to a placeholder so the detail string
/// is never empty. MSRV 1.80 precludes `std::panic::panic_message` (1.81+).
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        s.to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "<non-string panic payload>".to_string()
    }
}

/// Render the shared panic detail line (issue #321): `panicked in <site>:
/// <message>`, logged at error level and returned so each caller picks the
/// envelope (a `Termination` on the loop paths, a tool-error result on the
/// gateway). The log target stays the dispatch one both consumers
/// historically shared.
pub(crate) fn panic_detail(site: &str, payload: &(dyn std::any::Any + Send)) -> String {
    let detail = format!("panicked in {site}: {}", panic_message(payload));
    log::error!(target: "toptopduck::turn_dispatch", "{detail}");
    detail
}

#[cfg(test)]
mod tests {
    use super::panic_message;

    // --- panic_message unit tests ------------------------------------------

    #[test]
    fn panic_message_extracts_str_payload() {
        assert_eq!(panic_message(&"boom"), "boom");
    }

    #[test]
    fn panic_message_extracts_string_payload() {
        assert_eq!(panic_message(&String::from("owned boom")), "owned boom");
    }

    #[test]
    fn panic_message_fallback_for_non_string_payload() {
        let payload: Box<dyn std::any::Any + Send> = Box::new(42u32);
        assert_eq!(panic_message(&*payload), "<non-string panic payload>");
    }
}

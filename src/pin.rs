//! Session pinning: a session stays on the model it started with for a
//! route, because a provider's prompt cache belongs to one model. Changing
//! model mid-session means the next turn pays full price for the whole
//! context again, so a change waits for a moment when that costs nothing
//! (the cache has gone cold) or is worth it (the engine is moving up after
//! trouble).

use serde_json::{Value, json};

use crate::config::Pin;

/// What pinning did with one turn's fresh choice.
#[derive(Debug, PartialEq)]
pub struct Settled {
    pub model: String,
    /// True when the fresh choice was set aside.
    pub held: bool,
    pub note: Value,
}

/// `current` is the model the session is on for this route and how long ago
/// the route last sent a turn. `moves_up` says the fresh choice is the
/// engine escalating to a more capable model.
pub fn settle(
    mode: Pin,
    ttl_seconds: u64,
    current: Option<(&str, Option<i64>)>,
    fresh: &str,
    moves_up: bool,
) -> Settled {
    let Some((on, idle)) = current else {
        return Settled { model: fresh.into(), held: false, note: json!({ "state": "new" }) };
    };
    if on == fresh {
        return Settled { model: fresh.into(), held: false, note: json!({ "state": "kept" }) };
    }
    let warm = idle.is_some_and(|s| s >= 0 && s as u64 <= ttl_seconds);
    let switched = |why: &str| Settled {
        model: fresh.into(),
        held: false,
        note: json!({ "state": "switched", "from": on, "why": why, "idle_seconds": idle, "cache_warm": warm }),
    };
    match mode {
        Pin::Off => switched("pin_off"),
        _ if moves_up => switched("moved_up"),
        Pin::Warm if !warm => switched("cache_cold"),
        _ => Settled {
            model: on.into(),
            held: true,
            note: json!({
                "state": "held", "wanted": fresh, "mode": mode.as_str(),
                "idle_seconds": idle, "ttl_seconds": ttl_seconds,
            }),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_keeps_its_model_until_the_cache_is_cold() {
        let first = settle(Pin::Warm, 300, None, "small", false);
        assert_eq!((first.model.as_str(), first.held), ("small", false));

        // Thirty seconds later a rule wants another model: set aside.
        let held = settle(Pin::Warm, 300, Some(("small", Some(30))), "big", false);
        assert_eq!((held.model.as_str(), held.held), ("small", true));
        assert_eq!(held.note["wanted"], "big");

        // After ten idle minutes the cache is gone, so the change is free.
        let cold = settle(Pin::Warm, 300, Some(("small", Some(600))), "big", false);
        assert_eq!((cold.model.as_str(), cold.note["why"].as_str()), ("big", Some("cache_cold")));

        // `session` holds however long the gap; `off` never holds.
        assert!(settle(Pin::Session, 300, Some(("small", Some(600))), "big", false).held);
        assert!(!settle(Pin::Off, 300, Some(("small", Some(1))), "big", false).held);
    }

    #[test]
    fn moving_up_after_trouble_is_allowed_through_a_pin() {
        let up = settle(Pin::Session, 300, Some(("small", Some(5))), "big", true);
        assert_eq!((up.model.as_str(), up.note["why"].as_str()), ("big", Some("moved_up")));
        // Coming back down is a plain change, and waits.
        assert!(settle(Pin::Warm, 300, Some(("big", Some(5))), "small", false).held);
    }
}

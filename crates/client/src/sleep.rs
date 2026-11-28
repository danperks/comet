//! Wording for a chat whose agent is asleep (Zeron's `sleep` tool), shared by
//! every viewer so the phone reads exactly like the desktop
//! (`crates/ui/src/agent_sleep.rs`). The sleep itself lives on the chat's host
//! engine (`WatchSleeps` / `WakeNow`); a viewer only follows it.

use zeron_proto::sleep::{describe_gap, wake_message};

/// The line above the composer while a chat sleeps. Past its wake time and
/// still listed means the timer fired and the wake prompt is in flight.
pub fn trailer_label(remaining_ms: i64) -> String {
    if remaining_ms <= 0 {
        "Waking up…".to_owned()
    } else {
        format!("Sleeping · wakes in {}", describe_gap(remaining_ms))
    }
}

/// A delivered wake prompt, drawn as a badge ("Woke after 2 hours") instead of
/// a user bubble: the prompt is instructions to the model, not something the
/// user typed. `None` for any message a person wrote.
pub fn wake_badge_label(text: &str) -> Option<String> {
    let wake = wake_message(text)?;
    Some(match (wake.slept_for, wake.skipped) {
        (Some(gap), true) => format!("Woken early after {gap}"),
        (Some(gap), false) => format!("Woke after {gap}"),
        (None, _) => "Woke up".to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeron_proto::sleep::{SleepRecord, wake_prompt};

    #[test]
    fn the_trailer_counts_down_then_announces_the_wake() {
        assert_eq!(trailer_label(300_000), "Sleeping · wakes in 5 minutes");
        assert_eq!(
            trailer_label(5_400_000),
            "Sleeping · wakes in 1 hour 30 minutes"
        );
        assert_eq!(trailer_label(0), "Waking up…");
        assert_eq!(trailer_label(-1_000), "Waking up…");
    }

    /// Read back from the host's own prompt, so a wording change there breaks
    /// here instead of turning badges back into bubbles.
    #[test]
    fn a_delivered_wake_reads_back_as_a_badge() {
        let record = SleepRecord {
            id: "sleep-1".into(),
            chat_id: "chat-1".into(),
            wake_at_ms: 7_200_000,
            slept_at_ms: 0,
            reason: Some("the deploy to finish".into()),
            wake_prompt: Some("check the smoke tests".into()),
            until_chats: Vec::new(),
        };
        let on_time = wake_prompt(&record, record.wake_at_ms, &[]);
        assert_eq!(
            wake_badge_label(&on_time).as_deref(),
            Some("Woke after 2 hours")
        );
        let early = wake_prompt(&record, 120_000, &[]);
        assert_eq!(
            wake_badge_label(&early).as_deref(),
            Some("Woken early after 2 minutes")
        );
        assert_eq!(wake_badge_label("Waking up.").as_deref(), Some("Woke up"));
    }

    #[test]
    fn an_ordinary_message_about_waking_stays_a_bubble() {
        assert_eq!(wake_badge_label("Waking up now, are you there?"), None);
        assert_eq!(wake_badge_label("I woke up after 30 seconds"), None);
    }
}

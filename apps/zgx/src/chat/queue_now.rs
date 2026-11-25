//! A queued message sent now, stopping the turn that runs. The Forge patch
//! `queue-send-now`, ported from the GPUI app (crates/ui `queue_pop.rs`,
//! `queue.rs` and the empty-Enter branch of `composer.rs` at `bc422ebff`),
//! under Dan's rule of 2026-11-20: Enter queues, and Enter on an empty
//! composer sends the next queued message now, so a message typed and
//! entered twice is queued, then sent at once.
//!
//! What scripts see, on each row of `chat.session`'s `queue`:
//!   `now`   true where the row can be sent now (its host runs queue
//!           actions, and nothing holds the row). The composer's empty
//!           Enter takes the first row if it says so (ds/forge_queue_now),
//!           and a row that says so has "Send now (interrupt)" beside
//!           Edit and Remove while a turn runs.
//! And of `chat.queue`: `op = "now"`, the engine's `SendQueuedMessageNow`
//! whatever the agent takes mid-turn, where `op = "send"` steers one that
//! takes a word.

use serde_json::Value as Json;

/// What a host that sends a queued row on request advertises
/// (crates/proto `capabilities::MESSAGE_QUEUE_ACTIONS_V1`).
const QUEUE_ACTIONS: &str = zeron_proto::capabilities::MESSAGE_QUEUE_ACTIONS_V1;

/// Whether the device a chat runs on sends a queued row on request. This
/// one does (the interface serves only an engine as new as itself); another
/// by what its row advertises, or what its Forge version implies. One the
/// engine hasn't listed is taken not to.
pub(super) fn host_runs_actions(here: bool, device: Option<Json>) -> bool {
    here || device
        .and_then(|row| serde_json::from_value::<zeron_proto::Device>(row).ok())
        .is_some_and(|device| device.supports(QUEUE_ACTIONS))
}

/// Whether the device `chat` runs on sends a queued row on request.
pub(super) fn runs_actions(here: Option<&str>, chat: &Json) -> bool {
    match chat["deviceId"].as_str() {
        // (Not known yet: a chat just made here.)
        None => true,
        Some(device) => host_runs_actions(here == Some(device), crate::sessions::device_row(device)),
    }
}

/// Whether a queued row can be sent now: no edit's lease and no review
/// holds it.
pub(super) fn sendable(row: &Json, host_runs_actions: bool) -> bool {
    host_runs_actions && row["deliveryGate"].is_null()
}

/// The row an empty Enter sends: the top of the queue, the one that would
/// run next, unless an edit or a review holds it or the host cannot run
/// queue actions. (The rule the script follows by each row's `now`; kept
/// here with the GPUI app's tests.)
#[cfg(test)]
fn pop_target(queue: &[Json], host_runs_actions: bool) -> Option<&str> {
    let head = queue.first()?;
    sendable(head, host_runs_actions).then(|| head["id"].as_str()).flatten()
}

/// The engine's call for a queued row sent on: `now` stops the turn and
/// runs it; `send` steers it into a turn whose agent takes a word, and
/// otherwise sends it the same way.
pub(super) fn method(op: &str, running: bool, steers: bool) -> Option<&'static str> {
    match op {
        "send" if running && steers => Some("SteerQueuedMessageNow"),
        "send" | "now" => Some("SendQueuedMessageNow"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn row(id: &str) -> Json {
        json!({ "id": id, "text": id, "issuedBy": "device" })
    }

    // -- crates/ui/src/queue_pop.rs's tests ----------------------------------

    #[test]
    fn an_empty_enter_sends_the_top_row_not_the_latest() {
        let rows = [row("first"), row("second")];
        assert_eq!(pop_target(&rows, true), Some("first"));
    }

    #[test]
    fn nothing_pops_without_a_row_or_a_host_that_runs_queue_actions() {
        assert_eq!(pop_target(&[], true), None);
        assert_eq!(pop_target(&[row("only")], false), None);
    }

    #[test]
    fn a_held_row_is_left_alone() {
        let mut held = row("held");
        held["deliveryGate"] = json!({ "kind": "reviewRequired", "previousLeaseId": "", "ownerDeviceId": "", "sinceMs": 0, "baseTextHash": "" });
        assert_eq!(pop_target(&[held.clone()], true), None);
        // (Nor the one behind it: the head is what would run next.)
        assert_eq!(pop_target(&[held, row("behind")], true), None);
        let mut editing = row("editing");
        editing["deliveryGate"] = json!({ "kind": "editing", "leaseId": "l", "ownerDeviceId": "phone" });
        assert_eq!(pop_target(&[editing], true), None);
    }

    // -- the host ------------------------------------------------------------

    #[test]
    fn a_host_runs_queue_actions_by_what_it_advertises_or_its_forge_version_implies() {
        let device = |version: &str, capabilities: &[&str]| {
            Some(json!({ "id": "box", "name": "Box", "platform": "linux", "lastSeenAt": null, "version": version, "capabilities": capabilities }))
        };
        assert!(host_runs_actions(false, device("0.3.10", &[QUEUE_ACTIONS])));
        assert!(!host_runs_actions(false, device("0.3.10", &["message-queue-v1"])));
        // A Forge engine from before capabilities were advertised.
        assert!(host_runs_actions(false, device("0.1.41.202610081025", &[])));
        assert!(!host_runs_actions(false, device("0.1.40", &[])));
        // This device's engine is the interface's own; one not listed isn't known to.
        assert!(host_runs_actions(true, None));
        assert!(!host_runs_actions(false, None));
    }

    #[test]
    fn send_now_stops_the_turn_whatever_the_agent_takes_mid_turn() {
        for (running, steers) in [(true, true), (true, false), (false, true), (false, false)] {
            assert_eq!(method("now", running, steers), Some("SendQueuedMessageNow"));
        }
        // The row's own Steer or Send next, as it was.
        assert_eq!(method("send", true, true), Some("SteerQueuedMessageNow"));
        assert_eq!(method("send", true, false), Some("SendQueuedMessageNow"));
        assert_eq!(method("send", false, true), Some("SendQueuedMessageNow"));
        assert_eq!(method("remove", true, true), None);
    }
}

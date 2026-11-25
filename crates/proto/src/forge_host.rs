//! Features of chats hosted by Forge engines.
//!
//! A Forge engine (the `0.1.x` line) keeps the same synced queue on the chat
//! doc and serves the same queue RPCs a Zeron engine does, but it predates
//! capability advertisement: its device row carries no `capabilities`. A
//! reader that trusted that row would refuse to queue behind a running turn,
//! so the queue features a Forge host is known to have are implied from its
//! version instead.

use crate::capabilities;

/// First Forge build whose engine hosts the synced message queue.
const QUEUE_MIN_PATCH: u64 = 41;

/// Whether `version` is a Forge engine build: `0.1.<patch>` with an optional
/// build stamp, like `0.1.41.202610081025`.
fn forge_patch(version: &str) -> Option<u64> {
    let mut parts = version.trim().split('.');
    let major: u64 = parts.next()?.parse().ok()?;
    let minor: u64 = parts.next()?.parse().ok()?;
    let patch = parts.next()?;
    let patch: u64 = patch.split(['-', '+']).next()?.parse().ok()?;
    (major == 0 && minor == 1).then_some(patch)
}

/// Whether the device row belongs to a Forge engine that predates capability
/// advertisement.
pub fn is_forge_host(version: Option<&str>, advertised: &[String]) -> bool {
    advertised.is_empty() && version.and_then(forge_patch).is_some()
}

/// Capabilities a Forge host has without advertising them: the message queue,
/// its send-now and remove actions, and attachments on queued rows (uploaded
/// to the host before the row is written, and sent with the prompt when it
/// is dispatched). Clean attachment text stays off, so a row's text keeps
/// the attachment trailer: Forge's Steer command carries text alone.
pub fn implied_capability(version: Option<&str>, advertised: &[String], capability: &str) -> bool {
    matches!(
        capability,
        capabilities::MESSAGE_QUEUE_V1
            | capabilities::MESSAGE_QUEUE_ACTIONS_V1
            | capabilities::MESSAGE_QUEUE_ATTACHMENTS_V1
    ) && is_forge_host(version, advertised)
        && version
            .and_then(forge_patch)
            .is_some_and(|patch| patch >= QUEUE_MIN_PATCH)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_forge_build_is_implied_to_queue_with_attachments_in_the_text() {
        let none: Vec<String> = Vec::new();
        let version = Some("0.1.41.202610081025");
        assert!(implied_capability(
            version,
            &none,
            capabilities::MESSAGE_QUEUE_V1
        ));
        assert!(implied_capability(
            version,
            &none,
            capabilities::MESSAGE_QUEUE_ACTIONS_V1
        ));
        assert!(implied_capability(
            version,
            &none,
            capabilities::MESSAGE_QUEUE_ATTACHMENTS_V1
        ));
        assert!(!implied_capability(
            version,
            &none,
            capabilities::MESSAGE_QUEUE_CLEAN_ATTACHMENT_TEXT_V1
        ));
        assert!(!implied_capability(
            version,
            &none,
            capabilities::MESSAGE_QUEUE_EDIT_LEASE_V1
        ));
    }

    #[test]
    fn only_forge_builds_without_advertised_capabilities_are_implied() {
        let none: Vec<String> = Vec::new();
        let queue = capabilities::MESSAGE_QUEUE_V1;
        assert!(implied_capability(Some("0.1.41"), &none, queue));
        assert!(!implied_capability(Some("0.1.40"), &none, queue));
        assert!(!implied_capability(Some("0.2.105"), &none, queue));
        assert!(!implied_capability(None, &none, queue));
        assert!(!implied_capability(Some("junk"), &none, queue));
        // A host that advertises anything speaks for itself.
        let advertised = vec!["harness-updates-v1".to_owned()];
        assert!(!implied_capability(Some("0.1.41"), &advertised, queue));
    }
}

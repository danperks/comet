//! "Jump to first unread": where a reopened chat's new messages start.
//!
//! A chat's `last_seen_at` is bumped the moment it is viewed, so a viewport
//! snapshots the marker *before* marking the chat seen and asks here which
//! transcript message is the first one newer than it. Pure and shared so the
//! phone and the desktop point at the same message for the same transcript.

/// One transcript message, as much of it as the rule needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnreadCandidate<'a> {
    pub id: &'a str,
    /// Epoch millis (the entry's `created_at`).
    pub created_at_ms: i64,
    /// A user-role row (a person's prompt, or a message another chat's agent
    /// delivered into this one).
    pub from_user: bool,
    /// The device that wrote the row. Hosts stamp their own id on user rows
    /// they write for a remote sender, so a viewport's own sends are also
    /// matched by id (see `sent_from_here`).
    pub device_id: &'a str,
}

/// The target of the one-shot jump button.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirstUnread {
    /// The first message newer than the seen marker (transcript order).
    pub entry_id: String,
    /// Every such message, that one included.
    pub count: u32,
}

/// The first message created after `seen_before_open_ms` — the chat's
/// `last_seen_at` as it stood before this visit marked it seen — and how many
/// there are. `None` for the marker means the chat was never seen anywhere:
/// everything counts. Messages the person sent from this device are theirs,
/// not news: a user row is skipped when its writer is `own_device_id` or
/// `sent_from_here(id)` says this device issued it. Replies from agents and
/// deliveries from other chats are user rows written by the host, so they
/// count. `None` when nothing is unread.
pub fn first_unread<'a>(
    messages: impl IntoIterator<Item = UnreadCandidate<'a>>,
    seen_before_open_ms: Option<i64>,
    own_device_id: &str,
    sent_from_here: impl Fn(&str) -> bool,
) -> Option<FirstUnread> {
    let mut first: Option<String> = None;
    let mut count = 0u32;
    for message in messages {
        if seen_before_open_ms.is_some_and(|seen| message.created_at_ms <= seen) {
            continue;
        }
        if message.from_user && (message.device_id == own_device_id || sent_from_here(message.id)) {
            continue;
        }
        count += 1;
        if first.is_none() {
            first = Some(message.id.to_owned());
        }
    }
    first.map(|entry_id| FirstUnread { entry_id, count })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(id: &'static str, at: i64) -> UnreadCandidate<'static> {
        UnreadCandidate {
            id,
            created_at_ms: at,
            from_user: false,
            device_id: "host",
        }
    }

    fn user(id: &'static str, at: i64, device_id: &'static str) -> UnreadCandidate<'static> {
        UnreadCandidate {
            id,
            created_at_ms: at,
            from_user: true,
            device_id,
        }
    }

    fn none(_: &str) -> bool {
        false
    }

    #[test]
    fn first_unread_is_the_first_message_after_the_marker() {
        let transcript = [
            user("u1", 100, "host"),
            agent("a1", 200),
            user("u2", 300, "host"),
            agent("a2", 400),
            agent("a3", 500),
        ];
        assert_eq!(
            first_unread(transcript, Some(250), "phone", none),
            Some(FirstUnread {
                entry_id: "u2".into(),
                count: 3
            })
        );
    }

    #[test]
    fn nothing_unread_when_everything_predates_the_marker() {
        let transcript = [user("u1", 100, "host"), agent("a1", 200)];
        assert_eq!(first_unread(transcript, Some(200), "phone", none), None);
        assert_eq!(first_unread([], Some(0), "phone", none), None);
    }

    #[test]
    fn unread_created_exactly_at_the_marker_is_seen() {
        // `last_seen_at` is stamped after the message it was reading.
        let transcript = [agent("a1", 200), agent("a2", 201)];
        assert_eq!(
            first_unread(transcript, Some(200), "phone", none),
            Some(FirstUnread {
                entry_id: "a2".into(),
                count: 1
            })
        );
    }

    #[test]
    fn unread_counts_everything_for_a_never_seen_chat() {
        let transcript = [user("u1", 100, "host"), agent("a1", 200)];
        assert_eq!(
            first_unread(transcript, None, "phone", none),
            Some(FirstUnread {
                entry_id: "u1".into(),
                count: 2
            })
        );
    }

    #[test]
    fn unread_skips_own_sends_but_not_other_devices_or_deliveries() {
        // The host stamps its own id on user rows it writes for the phone;
        // the phone recognises them by the message ids it issued. A prompt
        // typed on the desktop, and a "[Message from Zeron chat …]" delivery
        // another agent sent, are news.
        let transcript = [
            user("mine-late", 300, "host"),
            user("mine-direct", 310, "phone"),
            user("from-desktop", 320, "host"),
            agent("a1", 400),
        ];
        let own = |id: &str| id == "mine-late";
        assert_eq!(
            first_unread(transcript, Some(250), "phone", own),
            Some(FirstUnread {
                entry_id: "from-desktop".into(),
                count: 2
            })
        );
    }

    #[test]
    fn unread_first_target_can_be_an_agent_reply_after_own_prompt() {
        let transcript = [
            user("mine", 300, "host"),
            agent("a1", 400),
            agent("a2", 500),
        ];
        assert_eq!(
            first_unread(transcript, Some(250), "phone", |id| id == "mine"),
            Some(FirstUnread {
                entry_id: "a1".into(),
                count: 2
            })
        );
    }

    #[test]
    fn unread_ignores_own_device_for_agent_rows() {
        // An assistant row stamped with this device's id (a local engine)
        // is still something the person has not read.
        let transcript = [UnreadCandidate {
            id: "a1",
            created_at_ms: 400,
            from_user: false,
            device_id: "phone",
        }];
        assert_eq!(
            first_unread(transcript, Some(250), "phone", none),
            Some(FirstUnread {
                entry_id: "a1".into(),
                count: 1
            })
        );
    }
}

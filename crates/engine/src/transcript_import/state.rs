//! Normalized chat state carried across from a foreign provider.
//!
//! Zeron has exactly three persistent surfaces that drive a chat's dot: the
//! synced seen marker (`lastSeenAt`), the `archived` flag, and the live
//! session-status row. This module turns whatever a provider actually exposes
//! into those three, and nothing else — no status is invented from message text.
//!
//! The important default is [`ReadState::Unknown`] → **read**. Historical
//! transcripts carry no read marker, and leaving `lastSeenAt` unset makes
//! [`zeron_proto::Chat::unseen`] true, which paints every imported chat with
//! the green "finished, ready for you" dot.

use zeron_proto::{SessionStatus, view::SESSION_STALE_MS};

/// Whether the provider says the user has seen the chat's latest activity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReadState {
    /// Provider exposes no read marker (every transcript-only source).
    #[default]
    Unknown,
    Read,
    Unread,
}

/// Where the chat's last run got to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Lifecycle {
    #[default]
    Unknown,
    /// A run was in flight when the provider last wrote its state.
    Running,
    /// Blocked on the user (a pending tool approval / question).
    Waiting,
    Completed,
    Failed,
    Cancelled,
}

impl Lifecycle {
    /// States that still want something from the user, as opposed to a
    /// terminal outcome that is just history.
    pub fn is_pending(self) -> bool {
        matches!(self, Self::Running | Self::Waiting | Self::Failed)
    }
}

/// Everything an importer learned about a chat's state, before it is mapped
/// onto Zeron's registry fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ImportedState {
    pub read: ReadState,
    pub lifecycle: Lifecycle,
    /// `None` when the provider has no archive concept.
    pub archived: Option<bool>,
}

impl ImportedState {
    pub fn read(read: ReadState) -> Self {
        Self {
            read,
            ..Self::default()
        }
    }

    pub fn lifecycle(lifecycle: Lifecycle) -> Self {
        Self {
            lifecycle,
            ..Self::default()
        }
    }

    pub fn with_read(mut self, read: ReadState) -> Self {
        self.read = read;
        self
    }

    pub fn with_lifecycle(mut self, lifecycle: Lifecycle) -> Self {
        self.lifecycle = lifecycle;
        self
    }

    pub fn with_archived(mut self, archived: bool) -> Self {
        self.archived = Some(archived);
        self
    }

    /// Fill in only what this state does not already know. The receiver is the
    /// more authoritative source (a provider's own index beats anything
    /// inferred from the tail of a transcript).
    pub fn or(self, fallback: Self) -> Self {
        Self {
            read: if self.read == ReadState::Unknown {
                fallback.read
            } else {
                self.read
            },
            lifecycle: if self.lifecycle == Lifecycle::Unknown {
                fallback.lifecycle
            } else {
                self.lifecycle
            },
            archived: self.archived.or(fallback.archived),
        }
    }

    /// Map onto the registry fields. `activity_ms` is the chat's last activity;
    /// `observed_ms` is when we learned this state (the transcript's own
    /// activity for file imports, the poll clock for Cursor Cloud).
    pub fn resolve(&self, activity_ms: i64, observed_ms: i64, now_ms: i64) -> AppliedState {
        // A lifecycle is only believed live inside the same window the UI uses
        // to expire session rows — otherwise "was running when the app quit
        // three weeks ago" would render as an eternal Working dot.
        let live = now_ms.saturating_sub(observed_ms) <= SESSION_STALE_MS;
        let session = live
            .then(|| match self.lifecycle {
                Lifecycle::Running => Some(SessionStatus::Working),
                Lifecycle::Waiting => Some(SessionStatus::AwaitingInput),
                Lifecycle::Failed => Some(SessionStatus::Errored),
                _ => None,
            })
            .flatten();
        let unread = match self.read {
            ReadState::Unread => true,
            ReadState::Read => false,
            // A run that failed moments ago is a notification; a run that
            // failed last month is history.
            ReadState::Unknown => live && self.lifecycle.is_pending(),
        };
        AppliedState {
            seen_at_ms: (!unread).then_some(activity_ms),
            session,
            archived: self.archived.unwrap_or(false),
        }
    }
}

/// The registry writes an imported chat's state resolves to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppliedState {
    /// `Some(ms)` stamps the synced seen marker so the chat reads as already
    /// seen. `None` leaves it unseen, keeping the attention dot.
    pub seen_at_ms: Option<i64>,
    /// Live session row to write, when the state is fresh enough to be true.
    pub session: Option<SessionStatus>,
    pub archived: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_786_348_800_000;
    const OLD: i64 = NOW - 30 * 86_400_000;

    #[test]
    fn unknown_history_imports_as_read_with_no_attention() {
        let applied = ImportedState::default().resolve(OLD, OLD, NOW);
        assert_eq!(
            applied.seen_at_ms,
            Some(OLD),
            "seen marker suppresses the dot"
        );
        assert_eq!(applied.session, None);
        assert!(!applied.archived);

        let completed = ImportedState::lifecycle(Lifecycle::Completed).resolve(OLD, OLD, NOW);
        assert_eq!(completed.seen_at_ms, Some(OLD));
        assert_eq!(completed.session, None);
    }

    #[test]
    fn explicit_unread_stays_unread() {
        let applied = ImportedState::read(ReadState::Unread).resolve(OLD, OLD, NOW);
        assert_eq!(applied.seen_at_ms, None);
        assert_eq!(applied.session, None, "unread is not a live run");
    }

    #[test]
    fn live_run_states_write_session_rows() {
        let running = ImportedState::lifecycle(Lifecycle::Running).resolve(NOW, NOW, NOW);
        assert_eq!(running.session, Some(SessionStatus::Working));
        assert_eq!(running.seen_at_ms, None);

        let waiting = ImportedState::lifecycle(Lifecycle::Waiting).resolve(NOW, NOW, NOW);
        assert_eq!(waiting.session, Some(SessionStatus::AwaitingInput));

        let failed = ImportedState::lifecycle(Lifecycle::Failed).resolve(NOW, NOW, NOW);
        assert_eq!(failed.session, Some(SessionStatus::Errored));
        assert_eq!(failed.seen_at_ms, None, "Errored only renders while unseen");
    }

    #[test]
    fn stale_run_states_decay_to_read_history() {
        for lifecycle in [Lifecycle::Running, Lifecycle::Waiting, Lifecycle::Failed] {
            let applied = ImportedState::lifecycle(lifecycle).resolve(OLD, OLD, NOW);
            assert_eq!(applied.session, None, "{lifecycle:?}");
            assert_eq!(applied.seen_at_ms, Some(OLD), "{lifecycle:?}");
        }
    }

    #[test]
    fn cancelled_is_terminal_not_attention() {
        let applied = ImportedState::lifecycle(Lifecycle::Cancelled).resolve(NOW, NOW, NOW);
        assert_eq!(applied.seen_at_ms, Some(NOW));
        assert_eq!(applied.session, None);
    }

    #[test]
    fn provider_read_marker_beats_a_live_failure() {
        let applied = ImportedState::lifecycle(Lifecycle::Failed)
            .with_read(ReadState::Read)
            .resolve(NOW, NOW, NOW);
        assert_eq!(applied.seen_at_ms, Some(NOW));
        assert_eq!(
            applied.session,
            Some(SessionStatus::Errored),
            "status is still true, it just does not nag"
        );
    }

    #[test]
    fn archived_passes_through_when_the_provider_has_the_concept() {
        assert!(
            ImportedState::default()
                .with_archived(true)
                .resolve(OLD, OLD, NOW)
                .archived
        );
        assert!(!ImportedState::default().resolve(OLD, OLD, NOW).archived);
    }
}

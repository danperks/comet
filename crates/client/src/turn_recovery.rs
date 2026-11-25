//! The composer's two turn-recovery affordances for viewer devices, over the
//! shared predicate in [`zeron_doc::turn_outcome`] (the desktop's
//! `crates/ui/src/composer/turn_recovery.rs`, minus GPUI):
//!
//! - a prompt whose turn ended without showing anything goes back in the box,
//!   with a caption saying why it reappeared;
//! - a turn the user stopped part-way through offers Continue, which sends
//!   [`RESUME_PROMPT`] on the same harness session.
//!
//! [`TurnRecovery`] is a pure state machine over [`TurnObservation`]s: no
//! timers. [`TurnView::recheck_at_ms`] tells the platform when to look again
//! while the grace period runs.

use std::sync::Arc;

use zeron_doc::turn_outcome::{self, RECOVERY_GRACE_MS};
use zeron_proto::ChatIndicator;

use crate::attachments::parse_user_message;
use crate::session::{Entry, SessionHandle, SessionSnapshot};
use crate::{Client, MessageRole, PendingKind};

/// What Continue sends. A stopped turn is over — there is no unpause — so
/// continuing is a fresh turn on the same harness session, which reads this
/// with its half-written answer still in context.
pub const RESUME_PROMPT: &str = "Continue where you left off.";

/// The caption over a prompt that came back.
pub const HANDED_BACK_CAPTION: &str = "No reply came back, so your message is in the box again.";

/// The caption beside Continue.
pub const STOPPED_CAPTION: &str = "Stopped.";

/// What to do with an awaited send once its run looks finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettleAction {
    /// Too early to tell — keep the prompt and look again later.
    Wait,
    /// The turn answered (or the box is no longer free): let the prompt go.
    Drop,
    /// The turn said nothing: put the prompt back for editing.
    HandBack,
}

/// `produced` is [`produced_output`] — `None` while the turn's frame is still
/// in flight. Unknowns wait rather than hand back: typing over an answer that
/// lands a moment later is the one outcome worse than doing nothing.
pub fn settle_action(produced: Option<bool>, streaming: bool, box_empty: bool) -> SettleAction {
    match produced {
        None => SettleAction::Wait,
        _ if streaming => SettleAction::Wait,
        Some(true) => SettleAction::Drop,
        // Their new prompt outranks their old one.
        Some(false) if box_empty => SettleAction::HandBack,
        Some(false) => SettleAction::Drop,
    }
}

/// The run behind an awaited send has ended: the session row moved since the
/// send and is not live now.
pub fn run_settled(live: bool, baseline: Option<i64>, now: Option<i64>) -> bool {
    !live && now.is_some() && now != baseline
}

/// [`turn_outcome::produced_output`] over a snapshot's host-written entries.
/// Only the turn after the anchor is copied out; an echo that hasn't landed
/// in the doc is "not knowable yet".
pub fn produced_output(snapshot: &SessionSnapshot, user_message_id: &str) -> Option<bool> {
    let transcript = snapshot.transcript();
    let anchor = transcript.iter().rposition(|e| e.id == user_message_id)?;
    let turn: Vec<_> = transcript[anchor..]
        .iter()
        .map(|e| (*e.message).clone())
        .collect();
    turn_outcome::produced_output(&turn, user_message_id)
}

/// A stopped turn with a partial answer at the tail of the transcript.
pub fn interrupted(snapshot: &SessionSnapshot) -> bool {
    snapshot.transcript().last().is_some_and(|last| {
        turn_outcome::interrupted_tail(std::slice::from_ref(&*last.message)).is_some()
    })
}

/// A send of this device's that went straight to the transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submitted {
    pub message_id: String,
    /// What the user typed (attachment trailer and Appshot context stripped);
    /// `None` when it can't be told (the send isn't watched).
    pub draft: Option<String>,
}

/// Everything recovery reads from a session at one moment.
#[derive(Debug, Clone)]
pub struct TurnObservation {
    pub snapshot: Arc<SessionSnapshot>,
    /// A turn is running or waiting on the user, or a send is on its way.
    pub live: bool,
    pub queue_empty: bool,
    /// The chat row's `last_activity_ms` (moves as the host runs a turn).
    pub row_activity_ms: Option<i64>,
    /// The newest send this device put straight on the transcript.
    pub submitted: Option<Submitted>,
}

impl TurnObservation {
    pub fn read(client: &Client, session: &SessionHandle) -> Self {
        let snapshot = session.snapshot();
        let composer = session.composer();
        let live = !composer.pending_sends.is_empty()
            || matches!(
                composer.live.indicator,
                ChatIndicator::Working | ChatIndicator::AwaitingInput
            );
        let submitted = composer.last_submitted_message_id.as_ref().map(|id| {
            let pending = snapshot.pending.iter().find(|p| &p.message_id == id);
            Submitted {
                message_id: id.clone(),
                draft: match pending {
                    // A steer joins a live turn; image sends aren't handed back.
                    Some(p) if p.kind == PendingKind::Steer || !p.images.is_empty() => None,
                    _ => submitted_draft(&snapshot, id),
                },
            }
        });
        Self {
            live,
            queue_empty: composer.queue.is_empty(),
            row_activity_ms: client
                .workspace()
                .session(session.chat_id())
                .map(|row| row.last_activity_ms),
            submitted,
            snapshot,
        }
    }
}

/// The typed text of user entry `id` (echo or host-written); `None` for an
/// image send or an entry that isn't there.
fn submitted_draft(snapshot: &SessionSnapshot, id: &str) -> Option<String> {
    let entry: &Arc<Entry> = snapshot.entry(id)?;
    if entry.role() != MessageRole::User {
        return None;
    }
    let raw: Vec<&str> = entry
        .parts()
        .iter()
        .filter_map(|p| match p {
            crate::MessagePart::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    let parsed = parse_user_message(&raw.join("\n\n"));
    parsed.images.is_empty().then_some(parsed.text)
}

/// A sent prompt still owed a reply.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Awaited {
    message_id: String,
    draft: String,
    /// The row's activity when the prompt was sent: the run has settled only
    /// once the row moved past it and is no longer live.
    baseline: Option<i64>,
}

/// What the composer shows for recovery right now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnView {
    /// Put this back in the (empty) box — reported once.
    pub hand_back: Option<String>,
    /// The line above the box.
    pub caption: Option<String>,
    /// Show Continue beside the caption.
    pub offer_continue: bool,
    /// Look again at this time even if nothing changes (the grace deadline).
    pub recheck_at_ms: Option<i64>,
}

#[derive(Debug, Default)]
pub struct TurnRecovery {
    /// The last submission already considered (the one current when the
    /// screen opened counts as considered).
    seen: Option<String>,
    /// A submission that isn't the user's words (Continue).
    unwatched: Option<String>,
    awaited: Option<Awaited>,
    settle_at: Option<i64>,
    handed_back: Option<String>,
}

impl TurnRecovery {
    /// Start from `first`: whatever was sent before the screen opened is not
    /// this screen's to hand back.
    pub fn new(first: &TurnObservation) -> Self {
        Self {
            seen: first.submitted.as_ref().map(|s| s.message_id.clone()),
            ..Self::default()
        }
    }

    /// The prompt that came back, until the user edits it.
    pub fn handed_back(&self) -> Option<&str> {
        self.handed_back.as_deref()
    }

    pub fn is_awaiting(&self) -> bool {
        self.awaited.is_some()
    }

    /// A send that must not be watched (it isn't the user's words: nothing
    /// worth typing back if it is silent too).
    pub fn unwatch(&mut self, message_id: &str) {
        self.unwatched = Some(message_id.to_owned());
        if self
            .awaited
            .as_ref()
            .is_some_and(|a| a.message_id == message_id)
        {
            self.forget();
        }
    }

    /// Stop waiting on the current send.
    pub fn forget(&mut self) {
        self.awaited = None;
        self.settle_at = None;
    }

    /// The box changed: an edit retires the handed-back caption.
    pub fn draft_changed(&mut self, draft: &str) {
        if self.handed_back.as_deref().is_some_and(|h| h != draft) {
            self.handed_back = None;
        }
    }

    /// Follow the session. `draft` is what's in the box; `box_empty` also
    /// accounts for staged images.
    pub fn poll(
        &mut self,
        obs: &TurnObservation,
        draft: &str,
        box_empty: bool,
        now_ms: i64,
    ) -> TurnView {
        self.note_submission(obs);
        self.draft_changed(draft);
        let mut view = TurnView::default();
        if let Some(awaited) = self.awaited.as_ref() {
            if !run_settled(obs.live, awaited.baseline, obs.row_activity_ms) {
                // A run that came back to life is worth waiting out again.
                self.settle_at = None;
            } else {
                let due = *self
                    .settle_at
                    .get_or_insert(now_ms + RECOVERY_GRACE_MS as i64);
                if now_ms < due {
                    view.recheck_at_ms = Some(due);
                } else {
                    self.settle_at = None;
                    let produced = produced_output(&obs.snapshot, &awaited.message_id);
                    match settle_action(produced, obs.snapshot.streaming, box_empty) {
                        SettleAction::Wait => {}
                        SettleAction::Drop => self.awaited = None,
                        SettleAction::HandBack => {
                            let draft = awaited.draft.clone();
                            self.awaited = None;
                            self.handed_back = Some(draft.clone());
                            view.hand_back = Some(draft);
                        }
                    }
                }
            }
        }
        let offer_continue = !obs.live
            && obs.queue_empty
            && box_empty
            && draft.trim().is_empty()
            && view.hand_back.is_none()
            && interrupted(&obs.snapshot);
        if self.handed_back.is_some() {
            view.caption = Some(HANDED_BACK_CAPTION.to_owned());
        } else if offer_continue {
            view.caption = Some(STOPPED_CAPTION.to_owned());
            view.offer_continue = true;
        }
        view
    }

    /// Hold a new straight-to-transcript send's prompt until its turn shows
    /// something.
    fn note_submission(&mut self, obs: &TurnObservation) {
        let Some(submitted) = obs.submitted.as_ref() else {
            return;
        };
        if self.seen.as_deref() == Some(submitted.message_id.as_str()) {
            return;
        }
        self.seen = Some(submitted.message_id.clone());
        self.forget();
        self.handed_back = None;
        if self.unwatched.as_deref() == Some(submitted.message_id.as_str()) {
            return;
        }
        self.awaited = submitted
            .draft
            .as_ref()
            .filter(|d| !d.trim().is_empty())
            .map(|draft| Awaited {
                message_id: submitted.message_id.clone(),
                draft: draft.clone(),
                baseline: obs.row_activity_ms,
            });
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use zeron_doc::{MessagePart, MessageStatus, SessionMessageEntry};

    use super::*;

    fn text(id: &str, body: &str) -> MessagePart {
        MessagePart::Text {
            id: id.into(),
            text: body.into(),
        }
    }

    fn message(
        id: &str,
        role: MessageRole,
        status: Option<MessageStatus>,
        parts: Vec<MessagePart>,
    ) -> SessionMessageEntry {
        SessionMessageEntry {
            id: id.into(),
            role,
            parts,
            created_at: 1,
            device_id: "dev".into(),
            status,
            continuation_of: None,
            duration_ms: None,
        }
    }

    fn user(id: &str, body: &str) -> SessionMessageEntry {
        message(id, MessageRole::User, None, vec![text("t", body)])
    }

    fn assistant(id: &str, status: MessageStatus, parts: Vec<MessagePart>) -> SessionMessageEntry {
        message(id, MessageRole::Assistant, Some(status), parts)
    }

    fn snapshot(messages: Vec<SessionMessageEntry>) -> Arc<SessionSnapshot> {
        let entries: Vec<Arc<Entry>> = messages
            .into_iter()
            .enumerate()
            .map(|(i, m)| {
                Arc::new(Entry {
                    id: m.id.clone(),
                    rev: i as u64,
                    message: Arc::new(m),
                    echo: None,
                    append: None,
                })
            })
            .collect();
        let index: HashMap<String, usize> = entries
            .iter()
            .enumerate()
            .map(|(i, e)| (e.id.clone(), i))
            .collect();
        Arc::new(SessionSnapshot {
            transcript_len: entries.len(),
            streaming: entries.last().is_some_and(|e| e.is_streaming()),
            entries,
            index: Arc::new(index),
            ..Default::default()
        })
    }

    fn obs(
        messages: Vec<SessionMessageEntry>,
        live: bool,
        row: Option<i64>,
        submitted: Option<(&str, &str)>,
    ) -> TurnObservation {
        TurnObservation {
            snapshot: snapshot(messages),
            live,
            queue_empty: true,
            row_activity_ms: row,
            submitted: submitted.map(|(id, draft)| Submitted {
                message_id: id.into(),
                draft: Some(draft.into()),
            }),
        }
    }

    #[test]
    fn unknowns_wait_rather_than_hand_back() {
        assert_eq!(settle_action(None, false, true), SettleAction::Wait);
        assert_eq!(settle_action(Some(false), true, true), SettleAction::Wait);
    }

    #[test]
    fn silence_hands_back_only_into_an_empty_box() {
        assert_eq!(
            settle_action(Some(false), false, true),
            SettleAction::HandBack
        );
        assert_eq!(settle_action(Some(false), false, false), SettleAction::Drop);
        assert_eq!(settle_action(Some(true), false, true), SettleAction::Drop);
    }

    #[test]
    fn settled_needs_the_row_to_move_and_stop() {
        assert!(!run_settled(false, Some(100), Some(100)));
        assert!(!run_settled(false, None, None));
        assert!(!run_settled(true, Some(100), Some(400)));
        assert!(run_settled(false, Some(100), Some(400)));
        assert!(run_settled(false, None, Some(400)));
    }

    #[test]
    fn produced_output_reads_only_host_entries_after_the_prompt() {
        let snap = snapshot(vec![
            assistant("a0", MessageStatus::Complete, vec![text("t0", "earlier")]),
            user("u1", "hello"),
        ]);
        assert_eq!(produced_output(&snap, "u1"), Some(false));
        assert_eq!(produced_output(&snap, "u2"), None);
        let answered = snapshot(vec![
            user("u1", "hello"),
            assistant("a1", MessageStatus::Complete, vec![text("t", "Sure.")]),
        ]);
        assert_eq!(produced_output(&answered, "u1"), Some(true));
    }

    #[test]
    fn a_stopped_partial_answer_is_interrupted() {
        let stopped = snapshot(vec![
            user("u1", "hello"),
            assistant(
                "a1",
                MessageStatus::Aborted,
                vec![text("t", "I started by")],
            ),
        ]);
        assert!(interrupted(&stopped));
        let done = snapshot(vec![
            user("u1", "hello"),
            assistant("a1", MessageStatus::Complete, vec![text("t", "done")]),
        ]);
        assert!(!interrupted(&done));
        assert!(!interrupted(&snapshot(vec![])));
    }

    /// Send → host starts → turn ends silent: after the grace the prompt
    /// comes back, once, with its caption until the user edits it.
    #[test]
    fn a_silent_turn_hands_the_prompt_back_after_the_grace() {
        let mut r = TurnRecovery::new(&obs(vec![], false, Some(100), None));
        // Just sent: echo pending, row unchanged.
        let sent = obs(vec![], true, Some(100), Some(("u1", "fix the sidebar")));
        assert_eq!(r.poll(&sent, "", true, 1_000), TurnView::default());
        assert!(r.is_awaiting());
        // Host ran it and went idle without a word.
        let silent = obs(
            vec![user("u1", "fix the sidebar")],
            false,
            Some(400),
            Some(("u1", "fix the sidebar")),
        );
        let arming = r.poll(&silent, "", true, 2_000);
        assert_eq!(arming.recheck_at_ms, Some(2_000 + RECOVERY_GRACE_MS as i64));
        assert_eq!(arming.hand_back, None);
        let due = r.poll(&silent, "", true, 2_000 + RECOVERY_GRACE_MS as i64);
        assert_eq!(due.hand_back.as_deref(), Some("fix the sidebar"));
        assert_eq!(due.caption.as_deref(), Some(HANDED_BACK_CAPTION));
        assert!(!r.is_awaiting());

        let after = r.poll(&silent, "fix the sidebar", false, 9_000);
        assert_eq!(after.hand_back, None, "handed back once");
        assert_eq!(after.caption.as_deref(), Some(HANDED_BACK_CAPTION));
        let edited = r.poll(&silent, "fix it", false, 9_500);
        assert_eq!(edited.caption, None);
        assert_eq!(r.handed_back(), None);
    }

    #[test]
    fn an_answered_turn_lets_the_prompt_go() {
        let mut r = TurnRecovery::new(&obs(vec![], false, Some(100), None));
        r.poll(
            &obs(vec![], true, Some(100), Some(("u1", "go"))),
            "",
            true,
            0,
        );
        let answered = obs(
            vec![
                user("u1", "go"),
                assistant("a1", MessageStatus::Complete, vec![text("t", "Done.")]),
            ],
            false,
            Some(400),
            Some(("u1", "go")),
        );
        r.poll(&answered, "", true, 1_000);
        let view = r.poll(&answered, "", true, 1_000 + RECOVERY_GRACE_MS as i64);
        assert_eq!(view, TurnView::default());
        assert!(!r.is_awaiting());
    }

    /// Working → Idle → Working inside the grace: the verdict re-arms.
    #[test]
    fn a_run_that_comes_back_to_life_cancels_the_verdict() {
        let mut r = TurnRecovery::new(&obs(vec![], false, Some(100), None));
        r.poll(
            &obs(vec![], true, Some(100), Some(("u1", "go"))),
            "",
            true,
            0,
        );
        let idle = obs(vec![user("u1", "go")], false, Some(300), Some(("u1", "go")));
        r.poll(&idle, "", true, 1_000);
        let working = obs(vec![user("u1", "go")], true, Some(350), Some(("u1", "go")));
        assert_eq!(r.poll(&working, "", true, 2_000).recheck_at_ms, None);
        let idle_again = obs(vec![user("u1", "go")], false, Some(400), Some(("u1", "go")));
        let view = r.poll(&idle_again, "", true, 2_600);
        assert_eq!(view.recheck_at_ms, Some(2_600 + RECOVERY_GRACE_MS as i64));
        assert_eq!(view.hand_back, None);
    }

    #[test]
    fn a_typed_box_or_an_edit_keeps_the_new_words() {
        let mut r = TurnRecovery::new(&obs(vec![], false, Some(100), None));
        r.poll(
            &obs(vec![], true, Some(100), Some(("u1", "go"))),
            "",
            true,
            0,
        );
        let silent = obs(vec![user("u1", "go")], false, Some(400), Some(("u1", "go")));
        r.poll(&silent, "next idea", false, 1_000);
        let view = r.poll(&silent, "next idea", false, 9_000);
        assert_eq!(view.hand_back, None);
        assert!(!r.is_awaiting(), "their new prompt outranks the old one");
    }

    #[test]
    fn whatever_was_sent_before_the_screen_opened_is_not_watched() {
        let before = obs(
            vec![user("u0", "old")],
            false,
            Some(100),
            Some(("u0", "old")),
        );
        let mut r = TurnRecovery::new(&before);
        r.poll(&before, "", true, 0);
        assert!(!r.is_awaiting());
    }

    #[test]
    fn continue_is_offered_for_a_stopped_answer_and_is_not_watched() {
        let stopped = vec![
            user("u1", "hello"),
            assistant(
                "a1",
                MessageStatus::Aborted,
                vec![text("t", "I started by")],
            ),
        ];
        let mut r = TurnRecovery::new(&obs(
            stopped.clone(),
            false,
            Some(100),
            Some(("u1", "hello")),
        ));
        let view = r.poll(
            &obs(stopped.clone(), false, Some(100), Some(("u1", "hello"))),
            "",
            true,
            0,
        );
        assert!(view.offer_continue);
        assert_eq!(view.caption.as_deref(), Some(STOPPED_CAPTION));
        // Not with something typed or a queue.
        let o = obs(stopped.clone(), false, Some(100), Some(("u1", "hello")));
        assert!(!r.poll(&o, "wait", false, 0).offer_continue);
        let mut queued = o.clone();
        queued.queue_empty = false;
        assert!(!r.poll(&queued, "", true, 0).offer_continue);

        r.unwatch("c1");
        let resumed = obs(stopped, true, Some(100), Some(("c1", RESUME_PROMPT)));
        r.poll(&resumed, "", true, 0);
        assert!(!r.is_awaiting(), "Continue isn't handed back");
    }

    #[test]
    fn blank_and_image_sends_are_not_watched() {
        let mut r = TurnRecovery::new(&obs(vec![], false, Some(100), None));
        r.poll(
            &obs(vec![], true, Some(100), Some(("u1", "  \n"))),
            "",
            true,
            0,
        );
        assert!(!r.is_awaiting());
        let mut image = obs(vec![], true, Some(100), None);
        image.submitted = Some(Submitted {
            message_id: "u2".into(),
            draft: None,
        });
        r.poll(&image, "", true, 0);
        assert!(!r.is_awaiting());
    }

    #[test]
    fn the_draft_is_the_typed_text_without_the_attachment_trailer() {
        let snap = snapshot(vec![user("u1", "fix the header")]);
        assert_eq!(
            submitted_draft(&snap, "u1").as_deref(),
            Some("fix the header")
        );
        let with_image = snapshot(vec![user(
            "u2",
            "look\n\nAttached images (local files — open them to view):\n- /tmp/a.png",
        )]);
        assert_eq!(submitted_draft(&with_image, "u2"), None);
        assert_eq!(submitted_draft(&snap, "nope"), None);
    }
}

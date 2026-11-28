//! What a finished turn left behind, for the two recovery lines under the
//! transcript (ui/screens/chat/forge_turn_recovery.luau). The Forge patch
//! `turn-recovery`, ported from the GPUI app (crates/ui
//! `composer/turn_recovery.rs` at `bc422ebff`):
//!
//! - a prompt whose turn ended without showing anything goes back in the
//!   empty composer, with a line saying why it reappeared;
//! - a turn stopped part-way through an answer offers Continue, which sends
//!   [`RESUME_PROMPT`] on the same session.
//!
//! Both ask whether a turn put anything in front of the person, which is
//! `zeron_doc::turn_outcome`'s two rules, written again here over the
//! entries as the engine sends them: zgx links `zeron-proto` and not
//! `zeron-doc`, and the rules are a dozen lines.
//!
//! What scripts see, per window:
//!   `forge.turn`   the open chat's: { id, stopped?, silent? }, nil with no
//!                  chat open. `stopped`: the id of the reply a Stop cut
//!                  short, while no turn runs (Continue is offered on it).
//!                  `silent`: { message, text }, a prompt sent from this
//!                  window whose turn ended and, a grace later, had shown
//!                  nothing: its words, to go back in the composer if it's
//!                  empty. Said until the script takes it.
//! Calls:
//!   forge.turn.taken({ id, message })   the script took `silent` (put it
//!                  back, or let it go for what's typed there now).
//!
//! A prompt is watched from `chat.send` when it goes straight to the
//! transcript: never one queued behind a running turn, and not Continue's
//! own. A queued message sent now (`queue_now`) stops the turn a watched
//! prompt opened, so the watch ends there: that prompt was interrupted, it
//! didn't fail. A message Stop cancelled before it ran (`not_sent`, the
//! `cancelled-send-marker` patch) says so in the transcript and is sent
//! again from there: it's never handed back, and it doesn't hide the stopped
//! reply over it from Continue.
//!
//! A settled entry keeps no JSON (`Entry`). The rules read the transcript's
//! end, which does: a watched prompt was just sent, and the stopped reply is
//! the newest. An entry after a watched prompt that has settled since is one
//! of more than `WHOLE_TAIL` the turn wrote, so it counts as shown.

use std::{
    cell::RefCell,
    rc::{Rc, Weak},
    time::Duration,
};

use serde_json::Value as Json;
use zgx_script::{ScriptHost, Shared, Value};

use super::{CHATS, Open, View, text};
use crate::engine;

/// What Continue sends. A stopped turn is over (there is no unpause), so
/// continuing is a fresh turn on the same session, which reads this with its
/// half-written answer still in context. The script sends it
/// (ui/screens/chat/forge_turn_rules.luau has the same words).
pub(super) const RESUME_PROMPT: &str = "Continue where you left off.";

/// How long a settled run gets to show the turn the session says it
/// finished (`zeron_doc::turn_outcome::RECOVERY_GRACE_MS`). The transcript
/// and the session list come by different watches, so idle can land ahead
/// of the last entry: calling a turn silent the instant the status flips
/// would type the prompt back over an answer that was one frame away.
const GRACE: Duration = Duration::from_millis(1_500);

/// An entry of the transcript, in its place: its id, and what the engine
/// sent of it if it hasn't settled.
#[derive(Clone, Copy)]
struct Seen<'a> {
    id: &'a str,
    json: Option<&'a Json>,
}

fn seen(open: &Open) -> Vec<Seen<'_>> {
    open.entries.iter().map(|entry| Seen { id: &entry.id, json: entry.json.as_ref() }).collect()
}

/// The transcript's end, as far back as [`interrupted_tail`] reads: looked
/// at as each frame lands, however long the chat.
fn tail(open: &Open) -> Vec<Seen<'_>> {
    let mut end = Vec::new();
    for entry in open.entries.iter().rev() {
        let entry = Seen { id: &entry.id, json: entry.json.as_ref() };
        end.push(entry);
        if !entry.json.is_some_and(not_sent) {
            break;
        }
    }
    end.reverse();
    end
}

/// Parts that show as something to read (`turn_outcome::is_output`). An
/// error is a report that the turn failed, not an answer to the prompt: a
/// turn that only failed has said nothing of what was asked.
fn is_output(part: &Json) -> bool {
    match part["kind"].as_str() {
        Some("text" | "reasoning") => part["text"].as_str().is_some_and(|text| !text.trim().is_empty()),
        Some("tool" | "input" | "image" | "visual") => true,
        // (An error, a fork, a switch.)
        _ => false,
    }
}

fn has_output(entry: &Json) -> bool {
    entry["parts"].as_array().is_some_and(|parts| parts.iter().any(is_output))
}

/// A message Stop cancelled before it ran: the engine writes its user entry
/// aborted (crates/engine `cancel_held_sends`).
fn not_sent(entry: &Json) -> bool {
    entry["role"].as_str() == Some("user") && entry["status"].as_str() == Some("aborted")
}

/// Did the turn `message` opened show anything (`turn_outcome::
/// produced_output`)? `None`: not knowable yet. The host writes the user
/// entry as it dispatches, so an id missing from the transcript means the
/// frame carrying that turn hasn't landed, not that the turn was silent.
fn produced_output(entries: &[Seen], message: &str) -> Option<bool> {
    let anchor = entries.iter().rposition(|entry| entry.id == message)?;
    // (Cancelled before it ran: the transcript says so, with its own way
    // to send it again. Nothing to hand back.)
    if entries[anchor].json.is_some_and(not_sent) {
        return Some(true);
    }
    Some(entries[anchor + 1..].iter().any(|entry| match entry.json {
        Some(json) => json["role"].as_str() != Some("user") && has_output(json),
        None => true,
    }))
}

/// The stopped reply at the transcript's end, when there is one to continue
/// (`turn_outcome::interrupted_tail`). An interrupt stamps the reply being
/// written aborted and writes no reply after it, so the end is the record of
/// the stop. A turn stopped before it said anything leaves nothing to
/// continue: that prompt comes back to the composer instead.
///
/// Unlike the shared rule, the messages the same Stop cancelled (written
/// after the reply, `not_sent`) are stepped over: they never ran.
fn interrupted_tail<'a>(entries: &[Seen<'a>]) -> Option<&'a str> {
    let last = entries.iter().rev().find(|entry| !entry.json.is_some_and(not_sent))?;
    let json = last.json?;
    (json["role"].as_str() == Some("assistant") && json["status"].as_str() == Some("aborted") && has_output(json)).then_some(last.id)
}

/// What to do with a watched prompt once its run looks finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Settle {
    /// Too early to tell: keep the prompt and look again as more comes.
    Wait,
    /// The turn answered: let the prompt go.
    Drop,
    /// The turn said nothing: the prompt goes back, if the composer is
    /// empty (the script's to say: what's typed there now outranks it).
    HandBack,
}

/// Unknowns wait rather than hand back: typing over an answer that lands a
/// moment later is the one outcome worse than doing nothing.
fn settle_action(produced: Option<bool>, streaming: bool) -> Settle {
    match produced {
        None => Settle::Wait,
        _ if streaming => Settle::Wait,
        Some(true) => Settle::Drop,
        Some(false) => Settle::HandBack,
    }
}

/// The run behind a watched prompt has ended: the session's row moved since
/// the send (`baseline`, its `updatedAt` then) and isn't live now. A send
/// shown here before the host has it never touches the row, so the gap
/// between "sent" and "the host started working" can't read as settled.
fn run_settled(live: bool, baseline: Option<&Json>, now: Option<&Json>) -> bool {
    !live && now.is_some() && now != baseline
}

/// A sent prompt still owed a reply.
struct Awaited {
    /// The chat the send went to.
    chat: String,
    /// The user entry this turn answers (the page's id for it).
    message: String,
    /// What was sent: that is what goes back in the composer.
    draft: String,
    /// The session's `updatedAt` when the prompt was sent.
    baseline: Option<Json>,
    /// The grace is running (`Shown::epoch` says which).
    settling: bool,
}

/// A prompt whose turn showed nothing, until the script takes it.
struct Silent {
    chat: String,
    message: String,
    draft: String,
}

/// A window's `forge.turn`, and the view whose chat it shows.
struct Shown {
    view: Weak<View>,
    turn: Shared,
    awaited: Option<Awaited>,
    silent: Option<Silent>,
    /// Moves whenever a grace under way no longer counts.
    epoch: u64,
    /// What `turn` says now (set again only when it changes).
    said: String,
}

thread_local! {
    static SHOWN: RefCell<Vec<Shown>> = RefCell::default();
}

/// `forge.turn` for the window whose open chat is `view`'s.
pub(super) fn install(host: &ScriptHost, view: &Rc<View>) {
    show(view, host.shared("forge.turn", Value::Nil));
    let v = view.clone();
    host.action("forge.turn.taken", move |args| {
        let field = |key: &str| args.field(key).map(text).unwrap_or_default();
        taken(&v, &field("id"), &field("message"));
    });
}

/// `turn` follows `view`'s chat from now on.
fn show(view: &Rc<View>, turn: Shared) {
    SHOWN.with_borrow_mut(|shown| {
        shown.retain(|s| s.view.strong_count() > 0);
        shown.push(Shown { view: Rc::downgrade(view), turn, awaited: None, silent: None, epoch: 0, said: String::new() });
    });
}

fn of<'a>(shown: &'a mut [Shown], view: &View) -> Option<&'a mut Shown> {
    shown.iter_mut().find(|s| std::ptr::eq(s.view.as_ptr(), view))
}

fn updated_at(chat: &str) -> Option<Json> {
    CHATS.with(|chats| chats.sessions.borrow().get(chat).map(|session| session["updatedAt"].clone())).filter(|at| !at.is_null())
}

/// `chat.send`'s request, about to be sent from `view`: its turn is watched
/// if it goes straight to the transcript (the old app's `watch_turn`). One
/// queued behind a running turn changes nothing.
pub(super) fn sent(view: &View, req: &Value) {
    let field = |key: &str| req.field(key).map(text).filter(|value| !value.is_empty());
    let Some(chat) = field("session") else { return };
    let fresh = req.field("fresh").is_some_and(Value::truthy);
    if !fresh && CHATS.with(|chats| chats.running(&chat)) {
        return;
    }
    let draft = field("text").unwrap_or_default();
    // (Continue's isn't the person's words: nothing worth typing back if
    // that turn is silent too. Nor is there a prompt to find without the
    // page's id for it.)
    let watched = !draft.trim().is_empty() && draft != RESUME_PROMPT;
    let awaited = field("message_id").filter(|_| watched).map(|message| Awaited { baseline: updated_at(&chat), chat, message, draft, settling: false });
    let known = SHOWN.with_borrow_mut(|shown| {
        let Some(s) = of(shown, view) else { return false };
        s.epoch += 1;
        s.silent = None;
        s.awaited = awaited;
        true
    });
    if known {
        publish(view);
    }
}

/// A queued message of `chat`'s was sent now, stopping the turn that ran
/// (`queue_now`): a prompt watched there was interrupted, not swallowed.
pub(super) fn interrupted(chat: &str) {
    SHOWN.with_borrow_mut(|shown| {
        for s in shown.iter_mut().filter(|s| s.awaited.as_ref().is_some_and(|awaited| awaited.chat == chat)) {
            s.awaited = None;
            s.epoch += 1;
        }
    });
}

/// The script took what `forge.turn` said was silent.
fn taken(view: &View, chat: &str, message: &str) {
    SHOWN.with_borrow_mut(|shown| {
        if let Some(s) = of(shown, view)
            && s.silent.as_ref().is_some_and(|silent| silent.chat == chat && silent.message == message)
        {
            s.silent = None;
        }
    });
    publish(view);
}

/// `view` moved to another chat (or none): what was watched or handed over
/// in the chat it left is let go.
pub(super) fn opened(view: &View) {
    let open = view.open_id();
    SHOWN.with_borrow_mut(|shown| {
        let Some(s) = of(shown, view) else { return };
        if s.awaited.as_ref().is_some_and(|awaited| Some(&awaited.chat) != open.as_ref()) {
            s.awaited = None;
            s.epoch += 1;
        }
        if s.silent.as_ref().is_some_and(|silent| Some(&silent.chat) != open.as_ref()) {
            s.silent = None;
        }
    });
    publish(view);
}

/// A frame applied to `view`'s chat.
pub(super) fn heard(view: &View) {
    follow(view);
    publish(view);
}

/// The sessions' list moved (a turn starting or ending).
pub(super) fn sessions_moved() {
    let views: Vec<Rc<View>> = SHOWN.with_borrow(|shown| shown.iter().filter_map(|s| s.view.upgrade()).collect());
    for view in views {
        follow(&view);
        publish(&view);
    }
}

/// Follows the watched prompt's run to its end, wherever word of it comes
/// from: settled, it gets its grace, then is judged (`settle`).
fn follow(view: &View) {
    let open = view.open_id();
    let grace = SHOWN.with_borrow_mut(|shown| {
        let s = of(shown, view)?;
        let awaited = s.awaited.as_mut()?;
        if open.as_deref() != Some(awaited.chat.as_str()) {
            s.awaited = None;
            s.epoch += 1;
            return None;
        }
        let sending = view.pending.borrow().get(&awaited.chat).is_some_and(|prompts| prompts.iter().any(|p| p.id == awaited.message && p.waiting == "sending"));
        let live = sending || CHATS.with(|chats| chats.running(&awaited.chat));
        if !run_settled(live, awaited.baseline.as_ref(), updated_at(&awaited.chat).as_ref()) {
            // A run that came back to life is worth waiting out again.
            if awaited.settling {
                awaited.settling = false;
                s.epoch += 1;
            }
            return None;
        }
        if awaited.settling {
            return None;
        }
        awaited.settling = true;
        s.epoch += 1;
        Some((s.view.clone(), s.epoch))
    });
    if let Some((view, epoch)) = grace {
        engine::get().spawn(async move {
            zgx::timer::sleep(GRACE).await;
            if let Some(view) = view.upgrade() {
                settle(&view, Some(epoch));
            }
        });
    }
}

/// The grace is over (`epoch`: the one that was running, if it still
/// counts): the watched prompt's turn is judged by what the transcript
/// holds now.
fn settle(view: &View, epoch: Option<u64>) {
    let watched = SHOWN.with_borrow(|shown| {
        let s = shown.iter().find(|s| std::ptr::eq(s.view.as_ptr(), view))?;
        if epoch.is_some_and(|epoch| epoch != s.epoch) {
            return None;
        }
        s.awaited.as_ref().map(|awaited| (awaited.chat.clone(), awaited.message.clone()))
    });
    let Some((chat, message)) = watched else { return };
    let action = match view.open.borrow().as_ref().filter(|open| open.id == chat) {
        Some(open) => {
            let entries = seen(open);
            let streaming = entries.iter().any(|entry| entry.json.is_some_and(|json| json["status"].as_str() == Some("streaming")));
            settle_action(produced_output(&entries, &message), streaming)
        }
        None => Settle::Drop,
    };
    SHOWN.with_borrow_mut(|shown| {
        let Some(s) = of(shown, view) else { return };
        let Some(awaited) = s.awaited.as_mut().filter(|awaited| awaited.message == message) else { return };
        awaited.settling = false;
        match action {
            Settle::Wait => {}
            Settle::Drop => s.awaited = None,
            Settle::HandBack => {
                if let Some(awaited) = s.awaited.take() {
                    s.silent = Some(Silent { chat: awaited.chat, message: awaited.message, draft: awaited.draft });
                }
            }
        }
    });
    publish(view);
}

/// `forge.turn` for `view`, if a window shows its chat's.
fn publish(view: &View) {
    let value = match view.open.borrow().as_ref() {
        None => Value::Nil,
        Some(open) => {
            let mut fields = vec![("id", Value::from(open.id.as_str()))];
            let stopped = interrupted_tail(&tail(open)).filter(|_| !CHATS.with(|chats| chats.running(&open.id)));
            fields.extend(stopped.map(|id| ("stopped", Value::from(id))));
            let silent = SHOWN.with_borrow(|shown| {
                let s = shown.iter().find(|s| std::ptr::eq(s.view.as_ptr(), view))?;
                let silent = s.silent.as_ref().filter(|silent| silent.chat == open.id)?;
                Some(Value::record([("message", Value::from(silent.message.as_str())), ("text", Value::from(silent.draft.as_str()))]))
            });
            fields.extend(silent.map(|silent| ("silent", silent)));
            Value::record(fields)
        }
    };
    let said = value.to_json();
    let turn = SHOWN.with_borrow_mut(|shown| {
        let s = of(shown, view)?;
        if s.said == said {
            return None;
        }
        s.said = said;
        Some(s.turn.clone())
    });
    // (Set with nothing of this module's held: what follows it may ask more.)
    if let Some(turn) = turn {
        turn.set(value);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use serde_json::json;
    use zgx_script::testing::TestApp;

    use super::super::{draft_value, now_seconds};
    use super::*;

    fn text_part(id: &str, body: &str) -> Json {
        json!({ "id": id, "kind": "text", "text": body })
    }

    fn reasoning(id: &str, body: &str) -> Json {
        json!({ "id": id, "kind": "reasoning", "text": body })
    }

    fn error(id: &str) -> Json {
        json!({ "id": id, "kind": "error", "message": "spawn failed" })
    }

    fn tool(id: &str) -> Json {
        json!({ "id": id, "kind": "tool", "call": { "kind": "readFile", "path": "src/lib.rs" }, "isError": false, "resolved": true })
    }

    fn user(id: &str, body: &str) -> Json {
        json!({ "id": id, "role": "user", "parts": [text_part("t", body)], "createdAt": 1_762_000_000_000_i64 })
    }

    fn cancelled(id: &str, body: &str) -> Json {
        let mut entry = user(id, body);
        entry["status"] = json!("aborted");
        entry
    }

    fn assistant(id: &str, status: &str, parts: Vec<Json>) -> Json {
        json!({ "id": id, "role": "assistant", "status": status, "parts": parts, "createdAt": 1_762_000_000_000_i64 })
    }

    fn whole(entries: &[Json]) -> Vec<Seen<'_>> {
        entries.iter().map(|entry| Seen { id: entry["id"].as_str().unwrap(), json: Some(entry) }).collect()
    }

    fn produced(entries: &[Json], message: &str) -> Option<bool> {
        produced_output(&whole(entries), message)
    }

    fn stopped_tail(entries: &[Json]) -> Option<&str> {
        interrupted_tail(&whole(entries))
    }

    // -- crates/doc/src/turn_outcome.rs's tests ---------------------------------

    #[test]
    fn missing_anchor_is_unknown_rather_than_silent() {
        // Dispatch writes the user entry as it starts the run, so an id that
        // isn't here yet means the frame is still in flight.
        assert_eq!(produced(&[user("u1", "hello")], "u2"), None);
    }

    #[test]
    fn nothing_after_the_prompt_is_silence() {
        assert_eq!(produced(&[user("u1", "hello")], "u1"), Some(false));
    }

    #[test]
    fn an_error_only_turn_counts_as_silence() {
        // The chip reports that the run failed; it says nothing about the
        // prompt, so the prompt is still worth handing back.
        let entries = [user("u1", "hello"), assistant("a1", "complete", vec![error("e")])];
        assert_eq!(produced(&entries, "u1"), Some(false));
    }

    #[test]
    fn whitespace_text_counts_as_silence() {
        let entries = [user("u1", "hello"), assistant("a1", "complete", vec![text_part("t", "  \n ")])];
        assert_eq!(produced(&entries, "u1"), Some(false));
    }

    #[test]
    fn assistant_text_is_output() {
        let entries = [user("u1", "hello"), assistant("a1", "complete", vec![text_part("t", "Sure, here goes.")])];
        assert_eq!(produced(&entries, "u1"), Some(true));
    }

    #[test]
    fn work_without_words_is_still_output() {
        let shown = [
            tool("t"),
            reasoning("k", "Looking at the sidebar"),
            json!({ "id": "i", "kind": "input", "requestId": "r", "questions": [] }),
            json!({ "id": "p", "kind": "image", "path": "/tmp/shot.png" }),
            json!({ "id": "v", "kind": "visual", "html": "<p>x</p>" }),
        ];
        for part in shown {
            let entries = [user("u1", "hello"), assistant("a1", "complete", vec![part.clone()])];
            assert_eq!(produced(&entries, "u1"), Some(true), "{part} is on screen");
        }
        // A fork's or a switch's seam is the chat's, not the turn's answer.
        for kind in ["fork", "switch"] {
            let entries = [user("u1", "hello"), assistant("a1", "complete", vec![json!({ "id": "s", "kind": kind })])];
            assert_eq!(produced(&entries, "u1"), Some(false), "{kind}");
        }
    }

    #[test]
    fn empty_reasoning_is_not_output() {
        let entries = [user("u1", "hello"), assistant("a1", "complete", vec![reasoning("k", "")])];
        assert_eq!(produced(&entries, "u1"), Some(false));
    }

    #[test]
    fn only_turns_after_the_prompt_count() {
        let entries = [assistant("a0", "complete", vec![text_part("t0", "earlier answer")]), user("u1", "hello")];
        assert_eq!(produced(&entries, "u1"), Some(false));
    }

    #[test]
    fn a_later_prompt_is_measured_from_its_own_entry() {
        let entries = [
            user("u1", "hello"),
            assistant("a1", "complete", vec![text_part("t1", "first half")]),
            user("u2", "actually, do it this way"),
            assistant("a2", "complete", vec![text_part("t2", "second half")]),
        ];
        assert_eq!(produced(&entries, "u2"), Some(true));
    }

    #[test]
    fn stopped_answer_offers_a_resume() {
        let entries = [user("u1", "hello"), assistant("a1", "aborted", vec![text_part("t", "I started by")])];
        assert_eq!(stopped_tail(&entries), Some("a1"));
    }

    #[test]
    fn stop_before_any_output_has_nothing_to_continue() {
        // The prompt comes back instead: there is no partial answer to keep.
        let entries = [user("u1", "hello"), assistant("a1", "aborted", vec![error("e")])];
        assert_eq!(stopped_tail(&entries), None);
        assert_eq!(produced(&entries, "u1"), Some(false));
    }

    #[test]
    fn completed_turn_is_not_resumable() {
        let entries = [user("u1", "hello"), assistant("a1", "complete", vec![text_part("t", "all done")])];
        assert_eq!(stopped_tail(&entries), None);
    }

    #[test]
    fn streaming_turn_is_not_resumable() {
        let entries = [user("u1", "hello"), assistant("a1", "streaming", vec![text_part("t", "working on it")])];
        assert_eq!(stopped_tail(&entries), None);
    }

    #[test]
    fn an_aborted_turn_stops_being_the_tail_once_something_follows_it() {
        let entries = [
            user("u1", "hello"),
            assistant("a1", "aborted", vec![text_part("t", "I started by")]),
            user("u2", "never mind, try this"),
        ];
        assert_eq!(stopped_tail(&entries), None);
    }

    #[test]
    fn empty_transcript_offers_nothing() {
        assert_eq!(stopped_tail(&[]), None);
    }

    // -- where zgx's rules part from the shared ones ----------------------------

    /// Stop writes the messages it cancelled after the reply it cut short.
    /// They never ran, so the stopped reply over them is still the one to
    /// continue; and one of them is never a prompt whose turn was silent.
    #[test]
    fn messages_the_stop_cancelled_are_stepped_over() {
        let entries = [
            user("u1", "hello"),
            assistant("a1", "aborted", vec![text_part("t", "I started by")]),
            cancelled("q1", "and the sidebar"),
            cancelled("q2", "and the footer"),
        ];
        assert_eq!(stopped_tail(&entries), Some("a1"));
        assert_eq!(produced(&entries, "q1"), Some(true), "nothing to hand back: the transcript says it wasn't sent");
        // A message that ran after the stop ends it, as ever.
        let mut later = entries.to_vec();
        later.push(user("u2", "never mind"));
        assert_eq!(stopped_tail(&later), None);
        // Only cancelled messages, no reply over them: nothing to continue.
        assert_eq!(stopped_tail(&[user("u1", "hello"), cancelled("q1", "and the sidebar")]), None);
    }

    /// A settled entry keeps no JSON. One after a watched prompt is one of
    /// more than `WHOLE_TAIL` its turn wrote: it showed something. A stopped
    /// reply is read only at the transcript's end, which is never settled.
    #[test]
    fn a_settled_entry_after_the_prompt_counts_as_shown() {
        let prompt = user("u1", "hello");
        let entries = [Seen { id: "u1", json: Some(&prompt) }, Seen { id: "a1", json: None }];
        assert_eq!(produced_output(&entries, "u1"), Some(true));
        assert_eq!(interrupted_tail(&entries), None);
        // The prompt itself settled, with nothing after it.
        assert_eq!(produced_output(&[Seen { id: "u1", json: None }], "u1"), Some(false));
    }

    // -- crates/ui/src/composer/turn_recovery.rs's tests ------------------------

    #[test]
    fn unknowns_wait_rather_than_hand_back() {
        assert_eq!(settle_action(None, false), Settle::Wait);
        assert_eq!(settle_action(Some(false), true), Settle::Wait);
    }

    /// (Only into an empty composer: the script's half, ui/tests/
    /// forge_turn_recovery.test.luau.)
    #[test]
    fn silence_hands_back() {
        assert_eq!(settle_action(Some(false), false), Settle::HandBack);
        assert_eq!(settle_action(Some(true), false), Settle::Drop);
    }

    #[test]
    fn settled_needs_the_row_to_move_and_stop() {
        let (before, after) = (json!(1_762_000_000_000_i64), json!(1_762_000_003_000_i64));
        // Sent, host not started yet: the row still shows the last turn.
        assert!(!run_settled(false, Some(&before), Some(&before)));
        // New chat, no row yet.
        assert!(!run_settled(false, None, None));
        assert!(!run_settled(true, Some(&before), Some(&after)));
        assert!(run_settled(false, Some(&before), Some(&after)));
        assert!(run_settled(false, None, Some(&after)));
    }

    // -- the host: sends and frames in, `forge.turn` out ------------------------

    fn window(chat: &str) -> (TestApp, Rc<View>, Shared) {
        let app = TestApp::new(|runtime| ScriptHost::inline(runtime, "app", "return ui.text { \"x\" }"));
        let view = Rc::new(View {
            session: app.host.shared("t.session", Value::Nil),
            messages: app.host.shared("t.messages", Value::List(Rc::from([]))),
            subagents: app.host.shared("t.subagents", Value::List(Rc::from([]))),
            draft: app.host.shared("t.draft", draft_value("", "")),
            rpc: RefCell::default(),
            open: RefCell::new(Some(Open { id: chat.into(), ..Open::default() })),
            pending: RefCell::default(),
            generation: Cell::new(0),
            snapshot: Cell::new(false),
        });
        CHATS.with(|chats| chats.made(chat, json!({ "id": chat, "config": { "harness": "codex" } })));
        let turn = app.host.shared("forge.turn", Value::Nil);
        show(&view, turn.clone());
        (app, view, turn)
    }

    fn said(turn: &Shared) -> Json {
        turn.with_untracked(|value| serde_json::from_str(&value.to_json()).unwrap())
    }

    /// The chat's session row: `status`, last moved `ago` seconds back.
    fn session(chat: &str, status: &str, ago: i64) {
        let at = (now_seconds() - ago) * 1000;
        CHATS.with(|chats| {
            chats.sessions.borrow_mut().insert(chat.into(), json!({ "chatId": chat, "status": status, "startedAt": at, "updatedAt": at }));
        });
        sessions_moved();
    }

    fn request(chat: &str, message: &str, words: &str) -> Value {
        Value::record([("session", Value::from(chat)), ("text", Value::from(words)), ("message_id", Value::from(message))])
    }

    fn watching(view: &View) -> Option<(String, bool)> {
        SHOWN.with_borrow(|shown| {
            let s = shown.iter().find(|s| std::ptr::eq(s.view.as_ptr(), view))?;
            s.awaited.as_ref().map(|awaited| (awaited.message.clone(), awaited.settling))
        })
    }

    /// Send, working, idle with nothing after the prompt: once the grace is
    /// over the prompt is `silent`, for the script to put back; taken, it's
    /// said no more.
    #[test]
    fn a_silent_turn_hands_the_prompt_back() {
        let (_app, view, turn) = window("c");
        session("c", "idle", 10);
        sent(&view, &request("c", "u1", "fix the sidebar"));
        assert_eq!(watching(&view), Some(("u1".into(), false)));
        // Sent, the host not started yet: the row still shows the last turn.
        view.heard_frame(json!({ "reset": [user("u1", "fix the sidebar")], "count": 1 }));
        assert_eq!(watching(&view), Some(("u1".into(), false)), "not settled: the row hasn't moved");
        session("c", "working", 0);
        assert_eq!(watching(&view), Some(("u1".into(), false)), "live runs are waited out");
        session("c", "idle", -1);
        assert_eq!(watching(&view), Some(("u1".into(), true)), "settled: its grace runs");
        assert_eq!(said(&turn), json!({ "id": "c" }), "nothing said before the grace is over");
        settle(&view, None);
        assert_eq!(watching(&view), None);
        assert_eq!(said(&turn), json!({ "id": "c", "silent": { "message": "u1", "text": "fix the sidebar" } }));
        // Said until taken, whatever else lands.
        view.heard_frame(json!({ "upsert": [{ "after": "u1", "entry": assistant("a1", "complete", vec![error("e")]) }], "count": 2 }));
        assert_eq!(said(&turn)["silent"]["message"], "u1");
        taken(&view, "c", "other");
        assert_eq!(said(&turn)["silent"]["message"], "u1", "another message's answer takes nothing");
        taken(&view, "c", "u1");
        assert_eq!(said(&turn), json!({ "id": "c" }));
    }

    #[test]
    fn an_answered_turn_keeps_the_box_empty() {
        let (_app, view, turn) = window("c");
        sent(&view, &request("c", "u1", "fix the sidebar"));
        view.heard_frame(json!({ "reset": [user("u1", "fix the sidebar"), assistant("a1", "complete", vec![text_part("t", "Done.")])], "count": 2 }));
        session("c", "idle", 0);
        assert_eq!(watching(&view), Some(("u1".into(), true)));
        settle(&view, None);
        assert_eq!(watching(&view), None);
        assert_eq!(said(&turn), json!({ "id": "c" }));
    }

    /// The session can say idle ahead of the transcript's last frame: a
    /// prompt not there yet, or a reply still being written, is looked at
    /// again as more comes, never called silent.
    #[test]
    fn a_turn_still_landing_is_waited_for() {
        let (_app, view, turn) = window("c");
        sent(&view, &request("c", "u1", "fix the sidebar"));
        session("c", "idle", 0);
        assert_eq!(watching(&view), Some(("u1".into(), true)));
        settle(&view, None);
        assert_eq!(watching(&view), Some(("u1".into(), false)), "its frame hasn't landed: kept");
        // The frame lands, the reply in it still streaming: another grace, and kept again.
        view.heard_frame(json!({ "reset": [user("u1", "fix the sidebar"), assistant("a1", "streaming", vec![])], "count": 2 }));
        assert_eq!(watching(&view), Some(("u1".into(), true)));
        settle(&view, None);
        assert_eq!(watching(&view), Some(("u1".into(), false)));
        // A run that came back to life cancels the grace it was given.
        view.heard_frame(json!({ "parts": [{ "entry": "a1", "at": 0, "part": text_part("t", "On it."), "len": 1 }], "count": 2 }));
        assert_eq!(watching(&view), Some(("u1".into(), true)));
        let stale = SHOWN.with_borrow(|shown| shown[shown.len() - 1].epoch);
        session("c", "working", 0);
        assert_eq!(watching(&view), Some(("u1".into(), false)));
        settle(&view, Some(stale));
        assert_eq!(watching(&view), Some(("u1".into(), false)), "the old grace counts for nothing");
        assert_eq!(said(&turn), json!({ "id": "c" }));
    }

    /// Only a prompt that goes straight to the transcript is watched: not one
    /// queued behind a running turn, not Continue's own, not a blank one.
    /// Moving to another chat lets a watched one go.
    #[test]
    fn only_a_direct_send_of_the_persons_words_is_watched() {
        let (_app, view, turn) = window("c");
        session("c", "working", 0);
        sent(&view, &request("c", "q1", "one more thing"));
        assert_eq!(watching(&view), None, "queued");
        session("c", "idle", 0);
        sent(&view, &request("c", "u1", RESUME_PROMPT));
        assert_eq!(watching(&view), None, "Continue's");
        sent(&view, &request("c", "u2", "  \n"));
        assert_eq!(watching(&view), None, "blank");
        sent(&view, &Value::record([("session", Value::from("c")), ("text", Value::from("no id"))]));
        assert_eq!(watching(&view), None, "no id to find it by");
        sent(&view, &request("c", "u3", "fix the sidebar"));
        assert_eq!(watching(&view), Some(("u3".into(), false)));
        *view.open.borrow_mut() = Some(Open { id: "d".into(), ..Open::default() });
        opened(&view);
        assert_eq!(watching(&view), None, "another chat shown");
        assert_eq!(said(&turn), json!({ "id": "d" }));
        *view.open.borrow_mut() = None;
        opened(&view);
        assert_eq!(said(&turn), Json::Null);
    }

    /// A queued message sent now stops the turn a watched prompt opened.
    /// That prompt was interrupted: it isn't handed back, however little its
    /// turn had shown.
    #[test]
    fn a_prompt_interrupted_by_a_queued_message_sent_now_is_not_handed_back() {
        let (_app, view, turn) = window("c");
        session("c", "idle", 10);
        sent(&view, &request("c", "u1", "fix the sidebar"));
        view.heard_frame(json!({ "reset": [user("u1", "fix the sidebar")], "count": 1 }));
        session("c", "working", 0);
        // "Send now (interrupt)" on a queued row, or an empty Enter.
        interrupted("c");
        assert_eq!(watching(&view), None);
        view.heard_frame(json!({ "upsert": [{ "after": "u1", "entry": user("q1", "do this instead") }], "count": 2 }));
        session("c", "idle", -1);
        settle(&view, None);
        assert_eq!(said(&turn), json!({ "id": "c" }), "nothing handed back");
        // Another chat's queue leaves this one's watch alone.
        sent(&view, &request("c", "u2", "and this"));
        interrupted("elsewhere");
        assert_eq!(watching(&view), Some(("u2".into(), false)));
    }

    /// A turn stopped part-way through an answer says so while no turn runs,
    /// the messages the Stop cancelled notwithstanding; a new prompt ends it.
    #[test]
    fn a_stopped_reply_is_said_until_something_follows_it() {
        let (_app, view, turn) = window("c");
        session("c", "working", 0);
        view.heard_frame(json!({ "reset": [user("u1", "hello"), assistant("a1", "streaming", vec![text_part("t", "I started by")])], "count": 2 }));
        assert_eq!(said(&turn), json!({ "id": "c" }));
        // Stop: the steered message cancelled, then the reply stamped.
        view.heard_frame(json!({ "upsert": [{ "after": "a1", "entry": cancelled("q1", "and the sidebar") }], "count": 3 }));
        view.heard_frame(json!({ "upsert": [{ "after": "u1", "entry": assistant("a1", "aborted", vec![text_part("t", "I started by")]) }], "count": 3 }));
        assert_eq!(said(&turn), json!({ "id": "c" }), "not while the session still says it runs");
        session("c", "idle", -1);
        assert_eq!(said(&turn), json!({ "id": "c", "stopped": "a1" }));
        // Continue (or anything sent): a turn runs, then its prompt follows the reply.
        session("c", "working", -2);
        assert_eq!(said(&turn), json!({ "id": "c" }));
        view.heard_frame(json!({ "upsert": [{ "after": "q1", "entry": user("u2", RESUME_PROMPT) }], "count": 4 }));
        session("c", "idle", -3);
        assert_eq!(said(&turn), json!({ "id": "c" }));
    }

    /// The script sends Continue's prompt, and the host knows it by its
    /// words: the two say the same.
    #[test]
    fn the_scripts_resume_prompt_is_the_hosts() {
        let rules = include_str!("../../ui/screens/chat/forge_turn_rules.luau");
        assert!(rules.contains(&format!("M.RESUME_PROMPT = \"{RESUME_PROMPT}\"")), "{RESUME_PROMPT}");
    }
}

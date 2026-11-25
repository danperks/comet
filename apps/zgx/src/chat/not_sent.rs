//! A message Stop cancelled before it ran. The Forge patch
//! `cancelled-send-marker`, ported from the GPUI app (crates/ui
//! `transcript.rs` `RowKind::User { not_sent }` and `TranscriptEvent::
//! Resend`, `composer.rs` `resend_text`, at `bc422ebff`).
//!
//! Stop cancels what was held for the turn it stops: a send that arrived
//! mid-turn, a queued message steered into it and not yet taken. The engine
//! takes each out of the queue and writes its user entry aborted
//! (crates/engine `cancel_held_sends`), so it's in the transcript, where
//! without a mark it would read as said and ignored.
//!
//! What scripts see, on such a message's row in `chat.messages`:
//!   `not_sent`   true. The transcript dims its words and says "Not sent:
//!                stopped before it ran" under them, with "Send again"
//!                (ui/ds/forge_not_sent.luau). It never waits on a reply.
//! And of `chat.retry({ id, message })`: for such a message, its words go
//! again as a new one, as if typed (queued if a turn runs). The cancelled
//! one stays where it is, marked.

use std::rc::Rc;

use serde_json::Value as Json;
use zgx_script::Value;

use super::{Outcome, View, new_id, text};

/// Whether `entry` is a message Stop cancelled before it ran.
pub(super) fn is(entry: &Json) -> bool {
    entry["role"].as_str() == Some("user") && entry["status"].as_str() == Some("aborted")
}

impl View {
    /// The words of the open chat's message `message`, if Stop cancelled it
    /// before it ran: its row's, which holds them however long ago its entry
    /// settled.
    pub(super) fn not_sent_words(&self, message: &str) -> Option<String> {
        let open = self.open.borrow();
        let row = open.as_ref()?.built.get(message)?.row.as_ref()?;
        row.field("not_sent").filter(|flag| flag.truthy())?;
        row.field("text").map(text).filter(|words| !words.trim().is_empty())
    }

    /// "Send again" on a message Stop cancelled: its words as a new message.
    /// What it carried isn't sent again, as in the GPUI app.
    pub(super) async fn send_again(self: &Rc<Self>, chat: &str, words: &str) -> Result<(), Outcome> {
        let request = Value::record([
            ("session", Value::from(chat)),
            ("text", Value::from(words)),
            ("message_id", Value::from(new_id().as_str())),
        ]);
        // (The person's words, sent again: watched as one typed is.)
        super::turn_recovery::sent(self, &request);
        self.send(request).await
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::{Cell, RefCell},
        future::Future,
        task::{Context, Poll, Waker},
    };

    use serde_json::json;
    use zgx_script::{ScriptHost, testing::TestApp};

    use super::super::{CHATS, Open, WHOLE_TAIL, draft_value, message, now_seconds};
    use super::*;

    fn words(text: &str) -> Json {
        json!({ "id": "p", "kind": "text", "text": text })
    }

    fn user(id: &str, text: &str) -> Json {
        json!({ "id": id, "role": "user", "parts": [words(text)], "createdAt": 1_762_000_000_000_i64 })
    }

    fn stopped(id: &str, text: &str) -> Json {
        let mut entry = user(id, text);
        entry["status"] = json!("aborted");
        entry
    }

    fn reply(id: &str, status: &str, text: &str) -> Json {
        json!({ "id": id, "role": "assistant", "status": status, "parts": [words(text)], "createdAt": 1_762_000_000_000_i64 })
    }

    fn window(chat: &str) -> (TestApp, Rc<View>) {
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
        (app, view)
    }

    fn rows(view: &View) -> Vec<Json> {
        view.messages.with_untracked(|value| serde_json::from_str(&value.to_json()).unwrap())
    }

    /// crates/ui/src/transcript.rs `a_stopped_user_message_is_marked_not_sent`:
    /// the same words, sent and cancelled, are told apart by the mark alone.
    #[test]
    fn a_stopped_user_message_is_marked_not_sent() {
        let flagged = |entry: &Json| message(entry, None).expect("a row").field("not_sent").is_some_and(|flag| flag.truthy());
        assert!(!flagged(&user("u1", "do the thing")), "one that ran");
        assert!(flagged(&stopped("u2", "do the thing")), "one Stop cancelled");
        let row = message(&stopped("u2", "do the thing"), None).unwrap();
        assert_eq!(row.field("text").map(text).as_deref(), Some("do the thing"), "its words stay");
        // Only a person's message: a reply cut short is the stopped turn itself.
        assert!(!is(&reply("a1", "aborted", "I started by")));
        assert!(!message(&reply("a1", "aborted", "I started by"), None).unwrap().field("not_sent").is_some_and(|flag| flag.truthy()));
    }

    /// The newest prompt says "Sending…" or works while its reply hasn't
    /// begun. A cancelled one at the transcript's end is owed no reply.
    #[test]
    fn a_message_not_sent_waits_on_nothing() {
        let (_app, view) = window("c");
        let now = now_seconds() * 1000;
        CHATS.with(|chats| {
            chats.made("c", json!({ "id": "c", "config": { "harness": "codex" } }));
            chats.sessions.borrow_mut().insert("c".into(), json!({ "chatId": "c", "status": "working", "startedAt": now, "updatedAt": now }));
        });
        let mut sent = user("u1", "hello");
        sent["createdAt"] = json!(now);
        view.heard_frame(json!({ "reset": [sent], "count": 1 }));
        assert!(rows(&view)[0]["waiting"].is_string(), "a prompt whose turn runs says so");
        let mut cancelled = stopped("u2", "and this");
        cancelled["createdAt"] = json!(now);
        view.heard_frame(json!({ "upsert": [
            { "after": "u1", "entry": reply("a1", "aborted", "I started by") },
            { "after": "a1", "entry": cancelled },
        ], "count": 3 }));
        let shown = rows(&view);
        assert_eq!(shown[2]["not_sent"], true);
        assert!(shown[2].get("waiting").is_none(), "{}", shown[2]);
        CHATS.with(|chats| chats.sessions.borrow_mut().remove("c"));
    }

    /// "Send again": the cancelled message's words go as a new message (no
    /// engine here, so the send stops at its first hand-off, the prompt
    /// showing as sending), and the cancelled one stays, marked. Only a
    /// message that was cancelled has it.
    #[test]
    fn send_again_sends_the_words_as_a_new_message() {
        let (_app, view) = window("again");
        CHATS.with(|chats| chats.made("again", json!({ "id": "again", "config": { "harness": "codex" } })));
        view.heard_frame(json!({ "reset": [
            user("u1", "hello"),
            reply("a1", "aborted", "I started by"),
            stopped("u2", "and then fix the sidebar"),
        ], "count": 3 }));
        assert_eq!(view.not_sent_words("u2").as_deref(), Some("and then fix the sidebar"));
        assert_eq!(view.not_sent_words("u1"), None, "one that ran");
        assert_eq!(view.not_sent_words("nope"), None);
        let retry = |message: &str| {
            let (view, message) = (view.clone(), message.to_owned());
            let mut retrying = Box::pin(async move {
                view.retry(Value::record([("id", Value::from("again")), ("message", Value::from(message.as_str()))])).await
            });
            retrying.as_mut().poll(&mut Context::from_waker(Waker::noop()))
        };
        assert_eq!(retry("u1"), Poll::Ready(Err("missing")), "nothing to send again");
        assert!(retry("u2").is_pending());
        let shown = rows(&view);
        assert_eq!(shown.len(), 4, "{shown:?}");
        assert_eq!(shown[2]["id"], "u2");
        assert_eq!(shown[2]["not_sent"], true, "the cancelled one stays, marked");
        assert_eq!(shown[3]["text"], "and then fix the sidebar");
        assert_eq!(shown[3]["waiting"], "sending");
        assert_ne!(shown[3]["id"], "u2", "a new message");
    }

    /// zgx drops a settled entry's JSON once its row is built, and folds the
    /// row. A cancelled message far back still says so, and sends again.
    #[test]
    fn a_settled_message_not_sent_still_sends_again() {
        let (_app, view) = window("old");
        let mut transcript = vec![user("u0", "hello"), reply("a0", "aborted", "I started by"), stopped("s0", "never ran")];
        for n in 1..=40 {
            transcript.push(user(&format!("u{n}"), "and this?"));
            transcript.push(reply(&format!("a{n}"), "complete", "Done."));
        }
        let count = transcript.len();
        view.heard_frame(json!({ "reset": transcript, "count": count }));
        // So long a chat is built a slice at a time (`build_in_steps`, on a
        // timer there is none of here): its settled rows folded on a worker.
        while view.step() {
            std::thread::yield_now();
        }
        if let Some(open) = view.open.borrow_mut().as_mut() {
            open.stepping = false;
            open.builds = false;
        }
        view.publish_messages();
        {
            let open = view.open.borrow();
            let open = open.as_ref().unwrap();
            assert!(open.entries.len() > WHOLE_TAIL && open.entries[2].json.is_none(), "its entry is settled: its JSON is gone");
            assert!(matches!(open.built["s0"].row, Some(Value::Folded(_))), "and its row folded");
        }
        assert_eq!(rows(&view)[2]["not_sent"], true, "opened, it says so");
        assert_eq!(view.not_sent_words("s0").as_deref(), Some("never ran"));
        assert_eq!(view.not_sent_words("u0"), None);
    }
}

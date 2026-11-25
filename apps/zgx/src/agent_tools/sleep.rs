//! `sleep`: an agent hands Zeron a wake-up time and ends its turn. Asleep it
//! is idle by every other measure (no run, nothing streaming), so without
//! this a wait of hours reads as a chat that stopped. (The GPUI app's
//! crates/ui/src/agent_sleep.rs; the engine's half is crates/engine/src/
//! sleep.rs and agent_rpc.rs.)
//!
//!   shared `fork.sleeps`     the chats asleep: { id (the chat), wake_at,
//!                  slept_at (epoch ms), reason, host ("" for this device's
//!                  engine) }
//!   action `fork.sleep.wake` ({ chat, host }) the wake brought forward
//!                  (`WakeNow`: the prompt it was promised, early; not a
//!                  cancel), asked of the engine that listed the sleep.
//!                  Errors: "offline", "signed_out", "failed"; refused
//!                  to a template in preview
//!
//! A sleep lives on its chat's host, so the list is each followed engine's
//! ([`super::follow`]) merged: a chat once, this device's listing first.
//!
//! The wake itself lands in the transcript as a user message: a page of
//! clock arithmetic written to the model. [`wake_chip`] reads it back
//! (`zeron_proto::sleep::wake_message`) for src/chat.rs to show as a chip
//! ("Woke after 2 hours") in place of words nobody typed.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use serde_json::Value as Json;
use zgx_script::{ScriptHost, Value};

use super::{Published, addressed, field, follow, list};
use crate::engine;

struct State {
    published: Published,
    /// What each followed engine lists (`None`: this device's).
    listed: RefCell<BTreeMap<Option<String>, Vec<Json>>>,
}

thread_local! {
    static STATE: Rc<State> = Rc::new(State {
        published: Published::new("fork.sleeps", list([])),
        listed: RefCell::default(),
    });
}

pub fn install(host: &ScriptHost) {
    let state = STATE.with(Rc::clone);
    if state.published.install(host) {
        let state = state.clone();
        follow::install("WatchSleeps", move |host, frame| state.listed(host, frame));
    }
    host.async_action("fork.sleep.wake", |args| {
        // (A wake starts a turn: not a template in preview's to ask.)
        let refused = crate::plugins::preview::refuse("fork.sleep.wake");
        let params = wake(&args);
        async move {
            refused?;
            // (Its answer is the timer it cancelled; the wake itself arrives
            // on the transcript, and the sleep leaving the list is what
            // takes its line down.)
            match engine::get().call("WakeNow", params.ok_or("failed")?).await {
                Ok(_) => Ok(Value::Nil),
                Err(error) => Err(engine::outcome(&error).to_string()),
            }
        }
    });
}

/// `WakeNow`'s params for the action's argument.
fn wake(args: &Value) -> Option<Json> {
    let mut params = serde_json::Map::new();
    params.insert("chatId".into(), field(args, "chat")?.into());
    Some(addressed(params, field(args, "host").as_deref()))
}

impl State {
    fn listed(&self, host: Option<&str>, frame: Option<Json>) {
        let key = host.map(str::to_owned);
        match frame.map(|mut frame| frame["sleeps"].take()) {
            Some(Json::Array(sleeps)) if !sleeps.is_empty() => {
                self.listed.borrow_mut().insert(key, sleeps);
            }
            _ => {
                self.listed.borrow_mut().remove(&key);
            }
        }
        self.published.set(merged(&self.listed.borrow()));
    }
}

/// Every engine's sleeps as one list, by chat. A chat listed twice shows
/// once, as this device's.
fn merged(listed: &BTreeMap<Option<String>, Vec<Json>>) -> Value {
    let mut seen = BTreeSet::new();
    let mut sleeps: Vec<(String, Value)> = Vec::new();
    // (`None` sorts first: this device's own listing wins.)
    for (host, list) in listed {
        for sleep in list {
            let chat = sleep["chatId"].as_str().unwrap_or("");
            if chat.is_empty() || !seen.insert(chat.to_owned()) {
                continue;
            }
            let ms = |key: &str| Value::Num(sleep[key].as_f64().unwrap_or(0.));
            sleeps.push((
                chat.to_owned(),
                Value::record([
                    ("id", Value::from(chat)),
                    ("wake_at", ms("wakeAtMs")),
                    ("slept_at", ms("sleptAtMs")),
                    ("reason", Value::from(sleep["reason"].as_str().unwrap_or("").trim())),
                    ("host", Value::from(host.as_deref().unwrap_or(""))),
                ]),
            ));
        }
    }
    sleeps.sort_by(|a, b| a.0.cmp(&b.0));
    list(sleeps.into_iter().map(|(_, sleep)| sleep))
}

/// A delivered wake prompt as a user message's chip: "Woke after 2 hours",
/// "Woken early after 2 minutes" (someone pressed Wake now), or "Woke up",
/// with what the agent said it was waiting for. None for a message a person
/// wrote. (English, as the transcript's other chips made here are.)
pub(crate) fn wake_chip(text: &str) -> Option<Value> {
    let wake = zeron_proto::sleep::wake_message(text)?;
    let label = match (&wake.slept_for, wake.skipped) {
        (Some(gap), true) => format!("Woken early after {gap}"),
        (Some(gap), false) => format!("Woke after {gap}"),
        (None, _) => "Woke up".to_owned(),
    };
    let reason = text
        .split("\n\n")
        .find_map(|block| block.trim().strip_prefix("You said you were waiting for:"))
        .map(|reason| reason.split_whitespace().collect::<Vec<_>>().join(" "))
        .unwrap_or_default();
    Some(Value::record([
        ("kind", Value::from("file")),
        ("icon", Value::from("moon")),
        ("name", Value::from(label.as_str())),
        ("meta", Value::from(reason.as_str())),
    ]))
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use zeron_proto::sleep::{SleepRecord, wake_prompt};

    use super::*;
    use crate::auth::text;

    fn sleep(chat: &str, wake_at: i64, reason: Option<&str>) -> Json {
        json!({ "id": format!("sleep-{chat}"), "chatId": chat, "wakeAtMs": wake_at, "sleptAtMs": 1_000, "reason": reason })
    }

    fn get(item: &Value, key: &str) -> String {
        item.field(key).map(text).unwrap_or_default()
    }

    /// A sleep on another host shows for its chat with the host to wake it
    /// on; a chat this device's engine lists too shows once, as its own.
    #[test]
    fn sleeps_merge_across_hosts_by_chat() {
        let state = State { published: Published::new("fork.sleeps", list([])), listed: RefCell::default() };
        state.listed(Some("server"), Some(json!({ "sleeps": [sleep("c-2", 9_000, Some(" the build ")), sleep("c-1", 7_000, None)] })));
        state.listed(None, Some(json!({ "sleeps": [sleep("c-1", 5_000, None)] })));
        let shown = state.published.last();
        let rows: Vec<_> = shown.list().iter().map(|s| (get(s, "id"), get(s, "host"))).collect();
        assert_eq!(rows, [("c-1".to_owned(), String::new()), ("c-2".to_owned(), "server".to_owned())]);
        assert_eq!(shown.list()[0].field("wake_at").and_then(Value::as_f64), Some(5_000.));
        assert_eq!(shown.list()[1].field("slept_at").and_then(Value::as_f64), Some(1_000.));
        assert_eq!(get(&shown.list()[1], "reason"), "the build");
        // Woken (or its host let go): its line goes; the other's stays.
        state.listed(Some("server"), None);
        let shown = state.published.last();
        assert_eq!(shown.list().len(), 1);
        assert_eq!(get(&shown.list()[0], "id"), "c-1");
        state.listed(None, Some(json!({ "sleeps": [] })));
        assert!(state.published.last().list().is_empty());
    }

    /// Wake now goes to the engine holding the sleep.
    #[test]
    fn wake_now_goes_to_the_host_that_listed_the_sleep() {
        let here = Value::record([("chat", Value::from("c-1")), ("host", Value::from(""))]);
        assert_eq!(wake(&here), Some(json!({ "chatId": "c-1" })));
        let there = Value::record([("chat", Value::from("c-1")), ("host", Value::from("server"))]);
        assert_eq!(wake(&there), Some(json!({ "chatId": "c-1", "targetDeviceId": "server" })));
        assert_eq!(wake(&Value::record([("host", Value::from("server"))])), None);
    }

    fn record(now: i64, gap: i64) -> SleepRecord {
        SleepRecord {
            id: "s".into(),
            chat_id: "c".into(),
            wake_at_ms: now + gap,
            slept_at_ms: now,
            reason: Some("the deploy to finish".into()),
            wake_prompt: None,
            until_chats: Vec::new(),
        }
    }

    /// The engine's own wake prompt reads back as a chip; a person's message
    /// that happens to start alike doesn't.
    #[test]
    fn a_delivered_wake_reads_as_a_chip() {
        let now = 1_700_000_000_000;
        let two_hours = 2 * 60 * 60 * 1_000;
        let on_time = wake_prompt(&record(now, two_hours), now + two_hours, &[]);
        let chip = wake_chip(&on_time).expect("a wake");
        assert_eq!(get(&chip, "name"), "Woke after 2 hours");
        assert_eq!(get(&chip, "icon"), "moon");
        assert_eq!(get(&chip, "kind"), "file");
        assert_eq!(get(&chip, "meta"), "the deploy to finish");

        let early = wake_prompt(&record(now, two_hours), now + 2 * 60 * 1_000, &[]);
        assert_eq!(get(&wake_chip(&early).expect("a wake"), "name"), "Woken early after 2 minutes");

        assert_eq!(get(&wake_chip("Waking up.").expect("a wake"), "name"), "Woke up");
        assert!(wake_chip("Waking up now, are you there?").is_none());
        assert!(wake_chip("Please wake the server").is_none());
    }

    /// In a transcript the wake is a message with that chip and no words of
    /// its own (src/chat.rs `message`); the prompt the agent read is there
    /// to copy. A person's message is theirs, as written.
    #[test]
    fn a_wake_in_a_transcript_is_its_chip_not_its_prompt() {
        let now = 1_700_000_000_000;
        let prompt = wake_prompt(&record(now, 60 * 60 * 1_000), now + 60 * 60 * 1_000, &[]);
        let said = |text: &str| json!({ "id": "u", "role": "user", "parts": [{ "kind": "text", "id": "t", "text": text }] });
        let shown = crate::chat::message(&said(&prompt), None).expect("a wake shows");
        assert_eq!(get(&shown, "role"), "user");
        assert_eq!(get(&shown, "text"), "");
        let chips = shown.field("attachments").expect("its chip").list();
        assert_eq!(chips.len(), 1);
        assert_eq!(get(&chips[0], "name"), "Woke after 1 hour");
        assert_eq!(get(&shown, "copy"), prompt);

        let typed = crate::chat::message(&said("Wake me when it's done"), None).expect("a prompt shows");
        assert_eq!(get(&typed, "text"), "Wake me when it's done");
        assert!(typed.field("attachments").is_none_or(|chips| chips.list().is_empty()));
    }
}

//! `secure_input`: an agent asks for a secret (a token for a dotenv file, or
//! for one command's environment); the person types it here and it goes
//! straight to the chat's host, which uses it and tells the model only
//! whether it was provided. (The GPUI app's crates/ui/src/secure_input.rs;
//! the engine's half is crates/engine/src/agent_rpc/secure_input.rs.)
//!
//!   shared `fork.secure_input`   the requests waiting, oldest first:
//!                  { id, chat, label, prompt, env, actions, at (ms),
//!                    host ("" for this device's engine) }
//!   action `fork.secure_input.answer`  ({ id, chat, host, secret } or
//!                  { id, chat, host, declined = true }) → whether the host
//!                  took it (false: the request was no longer waiting).
//!                  Errors: "empty", "too_long", "offline", "signed_out",
//!                  "failed"; refused to a template in preview
//!
//! Requests are metadata only: the value never comes back from the engine.
//! On its way out it is held by the field's own state in the script
//! (ui/screens/chat/tools/secure_input.luau, cleared as it's sent), this
//! action's argument, and the frame written to the engine's socket; it is
//! never in a shared or persisted state, a log line or an error (an error
//! here is one of the words above, never the engine's text).
//!
//! A request is listed by its chat's host, so the list is each followed
//! engine's ([`super::follow`]) merged: one request once (this device's
//! listing first), and its answer sent to the engine that listed it.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use serde_json::{Value as Json, json};
use zgx_script::{ScriptHost, Value};

use super::{Published, addressed, field, follow, list};
use crate::engine;

/// The engine's own cap (`zeron_proto::secure_input::MAX_SECURE_INPUT_BYTES`):
/// more is refused here, so the engine never has to say so.
const MAX_BYTES: usize = zeron_proto::secure_input::MAX_SECURE_INPUT_BYTES;

struct State {
    published: Published,
    /// What each followed engine lists (`None`: this device's).
    listed: RefCell<BTreeMap<Option<String>, Vec<Json>>>,
}

thread_local! {
    static STATE: Rc<State> = Rc::new(State {
        published: Published::new("fork.secure_input", list([])),
        listed: RefCell::default(),
    });
}

pub fn install(host: &ScriptHost) {
    let state = STATE.with(Rc::clone);
    if state.published.install(host) {
        let state = state.clone();
        follow::install("WatchSecureInput", move |host, frame| state.listed(host, frame));
    }
    host.async_action("fork.secure_input.answer", |args| {
        // (A template in preview answers nothing for the person.)
        let request = crate::plugins::preview::refuse("fork.secure_input.answer").and_then(|()| answer(&args));
        // (`args` holds the value: dropped here, not kept by the call.)
        drop(args);
        async move {
            let reply = engine::get().call("SubmitSecureInput", request?).await;
            match reply {
                Ok(reply) => Ok(Value::Bool(reply["accepted"].as_bool().unwrap_or(false))),
                Err(error) => Err(engine::outcome(&error).to_string()),
            }
        }
    });
}

/// `SubmitSecureInput`'s params for the action's argument.
fn answer(args: &Value) -> Result<Json, String> {
    let mut params = serde_json::Map::new();
    params.insert("chatId".into(), field(args, "chat").ok_or("failed")?.into());
    params.insert("requestId".into(), field(args, "id").ok_or("failed")?.into());
    if matches!(args.field("declined"), Some(Value::Bool(true))) {
        params.insert("declined".into(), true.into());
    } else {
        // As typed: a value's leading or trailing space may be part of it.
        let secret = match args.field("secret") {
            Some(Value::Str(secret)) => secret.to_string(),
            Some(Value::Text(secret)) => secret.to_string(),
            _ => String::new(),
        };
        if secret.is_empty() {
            return Err("empty".into());
        }
        if secret.len() > MAX_BYTES {
            return Err("too_long".into());
        }
        params.insert("secret".into(), secret.into());
    }
    Ok(addressed(params, field(args, "host").as_deref()))
}

impl State {
    fn listed(&self, host: Option<&str>, frame: Option<Json>) {
        let key = host.map(str::to_owned);
        match frame {
            Some(Json::Array(prompts)) => {
                self.listed.borrow_mut().insert(key, prompts);
            }
            _ => {
                self.listed.borrow_mut().remove(&key);
            }
        }
        self.published.set(merged(&self.listed.borrow()));
    }
}

/// Every engine's requests as one list, oldest first. A request listed
/// twice (by this device's engine and through it again) shows once, as this
/// device's.
fn merged(listed: &BTreeMap<Option<String>, Vec<Json>>) -> Value {
    let mut seen = BTreeSet::new();
    let mut prompts: Vec<(i64, Value)> = Vec::new();
    // (`None` sorts first: this device's own listing wins.)
    for (host, list) in listed {
        for prompt in list {
            let text = |key: &str| prompt[key].as_str().unwrap_or("");
            let (id, chat) = (text("requestId"), text("chatId"));
            if id.is_empty() || chat.is_empty() || !seen.insert(id.to_owned()) {
                continue;
            }
            let at = prompt["requestedAtMs"].as_i64().unwrap_or(0);
            prompts.push((
                at,
                Value::record([
                    ("id", Value::from(id)),
                    ("chat", Value::from(chat)),
                    ("label", Value::from(text("label"))),
                    ("prompt", Value::from(text("prompt"))),
                    ("env", Value::from(text("envVar"))),
                    ("actions", Value::from(text("actions"))),
                    ("at", Value::Num(at as f64)),
                    ("host", Value::from(host.as_deref().unwrap_or(""))),
                ]),
            ));
        }
    }
    prompts.sort_by_key(|(at, _)| *at);
    list(prompts.into_iter().map(|(_, prompt)| prompt))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::text;

    fn prompt(id: &str, chat: &str, at: i64) -> Json {
        json!({
            "requestId": id, "chatId": chat, "label": "API token", "prompt": "For the deploy.",
            "envVar": "API_TOKEN", "actions": "write API_TOKEN to .env.local", "requestedAtMs": at,
        })
    }

    fn ids(value: &Value) -> Vec<(String, String)> {
        let get = |item: &Value, key: &str| item.field(key).map(text).unwrap_or_default();
        value.list().iter().map(|item| (get(item, "id"), get(item, "host"))).collect()
    }

    /// Every followed engine's requests show, oldest first, each with the
    /// engine that listed it; one listed twice shows once, as this device's.
    #[test]
    fn requests_merge_across_hosts_oldest_first() {
        let mut listed = BTreeMap::new();
        listed.insert(Some("server".to_owned()), vec![prompt("r-2", "c-2", 20), prompt("r-1", "c-1", 5)]);
        listed.insert(None, vec![prompt("r-1", "c-1", 5), prompt("r-3", "c-3", 30)]);
        let merged = merged(&listed);
        assert_eq!(
            ids(&merged),
            [("r-1".to_owned(), String::new()), ("r-2".to_owned(), "server".to_owned()), ("r-3".to_owned(), String::new())]
        );
        let first = &merged.list()[0];
        assert_eq!(first.field("label").map(text).as_deref(), Some("API token"));
        assert_eq!(first.field("actions").map(text).as_deref(), Some("write API_TOKEN to .env.local"));
        assert_eq!(first.field("env").map(text).as_deref(), Some("API_TOKEN"));
        assert_eq!(first.field("at").and_then(Value::as_f64), Some(5.0));
    }

    /// A host's stream ending (or the host no longer followed) takes its
    /// requests off the list; the rest stay.
    #[test]
    fn a_host_let_go_takes_its_requests_with_it() {
        let state = State { published: Published::new("fork.secure_input", list([])), listed: RefCell::default() };
        state.listed(None, Some(json!([prompt("r-1", "c-1", 1)])));
        state.listed(Some("server"), Some(json!([prompt("r-2", "c-2", 2)])));
        assert_eq!(ids(&state.published.last()).len(), 2);
        state.listed(Some("server"), None);
        assert_eq!(ids(&state.published.last()), [("r-1".to_owned(), String::new())]);
        state.listed(None, Some(json!([])));
        assert!(state.published.last().list().is_empty());
    }

    fn args(fields: &[(&str, Value)]) -> Value {
        Value::record(fields.iter().map(|(key, value)| (*key, value.clone())))
    }

    /// The answer goes to the engine that listed the request: this device's
    /// with no target, another's by its id. The value goes as typed.
    #[test]
    fn an_answer_goes_to_the_host_that_listed_it() {
        let here = args(&[("id", "r-1".into()), ("chat", "c-1".into()), ("host", "".into()), ("secret", " tok en ".into())]);
        assert_eq!(answer(&here).unwrap(), json!({ "chatId": "c-1", "requestId": "r-1", "secret": " tok en " }));
        let there = args(&[("id", "r-1".into()), ("chat", "c-1".into()), ("host", "server".into()), ("secret", "t".into())]);
        assert_eq!(
            answer(&there).unwrap(),
            json!({ "chatId": "c-1", "requestId": "r-1", "secret": "t", "targetDeviceId": "server" })
        );
    }

    /// Declining sends no value, whatever the field held.
    #[test]
    fn declining_sends_no_value() {
        let declined = args(&[
            ("id", "r-1".into()),
            ("chat", "c-1".into()),
            ("host", "server".into()),
            ("declined", Value::Bool(true)),
            ("secret", "typed-but-declined".into()),
        ]);
        let params = answer(&declined).unwrap();
        assert_eq!(params, json!({ "chatId": "c-1", "requestId": "r-1", "declined": true, "targetDeviceId": "server" }));
        assert!(!params.to_string().contains("typed-but-declined"));
    }

    /// What the engine would refuse is refused here, with a word for it: the
    /// error never carries the value.
    #[test]
    fn an_empty_or_oversized_value_is_refused_without_quoting_it() {
        let empty = args(&[("id", "r-1".into()), ("chat", "c-1".into()), ("secret", "".into())]);
        assert_eq!(answer(&empty).unwrap_err(), "empty");
        let missing = args(&[("id", "r-1".into()), ("chat", "c-1".into())]);
        assert_eq!(answer(&missing).unwrap_err(), "empty");
        let huge = "s".repeat(MAX_BYTES + 1);
        let long = args(&[("id", "r-1".into()), ("chat", "c-1".into()), ("secret", huge.as_str().into())]);
        assert_eq!(answer(&long).unwrap_err(), "too_long");
        let unnamed = args(&[("secret", "hunter2".into())]);
        let error = answer(&unnamed).unwrap_err();
        assert_eq!(error, "failed");
        assert!(!error.contains("hunter2"));
    }
}

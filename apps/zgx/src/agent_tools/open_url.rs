//! The pages agents ask to show (`open_url`): the tool reaches this
//! device's engine, which says so on `WatchOpenUrl`; this follows it and
//! hands each request to the scripts once, which open it in the open chat's
//! browser tab or the system browser (ui/screens/agent_tools.luau `open`:
//! the agent's own target, else "Open links in"). The GPUI app's
//! crates/ui/src/shell/agent_open_url.rs.
//!
//!   shared `fork.open_url`   { seq, url, target = "internal" | "external"
//!                            | nil, chat = id | nil }: the latest request
//!                            (nil before any). `seq` counts up in this
//!                            app, a new one for each request: the scripts
//!                            open a `seq` once across windows and reloads
//!                            (`fork.agent_tools.fresh`).
//!
//! The frame a subscription opens with is the latest past request, not a
//! new one: nothing is opened for it, and a restarted engine (counting from
//! 1 again) starts from there. Only an `http(s)` address is passed on, as
//! the engine only takes one.

use std::cell::RefCell;

use serde_json::Value as Json;
use zeron_proto::open_url::validate_http_url;
use zgx_script::{ScriptHost, Value};

use super::{Published, follow};

#[derive(Default)]
struct State {
    /// The engine's newest generation heard: one request opens once.
    handled: u64,
    /// How many requests have been passed to the scripts.
    seq: u64,
}

thread_local! {
    static REQUEST: Published = Published::new("fork.open_url", Value::Nil);
    static STATE: RefCell<State> = RefCell::default();
}

pub(crate) fn install(host: &ScriptHost) {
    if !REQUEST.with(|request| request.install(host)) {
        return;
    }
    follow::local("WatchOpenUrl", |first, frame| {
        if let Some(request) = STATE.with(|state| state.borrow_mut().heard(first, &frame)) {
            REQUEST.with(|shown| shown.set(request));
        }
    });
}

impl State {
    /// A frame: the request to open, if it is a new one.
    fn heard(&mut self, first: bool, frame: &Json) -> Option<Value> {
        let generation = frame["generation"].as_u64()?;
        if first {
            self.handled = generation;
            return None;
        }
        if generation <= self.handled {
            return None;
        }
        self.handled = generation;
        let url = validate_http_url(frame["url"].as_str()?).ok()?;
        self.seq += 1;
        let target = match frame["target"].as_str() {
            Some(target @ ("internal" | "external")) => Value::from(target),
            _ => Value::Nil,
        };
        let chat = frame["chatId"].as_str().filter(|chat| !chat.is_empty()).map_or(Value::Nil, Value::from);
        Some(Value::record([
            ("seq", Value::from(self.seq as f64)),
            ("url", Value::from(url.as_str())),
            ("target", target),
            ("chat", chat),
        ]))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn frame(generation: u64, url: &str) -> Json {
        json!({ "generation": generation, "url": url })
    }

    fn seq(request: &Option<Value>) -> Option<f64> {
        request.as_ref().and_then(|request| request.field("seq")).and_then(Value::as_f64)
    }

    /// The GPUI app's `each_generation_is_claimed_once_and_a_restart_rebases`.
    #[test]
    fn each_request_is_passed_on_once_and_a_restart_starts_again() {
        let mut state = State::default();
        // What a subscription opens with was asked before: not opened.
        assert!(state.heard(true, &frame(4, "https://example.com/old")).is_none());
        let request = state.heard(false, &frame(5, "https://example.com/a"));
        assert_eq!(seq(&request), Some(1.0));
        assert_eq!(request.unwrap().field("url"), Some(&Value::from("https://example.com/a")));
        // The same one again, or an older one: nothing.
        assert!(state.heard(false, &frame(5, "https://example.com/a")).is_none());
        assert!(state.heard(false, &frame(3, "https://example.com/b")).is_none());
        // The same address asked for again is a new request.
        assert_eq!(seq(&state.heard(false, &frame(6, "https://example.com/a"))), Some(2.0));
        // A reconnect opens with the latest: still not a new one.
        assert!(state.heard(true, &frame(6, "https://example.com/a")).is_none());
        // A restarted engine counts from 1 again; this app's `seq` goes on.
        assert!(state.heard(true, &frame(0, "")).is_none());
        assert_eq!(seq(&state.heard(false, &frame(1, "https://example.com/c"))), Some(3.0));
    }

    #[test]
    fn a_request_carries_the_agents_target_and_its_chat() {
        let mut state = State::default();
        let plain = state.heard(false, &frame(1, "https://example.com")).unwrap();
        assert_eq!(plain.field("target"), Some(&Value::Nil));
        assert_eq!(plain.field("chat"), Some(&Value::Nil));
        let aimed = state
            .heard(false, &json!({ "generation": 2, "url": "https://example.com", "target": "internal", "chatId": "c1" }))
            .unwrap();
        assert_eq!(aimed.field("target"), Some(&Value::from("internal")));
        assert_eq!(aimed.field("chat"), Some(&Value::from("c1")));
        let outside = state.heard(false, &json!({ "generation": 3, "url": "https://example.com", "target": "external" })).unwrap();
        assert_eq!(outside.field("target"), Some(&Value::from("external")));
        // A target this app doesn't know is the person's setting's to say.
        let odd = state.heard(false, &json!({ "generation": 4, "url": "https://example.com", "target": "window" })).unwrap();
        assert_eq!(odd.field("target"), Some(&Value::Nil));
    }

    /// Only a web page is passed on (the engine takes nothing else; a frame
    /// that isn't one is dropped, and still counts as heard).
    #[test]
    fn only_a_web_address_is_passed_on() {
        let mut state = State::default();
        for (generation, url) in [(1, "file:///etc/passwd"), (2, "javascript:alert(1)"), (3, ""), (4, "https://")] {
            assert!(state.heard(false, &frame(generation, url)).is_none(), "{url}");
        }
        assert!(state.heard(false, &json!({ "generation": 5 })).is_none());
        assert_eq!(seq(&state.heard(false, &frame(6, "http://localhost:3000/"))), Some(1.0));
    }
}

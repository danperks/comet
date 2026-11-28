//! The pings agents send with `notify_user`: a desktop banner that opens
//! the chat that sent it. This device's engine says the ones its own agents
//! send (`WatchNotifyUser`), and the synced registry carries the latest
//! from any device (`WatchAgentNotify`). The GPUI app's
//! crates/ui/src/agent_notify.rs.
//!
//! The agent asked for attention, so the banner shows even while Zeron is
//! in front; only Settings → Notifications' banners switch mutes it (and,
//! with it, the chime).
//!
//!   shared `fork.notify_user`   { seq, urgency = "normal" | "high", chat =
//!                               id | nil }: the latest ping shown (nil
//!                               before any), a new `seq` for each. The
//!                               banner is posted here; the scripts ring
//!                               the "request" chime for a high one, once
//!                               (ui/screens/agent_tools.luau).
//!
//! Not shown: the frame a subscription opens with (the latest past ping,
//! not a new one); a relayed ping this device sent itself (already shown
//! from its own engine) or one more than two minutes old (a device coming
//! online shouldn't ring for something long past); and any relayed ping
//! until this device's id is known, since its own echo can't be told apart.

use std::cell::{Cell, RefCell};

use serde_json::Value as Json;
use zeron_proto::notify_user::{NotifyUrgency, NotifyUserEvent, relay_is_fresh};
use zgx_script::{ScriptHost, Value};

use super::{Published, follow};
use crate::engine;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    /// Accepted by this device's engine.
    Local,
    /// Relayed through the registry, possibly from this device.
    Relay,
}

thread_local! {
    static PING: Published = Published::new("fork.notify_user", Value::Nil);
    static SEQ: Cell<u64> = const { Cell::new(0) };
    /// This device's id, once its engine has said.
    static HERE: RefCell<Option<String>> = const { RefCell::new(None) };
}

pub(crate) fn install(host: &ScriptHost) {
    if !PING.with(|ping| ping.install(host)) {
        return;
    }
    engine::get().on_connect(|rpc| {
        let rpc = rpc.clone();
        engine::get().spawn(async move {
            if let Some(id) = engine::local_device(&rpc).await {
                HERE.with(|here| *here.borrow_mut() = Some(id));
            }
        });
    });
    follow::local("WatchNotifyUser", |first, frame| heard(Source::Local, first, frame));
    follow::local("WatchAgentNotify", |first, frame| heard(Source::Relay, first, frame));
}

fn heard(source: Source, first: bool, frame: Json) {
    let here = HERE.with(|here| here.borrow().clone());
    let Some(event) = shown(source, first, frame, here.as_deref(), now_ms()) else {
        return;
    };
    if !crate::settings::desktop_banners() {
        return;
    }
    zeron_notify::post(&event.title, &event.body, event.session_id.as_deref());
    let seq = SEQ.with(|seq| seq.replace(seq.get() + 1) + 1);
    PING.with(|ping| ping.set(published(seq, &event)));
}

/// The ping a frame is, if it is one to show.
fn shown(source: Source, first: bool, frame: Json, here: Option<&str>, now_ms: i64) -> Option<NotifyUserEvent> {
    let event = serde_json::from_value::<NotifyUserEvent>(frame).ok()?;
    if first || event.generation == 0 || event.title.is_empty() {
        return None;
    }
    let show = match source {
        Source::Local => true,
        Source::Relay => here.is_some() && event.source_device_id.as_deref() != here && relay_is_fresh(&event, now_ms),
    };
    show.then_some(event)
}

fn published(seq: u64, event: &NotifyUserEvent) -> Value {
    Value::record([
        ("seq", Value::from(seq as f64)),
        ("urgency", Value::from(if event.urgency == NotifyUrgency::High { "high" } else { "normal" })),
        ("chat", event.session_id.as_deref().map_or(Value::Nil, Value::from)),
    ])
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn frame(source_device: Option<&str>, at_ms: i64) -> Json {
        json!({
            "generation": 3,
            "title": "Blocked",
            "body": "VPN down",
            "urgency": "high",
            "sessionId": "chat-1",
            "sourceDeviceId": source_device,
            "atMs": at_ms,
        })
    }

    /// The GPUI app's `local_pings_always_show`.
    #[test]
    fn this_devices_pings_always_show() {
        let event = shown(Source::Local, false, frame(Some("me"), 0), Some("me"), 10_000_000).unwrap();
        assert_eq!((event.title.as_str(), event.body.as_str()), ("Blocked", "VPN down"));
        assert_eq!(event.session_id.as_deref(), Some("chat-1"));
        // (Before this device's id is known, too.)
        assert!(shown(Source::Local, false, frame(Some("me"), 0), None, 0).is_some());
        // Nothing sent yet, or something that isn't a ping.
        let empty = json!({ "generation": 0, "title": "", "body": "" });
        assert!(shown(Source::Local, false, empty, Some("me"), 0).is_none());
        assert!(shown(Source::Local, false, json!({ "generation": 2 }), Some("me"), 0).is_none());
    }

    /// What a subscription opens with is the latest past ping: a reconnect
    /// or a restart rings for nothing.
    #[test]
    fn the_ping_a_subscription_opens_with_is_not_shown() {
        assert!(shown(Source::Local, true, frame(Some("me"), 0), Some("me"), 0).is_none());
        assert!(shown(Source::Relay, true, frame(Some("other"), 1_000), Some("me"), 1_000).is_none());
    }

    /// The GPUI app's `relayed_pings_skip_this_device_and_stale_ones`.
    #[test]
    fn relayed_pings_skip_this_device_and_stale_ones() {
        let now = 1_000_000;
        assert!(shown(Source::Relay, false, frame(Some("other"), now), Some("me"), now).is_some());
        assert!(shown(Source::Relay, false, frame(Some("me"), now), Some("me"), now).is_none());
        assert!(shown(Source::Relay, false, frame(Some("other"), 0), Some("me"), now).is_none());
        // Its own echo can't be told apart until this device's id is known.
        assert!(shown(Source::Relay, false, frame(Some("other"), now), None, now).is_none());
    }

    #[test]
    fn the_scripts_hear_how_urgent_and_which_chat_never_the_words() {
        let event = shown(Source::Local, false, frame(None, 0), None, 0).unwrap();
        let said = published(7, &event);
        assert_eq!(said.field("seq"), Some(&Value::from(7.0)));
        assert_eq!(said.field("urgency"), Some(&Value::from("high")));
        assert_eq!(said.field("chat"), Some(&Value::from("chat-1")));
        assert!(said.field("title").is_none() && said.field("body").is_none());
        let quiet = serde_json::from_value::<NotifyUserEvent>(json!({ "generation": 1, "title": "Done", "body": "Merged" })).unwrap();
        let said = published(8, &quiet);
        assert_eq!(said.field("urgency"), Some(&Value::from("normal")));
        assert_eq!(said.field("chat"), Some(&Value::Nil));
    }
}

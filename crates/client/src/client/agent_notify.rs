//! Agent `notify_user` pings for viewer devices.
//!
//! The engine that accepts a ping writes it to the synced registry as ONE
//! field on one row (`agentNotify`/`latest`, a whole `NotifyUserEvent`, so LWW
//! never mixes two pings — `zeron_doc::registry::agent_notify`). A viewer
//! shows a relayed ping it hasn't shown yet, from another device, no older
//! than the relay's freshness window — the desktop's `should_show` for relayed
//! pings (`crates/ui/src/agent_notify.rs`).
//!
//! The row isn't part of the derived workspace (it never changes a view
//! model, so it raises no `WorkspaceChanged`); [`Client::watch_agent_pings`]
//! reads it at the client's re-derive cadence instead.

use std::time::Duration;

use serde_json::Value;
use tokio_util::sync::CancellationToken;
use zeron_proto::notify_user::{NotifyUrgency, NotifyUserEvent, relay_is_fresh};

use super::Client;
use crate::{lock, now_ms};

const POLL: Duration = Duration::from_secs(1);

/// A ping to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentPing {
    /// Identity of one accepted ping. Generations restart with the accepting
    /// engine, so the source device and accept time disambiguate.
    pub key: String,
    pub title: String,
    pub body: String,
    /// High urgency plays the sound, like the desktop.
    pub high_urgency: bool,
    /// The chat a tap opens.
    pub chat_id: Option<String>,
}

/// The relayed ping in `event` (the row's field), when a viewer on
/// `local_device` should show it at `now_ms`.
pub fn relayed_ping(event: &Value, local_device: &str, now_ms: i64) -> Option<AgentPing> {
    let parsed: NotifyUserEvent = serde_json::from_value(event.clone()).ok()?;
    if parsed.title.is_empty()
        || parsed.source_device_id.as_deref() == Some(local_device)
        || !relay_is_fresh(&parsed, now_ms)
    {
        return None;
    }
    let chat_id = parsed
        .session_id
        .clone()
        .or_else(|| {
            event
                .get("chatId")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .filter(|id| !id.is_empty());
    Some(AgentPing {
        key: format!(
            "{}#{}#{}",
            parsed.source_device_id.as_deref().unwrap_or_default(),
            parsed.generation,
            parsed.at_ms
        ),
        title: parsed.title,
        body: parsed.body,
        high_urgency: parsed.urgency == NotifyUrgency::High,
        chat_id,
    })
}

/// A running [`Client::watch_agent_pings`]; cancelling or dropping it stops
/// delivery.
#[derive(Debug)]
pub struct AgentPingWatch {
    cancel: CancellationToken,
}

impl AgentPingWatch {
    pub fn cancel(&self) {
        self.cancel.cancel();
    }
}

impl Drop for AgentPingWatch {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl Client {
    /// The registry's latest relayed ping, if this device should show it now.
    pub fn latest_agent_ping(&self) -> Option<AgentPing> {
        let event = lock(self.inner.workspace.doc()).agent_notify()?;
        relayed_ping(&event, &self.inner.config.device_id, now_ms())
    }

    /// Deliver each new ping to `on_ping` (from a client thread), once.
    /// `last_shown` is the key the platform showed last (it persists it
    /// across launches), so a restart doesn't ring again for the same ping.
    /// Stops on cancel/drop or client shutdown.
    pub fn watch_agent_pings<F>(&self, last_shown: Option<String>, mut on_ping: F) -> AgentPingWatch
    where
        F: FnMut(AgentPing) + Send + 'static,
    {
        let cancel = CancellationToken::new();
        let stop = cancel.clone();
        let shutdown = self.inner.cancel.clone();
        let client = Client {
            inner: self.inner.clone(),
        };
        crate::runtime::shared().spawn(async move {
            let mut last = last_shown;
            let mut tick = tokio::time::interval(POLL);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    biased;
                    _ = stop.cancelled() => return,
                    _ = shutdown.cancelled() => return,
                    _ = tick.tick() => {}
                }
                if let Some(ping) = client.latest_agent_ping()
                    && last.as_deref() != Some(ping.key.as_str())
                {
                    last = Some(ping.key.clone());
                    on_ping(ping);
                }
            }
        });
        AgentPingWatch { cancel }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use serde_json::json;

    use super::*;
    use crate::{ClientConfig, Credentials, DemoOptions, events::NullListener};

    const NOW: i64 = 1_787_250_600_000;

    fn ping(generation: u64, source: &str, at_ms: i64) -> Value {
        json!({
            "generation": generation,
            "title": "Blocked",
            "body": "VPN down",
            "urgency": "high",
            "sessionId": "chat-1",
            "sourceDeviceId": source,
            "atMs": at_ms,
        })
    }

    #[test]
    fn a_fresh_ping_from_another_device_is_shown() {
        let shown = relayed_ping(&ping(3, "dev-mac", NOW), "phone", NOW + 5_000).unwrap();
        assert_eq!(
            shown,
            AgentPing {
                key: format!("dev-mac#3#{NOW}"),
                title: "Blocked".into(),
                body: "VPN down".into(),
                high_urgency: true,
                chat_id: Some("chat-1".into()),
            }
        );
    }

    #[test]
    fn stale_unset_untitled_and_own_pings_stay_quiet() {
        assert_eq!(
            relayed_ping(&ping(3, "dev-mac", NOW - 120_001), "phone", NOW),
            None,
            "a device that comes online later doesn't ring for something long past"
        );
        assert_eq!(relayed_ping(&ping(0, "dev-mac", NOW), "phone", NOW), None);
        assert_eq!(relayed_ping(&ping(3, "phone", NOW), "phone", NOW), None);
        let mut untitled = ping(3, "dev-mac", NOW);
        untitled["title"] = json!("");
        assert_eq!(relayed_ping(&untitled, "phone", NOW), None);
        assert_eq!(relayed_ping(&json!({ "nope": 1 }), "phone", NOW), None);
    }

    #[test]
    fn chat_id_is_accepted_as_the_session_alias() {
        let mut aliased = ping(3, "dev-mac", NOW);
        aliased.as_object_mut().unwrap().remove("sessionId");
        aliased["chatId"] = json!("chat-2");
        let shown = relayed_ping(&aliased, "phone", NOW).unwrap();
        assert_eq!(shown.chat_id.as_deref(), Some("chat-2"));
        assert!(!shown.key.is_empty());
    }

    /// Generations restart with the accepting engine: a restarted host's
    /// first ping is not the old generation 1.
    #[test]
    fn a_restarted_engines_ping_has_a_new_key() {
        let before = relayed_ping(&ping(1, "dev-mac", NOW - 60_000), "phone", NOW).unwrap();
        let after = relayed_ping(&ping(1, "dev-mac", NOW), "phone", NOW).unwrap();
        assert_ne!(before.key, after.key);
    }

    fn demo_client(dir: &std::path::Path) -> Client {
        let mut config = ClientConfig::new("https://edge.invalid", dir);
        config.device_id = "phone".into();
        Client::new(
            config,
            Credentials::Demo(DemoOptions::default()),
            Arc::new(NullListener),
        )
        .unwrap()
    }

    #[test]
    fn the_watch_rings_once_per_ping_from_the_registry_row() {
        let dir = tempfile::tempdir().unwrap();
        let client = demo_client(dir.path());
        let seen = Arc::new(Mutex::new(Vec::<AgentPing>::new()));
        let sink = seen.clone();
        let watch = client.watch_agent_pings(None, move |p| sink.lock().unwrap().push(p));

        let first = ping(1, "dev-mac", now_ms());
        client
            .inner
            .workspace
            .mutate(|doc| doc.set_agent_notify(&first));
        std::thread::sleep(POLL * 3);
        assert_eq!(
            seen.lock().unwrap().len(),
            1,
            "re-read every tick, rung once"
        );
        assert_eq!(client.latest_agent_ping().unwrap().title, "Blocked");

        let second = ping(2, "dev-mac", now_ms());
        client
            .inner
            .workspace
            .mutate(|doc| doc.set_agent_notify(&second));
        std::thread::sleep(POLL * 2);
        assert_eq!(seen.lock().unwrap().len(), 2);

        watch.cancel();
        let third = ping(3, "dev-mac", now_ms());
        client
            .inner
            .workspace
            .mutate(|doc| doc.set_agent_notify(&third));
        std::thread::sleep(POLL * 2);
        assert_eq!(seen.lock().unwrap().len(), 2, "nothing after cancel");
        client.shutdown();
    }

    #[test]
    fn the_last_shown_ping_does_not_ring_again_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let client = demo_client(dir.path());
        let event = ping(4, "dev-mac", now_ms());
        client
            .inner
            .workspace
            .mutate(|doc| doc.set_agent_notify(&event));
        let key = client.latest_agent_ping().unwrap().key;
        let seen = Arc::new(Mutex::new(0));
        let sink = seen.clone();
        let _watch = client.watch_agent_pings(Some(key), move |_| *sink.lock().unwrap() += 1);
        std::thread::sleep(POLL * 2);
        assert_eq!(*seen.lock().unwrap(), 0);
        client.shutdown();
    }
}

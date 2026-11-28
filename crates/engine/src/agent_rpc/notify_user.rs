//! In-process hub: `NotifyUser` RPC (from an agent's `zeron mcp`) → the
//! desktop UI's `WatchNotifyUser` stream.
//!
//! Debounces identical title+body within [`DEBOUNCE_MS`] so a stuck agent
//! cannot flood the notification center. Showing the banner is the UI's job;
//! this hub validates and fans out.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::watch;
use zeron_proto::notify_user::{
    DEBOUNCE_MS, NotifyTargetResult, NotifyUrgency, NotifyUserEvent, NotifyUserResult,
    validate_notify_user,
};

/// One ping as the agent asked for it (before validation).
pub struct NotifyRequest<'a> {
    pub title: &'a str,
    pub body: &'a str,
    pub urgency: Option<&'a str>,
    pub session_id: Option<&'a str>,
}

/// Fan-out for agent attention pings. Cheap to clone.
#[derive(Clone)]
pub struct NotifyUserHub {
    tx: watch::Sender<NotifyUserEvent>,
    generation: Arc<AtomicU64>,
    last: Arc<Mutex<Option<(String, String, i64)>>>,
}

impl Default for NotifyUserHub {
    fn default() -> Self {
        Self::new()
    }
}

impl NotifyUserHub {
    pub fn new() -> Self {
        let (tx, _) = watch::channel(NotifyUserEvent {
            generation: 0,
            title: String::new(),
            body: String::new(),
            urgency: NotifyUrgency::Normal,
            session_id: None,
            source_device_id: None,
            at_ms: 0,
        });
        Self {
            tx,
            generation: Arc::new(AtomicU64::new(0)),
            last: Arc::new(Mutex::new(None)),
        }
    }

    /// Validate, debounce and publish. `source_device_id` is this engine's id.
    /// The event is `None` when the ping was debounced.
    pub fn request(
        &self,
        request: NotifyRequest<'_>,
        source_device_id: &str,
        now_ms: i64,
    ) -> Result<(NotifyUserResult, Option<NotifyUserEvent>), String> {
        let (title, body, urgency, session_id) = validate_notify_user(
            request.title,
            request.body,
            request.urgency,
            request.session_id,
        )?;
        {
            let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((prev_title, prev_body, at)) = last.as_ref()
                && *prev_title == title
                && *prev_body == body
                && now_ms.saturating_sub(*at) < DEBOUNCE_MS
            {
                let skipped = || NotifyTargetResult {
                    delivered: false,
                    reason: Some("debounced: identical title and body within 30s".into()),
                };
                let result = NotifyUserResult {
                    generation: self.generation.load(Ordering::Relaxed),
                    host: skipped(),
                    relay: skipped(),
                    debounced: true,
                };
                return Ok((result, None));
            }
            *last = Some((title.clone(), body.clone(), now_ms));
        }
        let generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        let source = source_device_id.trim();
        let event = NotifyUserEvent {
            generation,
            title,
            body,
            urgency,
            session_id,
            source_device_id: (!source.is_empty()).then(|| source.to_owned()),
            at_ms: now_ms,
        };
        self.tx.send_replace(event.clone());
        let result = NotifyUserResult {
            generation,
            host: NotifyTargetResult {
                delivered: true,
                reason: Some("queued for Zeron's desktop app on this device".into()),
            },
            relay: NotifyTargetResult {
                delivered: true,
                reason: Some(
                    "relayed to the user's other signed-in devices (shown while their Zeron app is running)"
                        .into(),
                ),
            },
            debounced: false,
        };
        Ok((result, Some(event)))
    }

    pub fn subscribe(&self) -> watch::Receiver<NotifyUserEvent> {
        self.tx.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ping<'a>(title: &'a str, body: &'a str) -> NotifyRequest<'a> {
        NotifyRequest {
            title,
            body,
            urgency: Some("high"),
            session_id: Some("c1"),
        }
    }

    #[test]
    fn request_rejects_empty_title() {
        let hub = NotifyUserHub::new();
        assert!(hub.request(ping("", "body"), "dev", 1).is_err());
    }

    #[test]
    fn debounce_blocks_identical_within_window() {
        let hub = NotifyUserHub::new();
        let (a, event) = hub
            .request(ping("Need you", "VPN down"), "dev", 1_000)
            .unwrap();
        assert!(!a.debounced);
        assert_eq!(a.generation, 1);
        let event = event.expect("published");
        assert_eq!(event.source_device_id.as_deref(), Some("dev"));
        assert_eq!(hub.subscribe().borrow().generation, 1);

        let (b, event) = hub
            .request(ping("Need you", "VPN down"), "dev", 6_000)
            .unwrap();
        assert!(b.debounced);
        assert_eq!(b.generation, 1);
        assert!(event.is_none());
        assert!(!b.host.delivered && !b.relay.delivered);

        let (c, _) = hub
            .request(ping("Need you", "VPN down"), "dev", 1_000 + DEBOUNCE_MS + 1)
            .unwrap();
        assert!(!c.debounced);
        assert_eq!(c.generation, 2);
    }

    #[test]
    fn different_body_is_not_debounced() {
        let hub = NotifyUserHub::new();
        let (a, _) = hub.request(ping("Ping", "one"), "", 100).unwrap();
        let (b, event) = hub.request(ping("Ping", "two"), "", 200).unwrap();
        assert!(!a.debounced && !b.debounced);
        assert_eq!(b.generation, 2);
        assert_eq!(event.unwrap().source_device_id, None);
    }
}

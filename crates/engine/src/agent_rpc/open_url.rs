//! In-process hub: `OpenUrl` RPC (from an agent's `zeron mcp`) → the desktop
//! UI's `WatchOpenUrl` stream.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::sync::watch;
use zeron_proto::open_url::{OpenUrlEvent, OpenUrlTarget, validate_http_url};

/// Fan-out for URL open requests. Cheap to clone.
#[derive(Clone)]
pub struct OpenUrlHub {
    tx: watch::Sender<OpenUrlEvent>,
    generation: Arc<AtomicU64>,
}

impl Default for OpenUrlHub {
    fn default() -> Self {
        Self::new()
    }
}

impl OpenUrlHub {
    pub fn new() -> Self {
        let (tx, _) = watch::channel(OpenUrlEvent {
            generation: 0,
            url: String::new(),
            target: None,
            chat_id: None,
        });
        Self {
            tx,
            generation: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Validate and publish. `target: None` lets the UI apply its setting.
    pub fn request(
        &self,
        url: &str,
        target: Option<OpenUrlTarget>,
        chat_id: Option<String>,
    ) -> Result<OpenUrlEvent, String> {
        let url = validate_http_url(url)?;
        let generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        let event = OpenUrlEvent {
            generation,
            url,
            target,
            chat_id,
        };
        self.tx.send_replace(event.clone());
        Ok(event)
    }

    pub fn subscribe(&self) -> watch::Receiver<OpenUrlEvent> {
        self.tx.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_rejects_non_http() {
        let hub = OpenUrlHub::new();
        assert!(hub.request("javascript:alert(1)", None, None).is_err());
        assert!(hub.request("file:///tmp", None, None).is_err());
        assert!(hub.request("", None, None).is_err());
    }

    #[test]
    fn request_bumps_generation_and_keeps_explicit_target() {
        let hub = OpenUrlHub::new();
        let a = hub
            .request("https://example.com", Some(OpenUrlTarget::Internal), None)
            .unwrap();
        let b = hub
            .request("https://example.com", None, Some("chat-1".into()))
            .unwrap();
        assert_eq!(a.generation, 1);
        assert_eq!(b.generation, 2);
        assert_eq!(a.target, Some(OpenUrlTarget::Internal));
        assert_eq!(b.target, None);
        assert_eq!(b.chat_id.as_deref(), Some("chat-1"));
        assert_eq!(hub.subscribe().borrow().generation, 2);
    }
}

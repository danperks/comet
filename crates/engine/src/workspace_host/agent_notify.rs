//! Registry relay for agent `notify_user` pings: the host writes the latest
//! accepted ping to the synced registry, and every device's UI follows it
//! (`WatchAgentNotify`) to show pings from agents running elsewhere.

use std::sync::Arc;

use futures::StreamExt;
use futures::stream::BoxStream;
use zeron_proto::notify_user::NotifyUserEvent;

use super::{WorkspaceHost, lock};
use crate::EngineError;

impl WorkspaceHost {
    /// Publish `event` as the latest relayed ping. `false` when the registry
    /// already holds it.
    pub fn set_agent_notify(&self, event: &NotifyUserEvent) -> Result<bool, EngineError> {
        let payload = serde_json::to_value(event).map_err(|e| EngineError::Other(e.to_string()))?;
        Ok(self.mutate(|doc| doc.set_agent_notify(&payload)))
    }

    /// The latest relayed ping, if any device ever wrote one.
    pub fn agent_notify(&self) -> Option<NotifyUserEvent> {
        self.read(|doc| doc.agent_notify())
            .and_then(|value| serde_json::from_value(value).ok())
    }

    /// The current relayed ping (generation 0 when none), then each new one,
    /// from local writes and applied server frames alike. Ends when the host
    /// is dropped.
    pub fn watch_agent_notify(&self) -> BoxStream<'static, NotifyUserEvent> {
        let changes = self.inner.changed_tx.subscribe();
        let weak = Arc::downgrade(&self.inner);
        futures::stream::unfold(
            (changes, weak, None::<NotifyUserEvent>),
            |(mut changes, weak, last)| async move {
                loop {
                    if last.is_some() && changes.changed().await.is_err() {
                        return None;
                    }
                    let inner = weak.upgrade()?;
                    let current = lock(&inner.reg)
                        .agent_notify()
                        .and_then(|value| serde_json::from_value(value).ok())
                        .unwrap_or_else(empty);
                    drop(inner);
                    if last.as_ref() != Some(&current) {
                        return Some((current.clone(), (changes, weak, Some(current))));
                    }
                }
            },
        )
        .boxed()
    }
}

fn empty() -> NotifyUserEvent {
    NotifyUserEvent {
        generation: 0,
        title: String::new(),
        body: String::new(),
        urgency: Default::default(),
        session_id: None,
        source_device_id: None,
        at_ms: 0,
    }
}

//! Agent `notify_user` pings relayed through the registry
//! (`zc::agent_notify`): the platform posts each one as a local notification.

use std::sync::Arc;

use zeron_client as zc;

use super::CoreClient;

/// One ping this device should show.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AgentPing {
    /// Identity of the ping; persist the last one shown and pass it back to
    /// `watch_agent_pings` so a relaunch doesn't ring again.
    pub key: String,
    pub title: String,
    pub body: String,
    /// Play the sound.
    pub high_urgency: bool,
    /// The chat a tap opens.
    pub chat_id: Option<String>,
}

impl From<zc::agent_notify::AgentPing> for AgentPing {
    fn from(p: zc::agent_notify::AgentPing) -> Self {
        Self {
            key: p.key,
            title: p.title,
            body: p.body,
            high_urgency: p.high_urgency,
            chat_id: p.chat_id,
        }
    }
}

/// Receives pings on a client thread.
#[uniffi::export(with_foreign)]
pub trait AgentPingSink: Send + Sync {
    fn on_ping(&self, ping: AgentPing);
}

/// A running ping watch; cancel (or release) it to stop.
#[derive(uniffi::Object)]
pub struct AgentPingWatch(zc::agent_notify::AgentPingWatch);

#[uniffi::export]
impl AgentPingWatch {
    pub fn cancel(&self) {
        self.0.cancel();
    }
}

#[uniffi::export]
impl CoreClient {
    /// Deliver each new relayed ping to `sink`, once; `last_shown_key` is the
    /// key the platform showed last. Stops on cancel or shutdown.
    pub fn watch_agent_pings(
        &self,
        last_shown_key: Option<String>,
        sink: Arc<dyn AgentPingSink>,
    ) -> Arc<AgentPingWatch> {
        let watch = self
            .client
            .watch_agent_pings(last_shown_key, move |ping| sink.on_ping(ping.into()));
        Arc::new(AgentPingWatch(watch))
    }
}

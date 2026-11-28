//! Host-side voice providers. A provider brings up whatever runs the realtime
//! model for a host's orchestrator chat and hands the call a [`VoiceDriver`].
//! Adding one is a [`VoiceProviderId`] variant, a [`VoiceBackend`] here, and
//! a client media endpoint for its transport.
//!
//! [`VoiceDriver`]: super::driver::VoiceDriver
mod codex;
use super::SharedDriver;
use async_trait::async_trait;
use std::sync::Arc;
use tokio::sync::broadcast;
use zeron_proto::ChatConfig;
use zeron_proto::voice::{VoiceEvent, VoiceProviderId, VoiceRejection, remote::Prepare};

/// A provider attached to a chat, ready for one call.
pub(crate) struct Attached {
    pub driver: SharedDriver,
    pub events: broadcast::Receiver<VoiceEvent>,
    /// Holds the chat's run open while a call is live.
    pub activity: Arc<crate::sessions::VoiceActivity>,
}

/// Engine services a provider prepares a call with.
pub(crate) struct VoiceHost<'a> {
    pub registry: &'a crate::registry::HarnessRegistry,
    pub doc_host: &'a crate::doc_host::DocHost,
    pub sessions: &'a crate::sessions::SessionsEngine,
}

#[async_trait]
pub(crate) trait VoiceBackend: Send + Sync {
    /// Whether this provider can run a call in a chat of `config`.
    fn serves(&self, config: &ChatConfig) -> bool;
    /// Bring the provider up for `chat`, which already holds the call's
    /// configuration. A rejection here is shown to the user as-is.
    async fn attach(&self, host: &VoiceHost<'_>, chat: &str) -> Result<Attached, VoiceRejection>;
}

pub(crate) fn backend(provider: VoiceProviderId) -> &'static dyn VoiceBackend {
    match provider {
        VoiceProviderId::Codex => &codex::Codex,
    }
}

/// The provider a client's request runs on, or why none can.
pub(crate) fn resolve(
    request: &Prepare,
) -> Result<(VoiceProviderId, &'static dyn VoiceBackend), VoiceRejection> {
    let provider = request.provider().ok_or(VoiceRejection::WrongHarness)?;
    let backend = backend(provider);
    if !backend.serves(&request.config) {
        return Err(VoiceRejection::WrongHarness);
    }
    Ok((provider, backend))
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeron_proto::voice::remote::AttemptKey;

    fn config(harness: &str) -> ChatConfig {
        serde_json::from_value(serde_json::json!({"harness":harness,"sandbox":"workspace-write"}))
            .unwrap()
    }

    #[test]
    fn requests_resolve_to_a_provider_that_serves_their_chat() {
        let codex = Prepare::new(
            AttemptKey::new(),
            VoiceProviderId::Codex,
            config("codex"),
            None,
        );
        assert_eq!(resolve(&codex).unwrap().0, VoiceProviderId::Codex);
        let grok = Prepare::new(
            AttemptKey::new(),
            VoiceProviderId::Codex,
            config("grok"),
            None,
        );
        assert_eq!(resolve(&grok).err(), Some(VoiceRejection::WrongHarness));
        let unnamed: Prepare = serde_json::from_value(serde_json::json!({
            "attemptKey": AttemptKey::new(), "config": config("grok"),
        }))
        .unwrap();
        assert_eq!(resolve(&unnamed).err(), Some(VoiceRejection::WrongHarness));
    }
}

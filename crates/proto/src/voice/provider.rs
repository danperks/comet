//! Who runs a call. Each provider fixes the harness its orchestrator chat
//! runs on, how audio travels between the client and the provider, and the
//! voice styles a client offers before a host reports its own.
use crate::HarnessId;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum VoiceProviderId {
    /// Codex's realtime model, driven through its app-server thread.
    Codex,
}

/// How a call's audio reaches the provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum VoiceTransport {
    /// The client holds a WebRTC peer with the provider; the host only
    /// relays SDP. Audio never crosses Zeron.
    WebRtc,
}

impl VoiceProviderId {
    pub const ALL: &[Self] = &[Self::Codex];

    /// The harness of the chat a call runs in.
    pub fn harness(self) -> HarnessId {
        match self {
            Self::Codex => HarnessId::Codex,
        }
    }

    /// The provider a call on a chat of `harness` uses when the client does
    /// not name one. Hosts and clients from before providers send only this.
    pub fn for_harness(harness: HarnessId) -> Option<Self> {
        Self::ALL.iter().copied().find(|p| p.harness() == harness)
    }

    pub fn transport(self) -> VoiceTransport {
        match self {
            Self::Codex => VoiceTransport::WebRtc,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
        }
    }

    /// Voice styles to offer before a host reports its own list.
    pub fn default_voices(self) -> &'static [&'static str] {
        match self {
            Self::Codex => &[
                "juniper", "maple", "spruce", "ember", "vale", "breeze", "arbor", "sol", "cove",
            ],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_provider_is_the_default_for_its_own_harness() {
        for provider in VoiceProviderId::ALL {
            assert_eq!(
                VoiceProviderId::for_harness(provider.harness()),
                Some(*provider)
            );
            assert!(!provider.default_voices().is_empty());
        }
        assert_eq!(VoiceProviderId::for_harness(HarnessId::Grok), None);
    }
}

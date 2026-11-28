//! What the engine needs from a live call's provider. The lease, transcript
//! and stage only see this trait; each provider in [`super::providers`]
//! implements it.
use async_trait::async_trait;
use std::sync::Arc;
use tokio::sync::broadcast;
use zeron_proto::voice::remote::Sdp;
use zeron_proto::voice::{VoiceEligibility, VoiceEvent, VoiceRejection};

/// Held by the session that owns the provider and by the call.
#[async_trait]
pub trait VoiceDriver: Send + Sync {
    /// The provider's identity changed under the call (a sign-out, a dead
    /// process): the call must end and a successor must start fresh.
    fn invalidated(&self) -> bool;
    /// Closes the provider's media for `generation` without waiting on I/O.
    fn abort(&self, generation: u64);
    /// Transcripts, playout and close events for every call on this driver.
    fn subscribe(&self) -> broadcast::Receiver<VoiceEvent>;
    /// Whether a client-media call can start now, and the voices it may ask for.
    async fn probe_external(&self) -> Result<VoiceEligibility, VoiceRejection>;
    async fn stop(&self) -> Result<(), VoiceRejection>;
    /// Answer a client's WebRTC offer. Only providers whose transport is
    /// [`zeron_proto::voice::VoiceTransport::WebRtc`] implement it.
    async fn answer_webrtc(
        &self,
        _voice: Option<String>,
        _session_id: String,
        _generation: u64,
        _offer: Sdp,
    ) -> Result<Sdp, VoiceRejection> {
        Err(VoiceRejection::Unsupported)
    }
}

pub type SharedDriver = Arc<dyn VoiceDriver>;

//! Codex voice: the realtime model runs inside the orchestrator chat's Codex
//! app-server thread, so it reaches Zeron's MCP like any Codex turn. The
//! driver is born with that run; attaching a call starts the run idle.
use super::{Attached, VoiceBackend, VoiceHost};
use crate::voice::driver::VoiceDriver;
use async_trait::async_trait;
use tokio::sync::broadcast;
use zeron_harness::codex::realtime::{RealtimeHandle, VoiceCommand};
use zeron_proto::voice::remote::Sdp;
use zeron_proto::voice::{VoiceEligibility, VoiceEvent, VoiceRejection};
use zeron_proto::{ChatConfig, HarnessId};

pub(super) struct Codex;

#[async_trait]
impl VoiceBackend for Codex {
    fn serves(&self, config: &ChatConfig) -> bool {
        config.harness == HarnessId::Codex
    }

    async fn attach(&self, host: &VoiceHost<'_>, chat: &str) -> Result<Attached, VoiceRejection> {
        // Without Codex here a retry can never connect: ask for an install.
        if !host
            .registry
            .resolve(HarnessId::Codex)
            .is_ok_and(|codex| codex.installed())
        {
            return Err(VoiceRejection::NativeRuntimeUnavailable);
        }
        let mut request = host
            .doc_host
            .request_from_chat_row(chat, "")
            .ok_or(VoiceRejection::Unsupported)?;
        if request.cwd.is_empty() {
            request.cwd = "~".into();
        }
        host.sessions
            .start_idle(chat, HarnessId::Codex, request)
            .await
            .map_err(|_| VoiceRejection::Unsupported)?;
        let (driver, events, activity) = host
            .sessions
            .take_voice_bridge(chat)
            .ok_or(VoiceRejection::Unsupported)?;
        Ok(Attached {
            driver,
            events,
            activity,
        })
    }
}

#[async_trait]
impl VoiceDriver for RealtimeHandle {
    fn invalidated(&self) -> bool {
        RealtimeHandle::invalidated(self)
    }
    fn abort(&self, generation: u64) {
        self.abort_voice(generation);
    }
    fn subscribe(&self) -> broadcast::Receiver<VoiceEvent> {
        self.events.subscribe()
    }
    async fn probe_external(&self) -> Result<VoiceEligibility, VoiceRejection> {
        RealtimeHandle::probe_external(self).await
    }
    async fn stop(&self) -> Result<(), VoiceRejection> {
        RealtimeHandle::stop(self).await
    }
    async fn answer_webrtc(
        &self,
        voice: Option<String>,
        session_id: String,
        generation: u64,
        offer: Sdp,
    ) -> Result<Sdp, VoiceRejection> {
        let (reply, answer) = tokio::sync::oneshot::channel();
        self.commands
            .send(VoiceCommand::External {
                voice,
                session_id,
                generation,
                offer,
                reply,
            })
            .await
            .map_err(|_| VoiceRejection::Protocol)?;
        answer.await.map_err(|_| VoiceRejection::Protocol)?
    }
}

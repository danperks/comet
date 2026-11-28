//! Cursor's permanent Opus safety downgrade, enforced on the host.
//!
//! The notice stays in the session doc, so it is the durable source of truth:
//! every dispatch re-derives the lock from the transcript rather than trusting
//! the mutable chat config a stale client could rewrite.

use zeron_doc::{OPUS_SAFETY_FALLBACK_MODEL_ID, SessionMessageEntry, has_opus_safety_filter_lock};
use zeron_proto::RunRequest;

use super::Inner;

/// Apply the downgrade to a run reconstructed from this chat. Returns whether
/// the request was pinned.
pub(super) fn enforce_opus_safety_fallback(
    request: &mut RunRequest,
    entries: &[SessionMessageEntry],
) -> bool {
    if !has_opus_safety_filter_lock(entries) {
        return false;
    }
    request.model = Some(OPUS_SAFETY_FALLBACK_MODEL_ID.to_string());
    true
}

impl Inner {
    /// Mirror the transcript-derived fallback onto the chat row so every
    /// viewport shows the effective model at once. Dispatch still re-checks
    /// the transcript; the mutable row is not the lock.
    pub(super) fn record_opus_safety_fallback(&self, chat_id: &str) {
        let Some(ws) = self.workspace() else { return };
        let Some(mut config) = ws.chat_config(chat_id) else {
            return;
        };
        if config.model.as_deref() == Some(OPUS_SAFETY_FALLBACK_MODEL_ID) {
            return;
        }
        config.model = Some(OPUS_SAFETY_FALLBACK_MODEL_ID.to_string());
        if let Err(err) = ws.set_chat_config(chat_id, &config) {
            tracing::warn!(
                chat = %chat_id,
                error = %err,
                "safety fallback model mirror write failed"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeron_doc::{MessagePart, MessageRole, MessageStatus};
    use zeron_proto::HarnessId;

    #[test]
    fn safety_filter_notice_overrides_a_stale_requested_model() {
        let mut request = RunRequest {
            prompt: "continue".into(),
            harness: Some(HarnessId::Cursor),
            model: Some("claude-opus-5-5".into()),
            reasoning: None,
            model_options: Default::default(),
            cwd: "/tmp".into(),
            sandbox: zeron_proto::SandboxLevel::WorkspaceWrite,
            auto_approve: true,
            resume: None,
            attachments: Vec::new(),
            worktree: None,
            mcp: None,
            env: Default::default(),
            access: Default::default(),
            extra_mcp: Vec::new(),
            zeron_mcp_only: false,
            plan: false,
            code_mode: false,
        };
        let entries = [SessionMessageEntry {
            id: "a1".into(),
            role: MessageRole::Assistant,
            parts: vec![MessagePart::Text {
                id: "t1".into(),
                text: zeron_doc::OPUS_SAFETY_FILTER_NOTICE.into(),
            }],
            created_at: 0,
            device_id: "dev".into(),
            status: Some(MessageStatus::Complete),
            continuation_of: None,
            duration_ms: None,
        }];

        assert!(enforce_opus_safety_fallback(&mut request, &entries));
        assert_eq!(
            request.model.as_deref(),
            Some(OPUS_SAFETY_FALLBACK_MODEL_ID)
        );
        assert!(!enforce_opus_safety_fallback(&mut request, &[]));
    }
}

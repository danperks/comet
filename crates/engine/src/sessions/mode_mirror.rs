//! Mirror a mode the agent switched to on its own onto the chat's config.
//!
//! A run reports `AgentEvent::ModeChanged` when the agent changes mode
//! mid-run (ACP `current_mode_update`: leaving plan mode, say). Writing it
//! into `model_options["mode"]` keeps the composer's Mode chip truthful and
//! makes the next run re-assert the mode the agent is actually in.

use super::Inner;

/// The no-prompts modes the ACP driver picks by itself when the chat names no
/// mode. The agent confirming one of those is not a choice worth pinning: it
/// would turn the chip's "default" into an explicit value nobody picked.
const AUTO_MODES: &[&str] = &[
    "bypassPermissions",
    "bypass_permissions",
    "bypass",
    "yolo",
    "agent-full-access",
    "danger-full-access",
    "full-access",
];

impl Inner {
    pub(super) fn record_agent_mode(&self, chat_id: &str, mode: &str) {
        let Some(workspace) = self.workspace() else {
            return;
        };
        let Some(mut config) = workspace.chat_config(chat_id) else {
            return;
        };
        let current = config.model_options.get("mode").and_then(|v| v.as_str());
        if current == Some(mode) || (current.is_none() && AUTO_MODES.contains(&mode)) {
            return;
        }
        config.model_options.insert(
            "mode".to_owned(),
            serde_json::Value::String(mode.to_owned()),
        );
        if let Err(error) = workspace.set_chat_config(chat_id, &config) {
            tracing::warn!(chat = %chat_id, %error, "mode mirror write failed");
        }
    }
}

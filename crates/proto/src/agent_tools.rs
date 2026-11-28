//! Which of Zeron's agent tools this device hands to the agents it runs.
//!
//! Device-local (`{data_dir}/agent-tools.json`, never the workspace doc): the
//! engine reads it when injecting `zeron mcp` into a run, and the injected
//! server reads it once at start to decide which tool groups to list. A
//! change lands on the next agent session. A server a user runs by hand
//! (`zeron mcp` without the injection marker) ignores it.

use serde::{Deserialize, Serialize};

use crate::HarnessId;

fn default_true() -> bool {
    true
}

/// Missing fields read as their defaults, so a file written before a field
/// existed gets the new field's default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentToolPolicy {
    /// Inject `zeron mcp` into harness runs at all.
    #[serde(default = "default_true")]
    pub inject: bool,
    /// Harnesses that never get it, even with `inject` on.
    #[serde(default)]
    pub disabled_harnesses: Vec<HarnessId>,
    /// `list_chats`, `get_chat`, `read_chat`: find and read this account's
    /// chat history, across devices.
    #[serde(default = "default_true")]
    pub chat_history: bool,
    /// `create_chat(s)`, `send_message(s)`, `wait_for_turn`,
    /// `interrupt_chat`, `respond_to_input`, `archive_chat`: spawn and drive
    /// side chats. On by default: upstream injects its server so a chat's
    /// agent can do exactly this.
    #[serde(default = "default_true")]
    pub chat_control: bool,
    /// `unlock_computer_use`, `computer_screenshot`, `computer_act`,
    /// `computer_apps`, `computer_wait`: listed when on, but every call except
    /// the unlock is refused until the user approves the chat on this device.
    #[serde(default = "default_true")]
    pub computer_use: bool,
}

impl Default for AgentToolPolicy {
    fn default() -> Self {
        Self {
            inject: true,
            disabled_harnesses: Vec::new(),
            chat_history: true,
            chat_control: true,
            computer_use: true,
        }
    }
}

/// `SetAgentToolPolicy` params: omitted fields keep their saved value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AgentToolPolicyPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inject: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled_harnesses: Option<Vec<HarnessId>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_history: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_control: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computer_use: Option<bool>,
}

impl AgentToolPolicy {
    pub fn apply(mut self, patch: AgentToolPolicyPatch) -> Self {
        if let Some(on) = patch.inject {
            self.inject = on;
        }
        if let Some(harnesses) = patch.disabled_harnesses {
            self.disabled_harnesses = harnesses;
        }
        if let Some(on) = patch.chat_history {
            self.chat_history = on;
        }
        if let Some(on) = patch.chat_control {
            self.chat_control = on;
        }
        if let Some(on) = patch.computer_use {
            self.computer_use = on;
        }
        self
    }

    /// Whether runs of `harness` get the server injected.
    pub fn injects(&self, harness: HarnessId) -> bool {
        self.inject && !self.disabled_harnesses.contains(&harness)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_apply_to_missing_fields() {
        let parsed: AgentToolPolicy = serde_json::from_str("{}").unwrap();
        assert_eq!(parsed, AgentToolPolicy::default());
        assert!(parsed.inject && parsed.chat_history && parsed.chat_control);
        assert!(parsed.computer_use);
        assert!(parsed.disabled_harnesses.is_empty());
        let old: AgentToolPolicy = serde_json::from_str(r#"{"chatHistory":false}"#).unwrap();
        assert!(!old.chat_history && old.inject);
    }

    /// A file saved by a build that had a tool group this one dropped still
    /// loads, and the dropped switch is not written back.
    #[test]
    fn a_removed_groups_saved_switch_is_ignored() {
        let saved = r#"{"inject":true,"chatHistory":false,"retiredGroup":false}"#;
        let parsed: AgentToolPolicy = serde_json::from_str(saved).unwrap();
        assert_eq!(
            parsed,
            AgentToolPolicy {
                chat_history: false,
                ..Default::default()
            }
        );
        let written = serde_json::to_value(&parsed).unwrap();
        assert!(written.get("retiredGroup").is_none());
        let patch: AgentToolPolicyPatch =
            serde_json::from_str(r#"{"retiredGroup":false}"#).unwrap();
        assert_eq!(patch, AgentToolPolicyPatch::default());
    }

    #[test]
    fn patch_only_touches_named_fields() {
        let patched = AgentToolPolicy::default().apply(AgentToolPolicyPatch {
            chat_control: Some(false),
            disabled_harnesses: Some(vec![HarnessId::Codex]),
            ..Default::default()
        });
        assert!(!patched.chat_control && patched.chat_history && patched.inject);
        assert_eq!(patched.disabled_harnesses, vec![HarnessId::Codex]);
        assert_eq!(
            patched.clone().apply(AgentToolPolicyPatch::default()),
            patched
        );
    }

    #[test]
    fn injection_honours_the_switch_and_the_harness_list() {
        let mut policy = AgentToolPolicy {
            disabled_harnesses: vec![HarnessId::Cursor],
            ..Default::default()
        };
        assert!(policy.injects(HarnessId::ClaudeCode));
        assert!(!policy.injects(HarnessId::Cursor));
        policy.inject = false;
        assert!(!policy.injects(HarnessId::ClaudeCode));
    }

    #[test]
    fn wire_shape_is_camel_case() {
        assert_eq!(
            serde_json::to_value(AgentToolPolicy::default()).unwrap(),
            serde_json::json!({
                "inject": true,
                "disabledHarnesses": [],
                "chatHistory": true,
                "chatControl": true,
                "computerUse": true,
            })
        );
    }
}

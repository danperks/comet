//! Wire shapes for Zeron's model-blind secure-input tool.
//!
//! The request describes where the host may use one value. The value itself
//! never appears in these types: it travels only in the direct
//! `SubmitSecureInput` RPC and is consumed by the host.

use serde::{Deserialize, Serialize};

pub const MAX_SECURE_INPUT_LABEL_CHARS: usize = 80;
pub const MAX_SECURE_INPUT_PROMPT_CHARS: usize = 600;
pub const MAX_SECURE_INPUT_COMMAND_CHARS: usize = 16 * 1024;
pub const MAX_SECURE_INPUT_BYTES: usize = 64 * 1024;
const MAX_ENV_FILE_CHARS: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecureInputRequest {
    /// Filled by the MCP bridge. It is absent from the agent-facing schema.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub chat_id: String,
    /// Short heading shown on the trusted input surface.
    pub label: String,
    /// Why the value is needed, in the agent's words.
    pub prompt: String,
    /// Environment variable used by both destinations.
    pub env_var: String,
    /// Optional dotenv file, resolved inside the chat workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_file: Option<String>,
    /// Optional shell command run with `env_var` injected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

impl SecureInputRequest {
    /// Validate and normalize model-controlled metadata. Never accepts the
    /// secret, so errors are safe to return to the model.
    pub fn normalize(mut self) -> Result<Self, String> {
        self.label = self.label.trim().to_owned();
        self.prompt = self.prompt.trim().to_owned();
        self.env_var = self.env_var.trim().to_owned();
        self.env_file = self
            .env_file
            .take()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        self.command = self
            .command
            .take()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());

        if self.label.is_empty() {
            return Err("label is required".into());
        }
        if self.label.chars().count() > MAX_SECURE_INPUT_LABEL_CHARS {
            return Err(format!(
                "label must not exceed {MAX_SECURE_INPUT_LABEL_CHARS} characters"
            ));
        }
        if self.prompt.is_empty() {
            return Err("prompt is required".into());
        }
        if self.prompt.chars().count() > MAX_SECURE_INPUT_PROMPT_CHARS {
            return Err(format!(
                "prompt must not exceed {MAX_SECURE_INPUT_PROMPT_CHARS} characters"
            ));
        }
        if !valid_env_var(&self.env_var) {
            return Err(
                "envVar must start with A-Z, a-z, or _ and contain only letters, digits, and _"
                    .into(),
            );
        }
        if self.env_file.is_none() && self.command.is_none() {
            return Err("envFile or command is required".into());
        }
        if self
            .env_file
            .as_ref()
            .is_some_and(|path| path.contains('\0'))
        {
            return Err("envFile contains an invalid NUL character".into());
        }
        if self
            .env_file
            .as_ref()
            .is_some_and(|path| path.chars().count() > MAX_ENV_FILE_CHARS)
        {
            return Err(format!(
                "envFile must not exceed {MAX_ENV_FILE_CHARS} characters"
            ));
        }
        if self
            .command
            .as_ref()
            .is_some_and(|command| command.contains('\0'))
        {
            return Err("command contains an invalid NUL character".into());
        }
        if self
            .command
            .as_ref()
            .is_some_and(|command| command.chars().count() > MAX_SECURE_INPUT_COMMAND_CHARS)
        {
            return Err(format!(
                "command must not exceed {MAX_SECURE_INPUT_COMMAND_CHARS} characters"
            ));
        }
        Ok(self)
    }

    /// Human-readable, secret-free statement of the exact effects the host
    /// will perform. This is synced so every trusted client can render it.
    pub fn action_summary(&self) -> String {
        let mut actions = Vec::new();
        if let Some(path) = &self.env_file {
            actions.push(format!("write {} to {path}", self.env_var));
        }
        if let Some(command) = &self.command {
            actions.push(format!(
                "run `{command}` with {} in its environment (command output will be withheld)",
                self.env_var
            ));
        }
        actions.join(", then ")
    }
}

/// A request waiting on the user, as the trusted UI renders it. Metadata only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecureInputPrompt {
    pub request_id: String,
    pub chat_id: String,
    pub label: String,
    pub prompt: String,
    pub env_var: String,
    /// [`SecureInputRequest::action_summary`]: what the host will do with it.
    pub actions: String,
    pub requested_at_ms: i64,
}

impl SecureInputPrompt {
    pub fn new(request_id: String, request: &SecureInputRequest, requested_at_ms: i64) -> Self {
        Self {
            request_id,
            chat_id: request.chat_id.clone(),
            label: request.label.clone(),
            prompt: request.prompt.clone(),
            env_var: request.env_var.clone(),
            actions: request.action_summary(),
            requested_at_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecureCommandResult {
    pub exit_code: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecureInputResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<SecureCommandResult>,
}

fn valid_env_var(value: &str) -> bool {
    let mut chars = value.chars();
    chars
        .next()
        .is_some_and(|ch| ch == '_' || ch.is_ascii_alphabetic())
        && chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> SecureInputRequest {
        SecureInputRequest {
            chat_id: String::new(),
            label: "  GitHub token ".into(),
            prompt: " Authenticate the release. ".into(),
            env_var: " GITHUB_TOKEN ".into(),
            env_file: Some(" .env ".into()),
            command: None,
        }
    }

    #[test]
    fn request_normalizes_without_gaining_a_value_field() {
        let request = request().normalize().unwrap();
        assert_eq!(request.label, "GitHub token");
        assert_eq!(request.env_var, "GITHUB_TOKEN");
        assert_eq!(request.env_file.as_deref(), Some(".env"));
        let json = serde_json::to_value(request).unwrap();
        assert!(json.get("secret").is_none());
        assert!(json.get("value").is_none());
    }

    #[test]
    fn request_requires_a_safe_destination() {
        let mut missing = request();
        missing.env_file = None;
        assert!(missing.normalize().is_err());

        let mut bad_name = request();
        bad_name.env_var = "GITHUB-TOKEN".into();
        assert!(bad_name.normalize().is_err());
    }
}

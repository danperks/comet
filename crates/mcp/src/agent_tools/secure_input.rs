//! `secure_input`: ask the user for a credential without ever seeing it.
//!
//! Only metadata passes through here (label, why, where it goes). The value
//! travels from the user's masked field straight to the chat's host engine
//! over `SubmitSecureInput`; this call blocks until the host has used it and
//! returns what it did.

use serde_json::{Value, json};
use zeron_proto::secure_input::SecureInputRequest;
use zeron_rpc::methods;

use crate::tools::{ToolDef, Tools};

pub const NAME: &str = "secure_input";

pub fn def() -> ToolDef {
    ToolDef {
        name: NAME,
        description: "Ask the user for a secret without ever receiving its value. Use this instead of asking for API keys, tokens, passwords, signing material, or other credentials in chat. Zeron shows the user a private masked field, sends the value directly to this chat's host, and tells you only what was done. You may write it as ENV_VAR in one dotenv file inside this chat's folder, run one shell command with ENV_VAR in its environment, or both. Command stdout and stderr are withheld completely; only the exit status comes back. Never run a later command that prints ENV_VAR and never read the dotenv file back: that would defeat the privacy boundary. Zeron keeps nothing after this call except the dotenv file you asked for. The call waits for the user (up to 30 minutes) and fails if they decline or your turn ends.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "label": {
                    "type": "string",
                    "description": "Short credential name shown to the user, e.g. \"GitHub token\"."
                },
                "prompt": {
                    "type": "string",
                    "description": "Why the credential is needed. Do not ask the user to paste it in chat."
                },
                "envVar": {
                    "type": "string",
                    "description": "Environment variable name used for the dotenv entry and/or the command."
                },
                "envFile": {
                    "type": "string",
                    "description": "Optional dotenv path inside this chat's folder, e.g. \".env.local\". An existing ENV_VAR line is replaced, else one is appended."
                },
                "command": {
                    "type": "string",
                    "description": "Optional foreground shell command run from this chat's folder with ENV_VAR already set. Prefer a command that reads the variable from its environment; do not background work, interpolate the value into arguments, echo it, or print it."
                }
            },
            "required": ["label", "prompt", "envVar"],
            "anyOf": [
                { "required": ["envFile"] },
                { "required": ["command"] }
            ],
            "additionalProperties": false
        }),
    }
}

/// The engine's `SecureInput` params, validated locally, for `chat_id`.
pub fn params(args: Value, chat_id: &str) -> Result<Value, String> {
    let mut request: SecureInputRequest =
        serde_json::from_value(args).map_err(|e| e.to_string())?;
    request.chat_id = chat_id.to_owned();
    let request = request.normalize()?;
    serde_json::to_value(&request).map_err(|e| e.to_string())
}

pub async fn call(tools: &Tools, args: Value) -> Result<Value, String> {
    let chat_id = tools.zeron.origin().chat_id.as_deref().ok_or(
        "secure_input needs the chat it runs in (ZERON_CHAT_ID), which only a server Zeron starts for a chat has",
    )?;
    let params = params(args, chat_id)?;
    let result = tools
        .zeron
        .call(methods::SECURE_INPUT, params)
        .await
        .map_err(|e| e.to_string())?;
    Ok(json!({
        "provided": true,
        "envFile": result.get("envFile").cloned().unwrap_or(Value::Null),
        "command": result.get("command").cloned().unwrap_or(Value::Null),
        "note": "The value was used as requested and is not shown to you. Do not print it or read the dotenv file back.",
    }))
}

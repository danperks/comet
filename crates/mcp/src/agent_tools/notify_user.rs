//! `notify_user`: a sparse attention ping to the user's desktop (and their
//! other devices), for the moments that cannot wait in the transcript.

use serde_json::{Value, json};
use zeron_proto::notify_user::validate_notify_user;
use zeron_rpc::methods;

use crate::tools::{ToolDef, Tools};

pub const NAME: &str = "notify_user";

pub fn def() -> ToolDef {
    ToolDef {
        name: NAME,
        description: "Send the user a desktop notification when they need to look NOW. Use it when the user asked to be notified, when an unexpected blocker stops progress (no VPN, missing credentials, permission denied, machine offline), or when a human decision cannot wait in the transcript. Use sparingly: never for every finished step or run, and not for routine questions the user can answer later in the chat. Keep title and body short (banners truncate) and never put secrets in them. Clicking the banner opens this chat. Identical pings within 30 seconds are dropped.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "title": {
                    "type": "string",
                    "description": "Short notification title (about 80 characters)."
                },
                "body": {
                    "type": "string",
                    "description": "Short notification body (about 240 characters). Alias: message."
                },
                "message": {
                    "type": "string",
                    "description": "Alias for body."
                },
                "urgency": {
                    "type": "string",
                    "enum": ["normal", "high"],
                    "description": "normal (default) or high (also plays a sound)."
                },
                "chatId": {
                    "type": "string",
                    "description": "Chat to open when the banner is clicked. Defaults to this chat."
                }
            },
            "required": ["title", "body"]
        }),
    }
}

/// The engine's `NotifyUser` params: validated locally so a bad call never
/// leaves this process, defaulting the chat to the caller's own.
pub fn params(args: &Value, origin_chat: Option<&str>) -> Result<Value, String> {
    let str_arg = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| args.get(*key).and_then(Value::as_str))
    };
    let title = str_arg(&["title"]).ok_or("title is required")?;
    let body = str_arg(&["body", "message"]).ok_or("body is required")?;
    let urgency = str_arg(&["urgency"]);
    let chat = str_arg(&["chatId", "chat_id", "sessionId", "session_id"]).or(origin_chat);
    let (title, body, urgency, chat) = validate_notify_user(title, body, urgency, chat)?;
    let mut params = json!({ "title": title, "body": body, "urgency": urgency.as_str() });
    if let Some(chat) = chat {
        params["sessionId"] = json!(chat);
    }
    Ok(params)
}

pub async fn call(tools: &Tools, args: Value) -> Result<Value, String> {
    let params = params(&args, tools.zeron.origin().chat_id.as_deref())?;
    let result = tools
        .zeron
        .call(methods::NOTIFY_USER, params)
        .await
        .map_err(|e| e.to_string())?;
    let debounced = result.get("debounced").and_then(Value::as_bool) == Some(true);
    Ok(json!({
        "sent": !debounced,
        "debounced": debounced,
        "host": result.get("host").cloned().unwrap_or(Value::Null),
        "relay": result.get("relay").cloned().unwrap_or(Value::Null),
    }))
}

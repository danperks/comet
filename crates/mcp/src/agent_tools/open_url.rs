//! `open_url`: open a web page for the user on the device running this chat.

use serde_json::{Value, json};
use zeron_proto::open_url::{OpenUrlTarget, validate_http_url};
use zeron_rpc::methods;

use crate::tools::{ToolDef, Tools};

pub const NAME: &str = "open_url";

pub fn def() -> ToolDef {
    ToolDef {
        name: NAME,
        description: "Open a web URL for the user in Zeron on the device running this chat. target \"internal\" shows it in Zeron's in-app browser panel, \"external\" in the system browser; omit target to follow the user's \"Open links in Zeron\" setting.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "url": {
                    "type": "string",
                    "description": "http or https URL. javascript:, file:, data: and other schemes are rejected."
                },
                "target": {
                    "type": "string",
                    "enum": ["internal", "external"],
                    "description": "internal = Zeron's in-app browser, external = system browser. Omit to use the user's setting."
                },
                "where": {
                    "type": "string",
                    "enum": ["internal", "external"],
                    "description": "Alias for target."
                }
            },
            "required": ["url"]
        }),
    }
}

/// `(url, target)`; `target: None` defers to the user's setting.
pub fn parse_args(args: &Value) -> Result<(String, Option<OpenUrlTarget>), String> {
    let url = args
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| "url is required".to_string())?;
    let url = validate_http_url(url)?;
    let target =
        match args
            .get("target")
            .or_else(|| args.get("where"))
            .and_then(Value::as_str)
        {
            None => None,
            Some(raw) => Some(OpenUrlTarget::parse(raw).ok_or_else(|| {
                format!("target must be \"internal\" or \"external\", got {raw:?}")
            })?),
        };
    Ok((url, target))
}

pub async fn call(tools: &Tools, args: Value) -> Result<Value, String> {
    let (url, target) = parse_args(&args)?;
    let mut params = json!({ "url": url });
    if let Some(target) = target {
        params["target"] = json!(target.as_str());
    }
    if let Some(chat_id) = &tools.zeron.origin().chat_id {
        params["chatId"] = json!(chat_id);
    }
    let event = tools
        .zeron
        .call(methods::OPEN_URL, params)
        .await
        .map_err(|e| e.to_string())?;
    Ok(json!({
        "opened": event.get("url").cloned().unwrap_or(Value::Null),
        "target": event.get("target").cloned().unwrap_or(json!("user default")),
    }))
}

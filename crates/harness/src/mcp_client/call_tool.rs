//! One-shot `tools/call` against a configured server: `initialize`,
//! `notifications/initialized`, then the call. A round trip more than a pooled
//! client would spend, but it keeps callers stateless and speaks to servers
//! exactly the way the probe does. Callers are expected to cache results.

use serde_json::{Value, json};
use tokio::time::timeout;

use zeron_proto::mcp::{McpConnectionKind, McpServerPublic, McpServerSecrets};

use super::{
    McpProbeError, child_pipes, initialize_request, initialized_notification, post_rpc, read_reply,
    resolved_headers, rpc_result, spawn_stdio, write_line,
};

const CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(12);

/// Call `tool` and return its `tools/call` result. A tool that answers with
/// `isError` is an `Err` carrying what it said.
pub async fn call_tool(
    server: &McpServerPublic,
    secrets: &McpServerSecrets,
    tool: &str,
    arguments: Value,
) -> Result<Value, McpProbeError> {
    match server.kind {
        McpConnectionKind::Local => call_stdio(server, secrets, tool, arguments).await,
        McpConnectionKind::Network | McpConnectionKind::Oauth => {
            call_http(server, secrets, tool, arguments).await
        }
    }
}

async fn call_stdio(
    server: &McpServerPublic,
    secrets: &McpServerSecrets,
    tool: &str,
    arguments: Value,
) -> Result<Value, McpProbeError> {
    let command = server
        .command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| McpProbeError::Failed("command is required".into()))?;
    let mut child = spawn_stdio(server, secrets, command)?;
    let (mut stdin, mut reader) = child_pipes(&mut child)?;

    let result = timeout(CALL_TIMEOUT, async {
        write_line(&mut stdin, &initialize_request(1)).await?;
        rpc_result(&read_reply(&mut reader, 1, "initialize").await?)?;
        let _ = write_line(&mut stdin, &initialized_notification()).await;
        write_line(&mut stdin, &tools_call_request(2, tool, arguments)).await?;
        tool_call_result(&read_reply(&mut reader, 2, "tools/call").await?)
    })
    .await;

    drop(stdin);
    crate::shutdown_child(&mut child, std::time::Duration::from_millis(500)).await;

    match result {
        Ok(outcome) => outcome,
        Err(_) => Err(McpProbeError::Failed(format!(
            "{command} did not answer {tool} within {}s",
            CALL_TIMEOUT.as_secs()
        ))),
    }
}

async fn call_http(
    server: &McpServerPublic,
    secrets: &McpServerSecrets,
    tool: &str,
    arguments: Value,
) -> Result<Value, McpProbeError> {
    let url = server
        .url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| McpProbeError::Failed("url is required".into()))?;
    let client = reqwest::Client::builder()
        .timeout(CALL_TIMEOUT)
        .build()
        .map_err(|e| McpProbeError::Failed(e.to_string()))?;
    let mut headers = resolved_headers(secrets);
    let (init, session) = post_rpc(&client, url, &headers, initialize_request(1)).await?;
    rpc_result(&init)?;
    // Servers that keep per-session state hand out an id on initialize and
    // reject later requests that omit it.
    if let Some(session) = session {
        headers.push(("mcp-session-id".into(), session));
    }
    let _ = post_rpc(&client, url, &headers, initialized_notification()).await;
    let (called, _) = post_rpc(
        &client,
        url,
        &headers,
        tools_call_request(2, tool, arguments),
    )
    .await?;
    tool_call_result(&called)
}

fn tools_call_request(id: u64, tool: &str, arguments: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": { "name": tool, "arguments": arguments }
    })
}

fn tool_call_result(message: &Value) -> Result<Value, McpProbeError> {
    let result = rpc_result(message)?;
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        let detail = tool_result_text(&result);
        return Err(McpProbeError::Failed(if detail.trim().is_empty() {
            "tool reported an error".into()
        } else {
            detail.chars().take(240).collect()
        }));
    }
    Ok(result)
}

/// The text blocks of a `tools/call` result, joined by newlines. Images and
/// resources are skipped.
pub fn tool_result_text(result: &Value) -> String {
    let Some(content) = result.get("content").and_then(Value::as_array) else {
        return String::new();
    };
    content
        .iter()
        .filter(|block| {
            block
                .get("type")
                .and_then(Value::as_str)
                .is_none_or(|t| t == "text")
        })
        .filter_map(|block| block.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_errors_carry_what_the_tool_said() {
        let failed = json!({ "result": {
            "isError": true,
            "content": [{ "type": "text", "text": "channel_not_found" }]
        }});
        match tool_call_result(&failed) {
            Err(McpProbeError::Failed(message)) => assert_eq!(message, "channel_not_found"),
            other => panic!("expected a tool error, got {other:?}"),
        }
        let ok = json!({ "result": { "content": [] } });
        assert!(tool_call_result(&ok).is_ok());
    }

    #[test]
    fn result_text_joins_text_blocks_only() {
        let result = json!({ "content": [
            { "type": "text", "text": "one" },
            { "type": "image", "data": "…" },
            { "text": "two" }
        ]});
        assert_eq!(tool_result_text(&result), "one\ntwo");
        assert_eq!(tool_result_text(&json!({})), "");
    }
}

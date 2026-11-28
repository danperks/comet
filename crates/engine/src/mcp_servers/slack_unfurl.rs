//! Preview a Slack permalink by borrowing a configured Slack MCP server.
//!
//! Slack's own pages are auth-walled, so an anonymous fetch only ever reads a
//! sign-in page (see [`zeron_proto::slack_link`]). A connected Slack MCP
//! server already holds a credential the user granted, so this reads the
//! linked message through it: read-only, one read-thread tool call plus, when
//! that did not name the channel, one channel read (cached per channel). The
//! engine (never the link) picks the server and the tools.
//!
//! Slack MCP servers are third party and agree on very little: tool names
//! differ, argument names differ, and results come back as prose, as JSON, or
//! as `structuredContent`. Everything here is therefore best-effort and
//! degrades to "no preview" rather than guessing: the chip's compact-URL
//! fallback is honest, a wrong title is not.

use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::time::timeout;
use zeron_proto::slack_link::{
    SLACK_THREAD_TOOLS, SlackLinkPreview, SlackLinkRef, parse_slack_permalink,
};
use zeron_proto::{McpServerStatus, McpServerView, McpTransport};

use super::McpServers;

const CALL_TIMEOUT: Duration = Duration::from_secs(12);
const INIT_PROTOCOL: &str = "2025-03-26";

/// Longest preview text worth carrying over RPC. The chip clips far shorter;
/// this only stops a whole thread from riding along.
const TEXT_MAX_CHARS: usize = 200;

/// Reads channel history. Slack's own MCP server heads every result with
/// `Channel: #name (C…)`, even an empty one, so it also names the channel when
/// the thread read does not.
const CHANNEL_TOOL: &str = "slack_read_channel";

/// Channel names already read, by server and channel id. Names rarely change
/// and several threads often share a channel.
static CHANNEL_NAMES: Mutex<BTreeMap<(String, String), String>> = Mutex::new(BTreeMap::new());

/// Advertised tool names cached per server id after one `tools/list` probe.
static SERVER_TOOLS: Mutex<BTreeMap<String, Vec<String>>> = Mutex::new(BTreeMap::new());

impl McpServers {
    /// Preview a Slack permalink through an enabled Slack MCP server. `Err`
    /// whenever no preview can be produced; the caller shows the plain URL.
    pub async fn unfurl_slack_link(&self, url: &str) -> Result<SlackLinkPreview, String> {
        let link = parse_slack_permalink(url).ok_or("not a Slack message link")?;
        let (server, tool_names, tool) = self
            .slack_thread_tool()
            .await
            .ok_or("no enabled MCP server reads Slack threads")?;

        let arguments = thread_tool_arguments(tool, &link);
        let read = self
            .call_slack_tool(&server, tool, arguments)
            .await
            .and_then(|result| {
                preview_from_result(&result).ok_or_else(|| {
                    format!(
                        "{} returned nothing to preview for {tool}",
                        server.name.trim()
                    )
                })
            });

        let mut preview = match read {
            Ok(preview) => preview,
            Err(err) if tool != CHANNEL_TOOL && advertises(&tool_names, CHANNEL_TOOL) => {
                tracing::debug!(error = %err, "Slack thread read failed; trying the channel");
                SlackLinkPreview::default()
            }
            Err(err) => return Err(err),
        };
        if preview.channel.is_none() {
            preview.channel = self
                .channel_name(&server, &tool_names, &link, tool)
                .await;
        }
        if preview.is_useful() {
            Ok(preview)
        } else {
            Err(format!(
                "{} returned nothing to preview for {tool}",
                server.name.trim()
            ))
        }
    }

    /// An enabled server that advertises a read-thread tool, with its cached
    /// tool names and the tool to call. Cached tool names answer this without
    /// touching the network; a Slack-looking server whose names were never
    /// cached is probed once (which caches them), so other servers are never
    /// handshaken for this.
    async fn slack_thread_tool(&self) -> Option<(McpServerView, Vec<String>, &'static str)> {
        let enabled: Vec<McpServerView> = self
            .snapshot()
            .servers
            .into_iter()
            .filter(|server| server.enabled && server.status == McpServerStatus::Connected)
            .collect();

        {
            let cache = SERVER_TOOLS
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for server in &enabled {
                if let Some(names) = cache.get(&server.id)
                    && let Some(tool) = thread_tool_for(names)
                {
                    return Some((server.clone(), names.clone(), tool));
                }
            }
        }

        for server in enabled.into_iter().filter(|server| {
            server.preset.as_deref() == Some("slack")
                || looks_like_slack_server(&server.name, server.url.as_deref())
        }) {
            let Ok(names) = self.probe_tool_names(&server).await else {
                continue;
            };
            SERVER_TOOLS
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(server.id.clone(), names.clone());
            if let Some(tool) = thread_tool_for(&names) {
                return Some((server, names, tool));
            }
        }
        None
    }

    /// The linked channel's name, through [`CHANNEL_TOOL`] when the server has
    /// it. `thread_tool` is what was already called: when that was the channel
    /// read, a second identical call would learn nothing.
    async fn channel_name(
        &self,
        server: &McpServerView,
        tool_names: &[String],
        link: &SlackLinkRef,
        thread_tool: &str,
    ) -> Option<String> {
        let key = (server.id.clone(), link.channel_id.clone());
        if let Some(name) = CHANNEL_NAMES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
        {
            return Some(name.clone());
        }
        if thread_tool == CHANNEL_TOOL || !advertises(tool_names, CHANNEL_TOOL) {
            return None;
        }
        let result = self
            .call_slack_tool(server, CHANNEL_TOOL, thread_tool_arguments(CHANNEL_TOOL, link))
            .await
            .inspect_err(|err| tracing::debug!(error = %err, "Slack channel name unavailable"))
            .ok()?;
        let name = preview_from_result(&result)?.channel?;
        CHANNEL_NAMES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key, name.clone());
        Some(name)
    }

    async fn probe_tool_names(&self, server: &McpServerView) -> Result<Vec<String>, String> {
        match server.transport {
            McpTransport::Stdio => {
                let record = self
                    .local_store
                    .get(&server.id)
                    .ok_or_else(|| "stdio MCP server not found".to_owned())?;
                stdio_list_tools(&record).await
            }
            McpTransport::Http | McpTransport::Sse => {
                let upstream = self.resolve_upstream(&server.id, false).await?;
                match http_list_tools(&self.http, &upstream.url, &upstream.headers).await {
                    Ok(names) => Ok(names),
                    Err(HttpCallError::Unauthorized(_)) if upstream.is_oauth => {
                        let refreshed = self.resolve_upstream(&server.id, true).await?;
                        http_list_tools(&self.http, &refreshed.url, &refreshed.headers)
                            .await
                            .map_err(HttpCallError::into_message)
                    }
                    Err(err) => Err(err.into_message()),
                }
            }
        }
    }

    async fn call_slack_tool(
        &self,
        server: &McpServerView,
        tool: &str,
        arguments: Value,
    ) -> Result<Value, String> {
        match server.transport {
            McpTransport::Stdio => {
                let record = self
                    .local_store
                    .get(&server.id)
                    .ok_or_else(|| "stdio MCP server not found".to_owned())?;
                stdio_call_tool(&record, tool, arguments).await
            }
            McpTransport::Http | McpTransport::Sse => {
                let upstream = self.resolve_upstream(&server.id, false).await?;
                match http_call_tool(
                    &self.http,
                    &upstream.url,
                    &upstream.headers,
                    tool,
                    arguments.clone(),
                )
                .await
                {
                    Ok(value) => Ok(value),
                    Err(HttpCallError::Unauthorized(_)) if upstream.is_oauth => {
                        let refreshed = self.resolve_upstream(&server.id, true).await?;
                        http_call_tool(
                            &self.http,
                            &refreshed.url,
                            &refreshed.headers,
                            tool,
                            arguments,
                        )
                        .await
                        .map_err(HttpCallError::into_message)
                    }
                    Err(err) => Err(err.into_message()),
                }
            }
        }
    }
}

enum HttpCallError {
    Unauthorized(String),
    Failed(String),
}

impl HttpCallError {
    fn into_message(self) -> String {
        match self {
            Self::Unauthorized(msg) | Self::Failed(msg) => msg,
        }
    }
}

async fn http_list_tools(
    client: &reqwest::Client,
    url: &str,
    headers: &BTreeMap<String, String>,
) -> Result<Vec<String>, HttpCallError> {
    let (init, session) = post_rpc(client, url, headers, initialize_request(1)).await?;
    rpc_result(&init).map_err(HttpCallError::Failed)?;
    let mut next_headers = headers.clone();
    if let Some(session) = session {
        next_headers.insert("mcp-session-id".into(), session);
    }
    let _ = post_rpc(client, url, &next_headers, initialized_notification()).await;
    let (listed, _) = post_rpc(client, url, &next_headers, tools_list_request(2)).await?;
    let result = rpc_result(&listed).map_err(HttpCallError::Failed)?;
    Ok(extract_tool_names(&result))
}

async fn http_call_tool(
    client: &reqwest::Client,
    url: &str,
    headers: &BTreeMap<String, String>,
    tool: &str,
    arguments: Value,
) -> Result<Value, HttpCallError> {
    let (init, session) = post_rpc(client, url, headers, initialize_request(1)).await?;
    rpc_result(&init).map_err(HttpCallError::Failed)?;
    let mut next_headers = headers.clone();
    if let Some(session) = session {
        next_headers.insert("mcp-session-id".into(), session);
    }
    let _ = post_rpc(client, url, &next_headers, initialized_notification()).await;
    let (called, _) = post_rpc(
        client,
        url,
        &next_headers,
        tools_call_request(2, tool, arguments),
    )
    .await?;
    tool_call_result(&called).map_err(HttpCallError::Failed)
}

async fn post_rpc(
    client: &reqwest::Client,
    url: &str,
    headers: &BTreeMap<String, String>,
    body: Value,
) -> Result<(Value, Option<String>), HttpCallError> {
    let mut req = client
        .post(url)
        .timeout(CALL_TIMEOUT)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", INIT_PROTOCOL)
        .json(&body);
    for (k, v) in headers {
        req = req.header(k.as_str(), v.as_str());
    }
    let res = req
        .send()
        .await
        .map_err(|e| HttpCallError::Failed(format!("request failed: {e}")))?;
    let status = res.status();
    let session = res
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let text = res
        .text()
        .await
        .map_err(|e| HttpCallError::Failed(format!("read failed: {e}")))?;
    if status.as_u16() == 401 || status.as_u16() == 403 {
        return Err(HttpCallError::Unauthorized(format!("HTTP {status}")));
    }
    if !status.is_success() {
        return Err(HttpCallError::Failed(format!(
            "HTTP {status}: {}",
            text.chars().take(240).collect::<String>()
        )));
    }
    if text.trim().is_empty() {
        return Ok((Value::Null, session));
    }
    parse_rpc_body(&text)
        .map(|value| (value, session))
        .map_err(HttpCallError::Failed)
}

fn parse_rpc_body(text: &str) -> Result<Value, String> {
    let trimmed = text.trim();
    if trimmed.starts_with("event:") || trimmed.starts_with("data:") {
        for line in trimmed.lines() {
            if let Some(rest) = line.strip_prefix("data:") {
                let data = rest.trim();
                if data.starts_with('{') {
                    return serde_json::from_str(data).map_err(|e| format!("bad SSE JSON: {e}"));
                }
            }
        }
        return Err("SSE reply had no JSON data line".into());
    }
    serde_json::from_str(trimmed).map_err(|e| format!("bad JSON: {e}"))
}

async fn stdio_list_tools(record: &super::local_store::LocalMcpServer) -> Result<Vec<String>, String> {
    let (mut child, mut stdin, mut reader) = spawn_stdio(record)?;
    let result = timeout(CALL_TIMEOUT, async {
        write_line(&mut stdin, &initialize_request(1)).await?;
        rpc_result(&read_reply(&mut reader, 1, "initialize").await?)?;
        let _ = write_line(&mut stdin, &initialized_notification()).await;
        write_line(&mut stdin, &tools_list_request(2)).await?;
        let listed = read_reply(&mut reader, 2, "tools/list").await?;
        Ok(extract_tool_names(&rpc_result(&listed)?))
    })
    .await;
    drop(stdin);
    let _ = child.kill().await;
    match result {
        Ok(outcome) => outcome,
        Err(_) => Err("stdio MCP server timed out listing tools".into()),
    }
}

async fn stdio_call_tool(
    record: &super::local_store::LocalMcpServer,
    tool: &str,
    arguments: Value,
) -> Result<Value, String> {
    let (mut child, mut stdin, mut reader) = spawn_stdio(record)?;
    let result = timeout(CALL_TIMEOUT, async {
        write_line(&mut stdin, &initialize_request(1)).await?;
        rpc_result(&read_reply(&mut reader, 1, "initialize").await?)?;
        let _ = write_line(&mut stdin, &initialized_notification()).await;
        write_line(&mut stdin, &tools_call_request(2, tool, arguments)).await?;
        tool_call_result(&read_reply(&mut reader, 2, "tools/call").await?)
    })
    .await;
    drop(stdin);
    let _ = child.kill().await;
    match result {
        Ok(outcome) => outcome,
        Err(_) => Err(format!("stdio MCP server timed out calling {tool}")),
    }
}

fn spawn_stdio(
    record: &super::local_store::LocalMcpServer,
) -> Result<
    (
        tokio::process::Child,
        tokio::process::ChildStdin,
        BufReader<tokio::process::ChildStdout>,
    ),
    String,
> {
    let command = record
        .command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "command is required".to_owned())?;
    let mut cmd = tokio::process::Command::new(command);
    cmd.args(&record.args)
        .envs(&record.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to start {command}: {e}"))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "child stdin missing".to_owned())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "child stdout missing".to_owned())?;
    Ok((child, stdin, BufReader::new(stdout)))
}

async fn write_line<W: AsyncWrite + Unpin>(writer: &mut W, message: &Value) -> Result<(), String> {
    let mut line = message.to_string();
    line.push('\n');
    writer
        .write_all(line.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    writer.flush().await.map_err(|e| e.to_string())
}

async fn read_reply<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    id: u64,
    what: &str,
) -> Result<Value, String> {
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .await
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err(format!("server closed before {what}"));
        }
        let Ok(message) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        if message.get("id").and_then(Value::as_u64) == Some(id) {
            return Ok(message);
        }
    }
}

fn initialize_request(id: u64) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "initialize",
        "params": {
            "protocolVersion": INIT_PROTOCOL,
            "capabilities": {},
            "clientInfo": { "name": "zeron", "version": env!("CARGO_PKG_VERSION") }
        }
    })
}

fn initialized_notification() -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    })
}

fn tools_list_request(id: u64) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/list",
        "params": {}
    })
}

fn tools_call_request(id: u64, tool: &str, arguments: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": { "name": tool, "arguments": arguments }
    })
}

fn rpc_result(message: &Value) -> Result<Value, String> {
    if let Some(err) = message.get("error") {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("MCP error");
        return Err(msg.to_owned());
    }
    message
        .get("result")
        .cloned()
        .ok_or_else(|| "MCP reply missing result".to_owned())
}

fn extract_tool_names(result: &Value) -> Vec<String> {
    result
        .get("tools")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("name").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn tool_call_result(message: &Value) -> Result<Value, String> {
    let result = rpc_result(message)?;
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        let detail = tool_result_text(&result);
        return Err(if detail.trim().is_empty() {
            "tool reported an error".into()
        } else {
            detail
        });
    }
    Ok(result)
}

fn tool_result_text(result: &Value) -> String {
    result
        .get("content")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

fn advertises(tool_names: &[String], tool: &str) -> bool {
    tool_names.iter().any(|name| name == tool)
}

/// The read-thread tool this server advertises, preferring the most specific.
fn thread_tool_for(tool_names: &[String]) -> Option<&'static str> {
    SLACK_THREAD_TOOLS
        .into_iter()
        .find(|candidate| tool_names.iter().any(|name| name == candidate))
}

/// Whether a server is worth probing for Slack capability when its tool names
/// have never been cached. Keeps a pasted link from handshaking every
/// configured server.
fn looks_like_slack_server(name: &str, url: Option<&str>) -> bool {
    let haystack = format!("{name} {}", url.unwrap_or_default()).to_ascii_lowercase();
    haystack.contains("slack")
}

/// Arguments for `tool`, in that tool's own naming.
fn thread_tool_arguments(tool: &str, link: &SlackLinkRef) -> Value {
    let ts = link.lookup_ts();
    match tool {
        // Timestamp-bounded single-message read: the parent is both ends of the
        // range, so this returns one message rather than recent channel traffic.
        "slack_read_channel" => json!({
            "channel_id": link.channel_id,
            "oldest": ts,
            "latest": ts,
            "inclusive": true,
            "limit": 1,
        }),
        "conversations_replies" => json!({
            "channel": link.channel_id,
            "ts": ts,
            "limit": 1,
        }),
        _ => json!({
            "channel_id": link.channel_id,
            "message_ts": ts,
            "limit": 1,
        }),
    }
}

/// Read a preview out of a `tools/call` result. `None` when the result carries
/// nothing a chip could show.
fn preview_from_result(result: &Value) -> Option<SlackLinkPreview> {
    let text_body = tool_result_text(result);
    let parsed_text = serde_json::from_str::<Value>(text_body.trim()).ok();
    let preview = result
        .get("structuredContent")
        .and_then(preview_from_json)
        .or_else(|| parsed_text.as_ref().and_then(preview_from_json))
        // A server that answers in prose still tells the user more than a
        // sign-in page does. An envelope we understood but found empty in
        // does NOT fall through to here: showing a user `{"messages":[]}`
        // would be worse than showing the URL.
        .or_else(|| {
            parsed_text
                .is_none()
                .then(|| preview_from_prose(&text_body))
        })?;
    preview.is_useful().then_some(preview)
}

/// Pull author/text/channel out of whatever envelope a server used.
fn preview_from_json(value: &Value) -> Option<SlackLinkPreview> {
    let mut preview = match value.get("messages") {
        // Slack's own MCP server wraps prose in JSON: `{"messages": "…"}`.
        Some(Value::String(prose)) => preview_from_prose(prose),
        _ => first_message(value)
            .map(|message| SlackLinkPreview {
                author: author_name(message),
                text: first_line(message.get("text").and_then(Value::as_str).unwrap_or("")),
                channel: None,
            })
            .unwrap_or_default(),
    };
    if preview.channel.is_none() {
        preview.channel =
            channel_from_json(value).or_else(|| first_message(value).and_then(channel_from_json));
    }
    preview.is_useful().then_some(preview)
}

/// Header lines Slack's MCP server writes around a message, none of them the
/// message itself.
const PROSE_HEADERS: [&str; 6] = [
    "Time:",
    "Message TS:",
    "Message_ts:",
    "Permalink:",
    "Files:",
    "Reactions:",
];
/// Read a prose result: `Channel: #name (C…)` and `From: Name <email> (U…)`
/// headers, then the first line of the message. A plain sentence is just the
/// text.
fn preview_from_prose(prose: &str) -> SlackLinkPreview {
    let mut preview = SlackLinkPreview::default();
    for line in prose.lines().map(str::trim) {
        if line.is_empty() || line.starts_with("===") || line.starts_with("---") {
            continue;
        }
        if let Some(rest) = line.strip_prefix("Channel:") {
            if preview.channel.is_none() {
                preview.channel = name_before_ids(rest);
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("From:") {
            if preview.author.is_none() {
                preview.author = name_before_ids(rest);
            }
            continue;
        }
        if PROSE_HEADERS.iter().any(|header| line.starts_with(header)) {
            continue;
        }
        let line = line.strip_prefix("THREAD:").unwrap_or(line);
        preview.text = first_line(line);
        if !preview.text.is_empty() {
            break;
        }
    }
    preview
}

/// `#qa-reports (C0A0MDEAJFK)` → `qa-reports`; `Jane Doe <jd@x.ai> (U1…)` →
/// `Jane Doe`. `None` when only ids are left.
fn name_before_ids(header: &str) -> Option<String> {
    let name = header
        .split(['<', '('])
        .next()
        .unwrap_or_default()
        .trim()
        .trim_start_matches('#')
        .trim();
    (!name.is_empty() && !looks_like_slack_id(name)).then(|| name.to_string())
}

/// A channel name from a JSON envelope: `channel: {name}`, `channel_name`, or
/// `channel` itself when it is a name and not an id.
fn channel_from_json(value: &Value) -> Option<String> {
    let channel = value.get("channel");
    let name = channel
        .and_then(|channel| {
            ["name", "name_normalized"]
                .into_iter()
                .find_map(|key| channel.get(key).and_then(Value::as_str))
        })
        .or_else(|| value.get("channel_name").and_then(Value::as_str))
        .or_else(|| channel.and_then(Value::as_str))?;
    name_before_ids(name)
}

/// The message a preview describes: the first entry of a `messages` array, of a
/// bare array, or the value itself when a server returns one message.
fn first_message(value: &Value) -> Option<&Value> {
    let candidate = match value.get("messages").unwrap_or(value) {
        Value::Array(items) => items.first()?,
        object => object,
    };
    candidate.is_object().then_some(candidate)
}

/// A human name, never a bare user id — `U07TPJB1FSA` as a chip's author reads
/// as noise, so an id-only message is left unattributed.
fn author_name(message: &Value) -> Option<String> {
    let direct = [
        "user_name",
        "username",
        "author",
        "real_name",
        "display_name",
    ]
    .into_iter()
    .find_map(|key| message.get(key).and_then(Value::as_str));
    let profile = message
        .get("user_profile")
        .or_else(|| message.get("profile"))
        .and_then(|profile| {
            ["display_name", "real_name", "name"]
                .into_iter()
                .find_map(|key| profile.get(key).and_then(Value::as_str))
        });
    let user = message
        .get("user")
        .and_then(Value::as_str)
        .filter(|user| !looks_like_slack_id(user));
    direct
        .or(profile)
        .or(user)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
}

/// Slack ids are a letter-prefixed uppercase alphanumeric run (`U07TPJB1FSA`,
/// `C08ABCDEF`).
fn looks_like_slack_id(value: &str) -> bool {
    let value = value.trim();
    value.len() >= 9
        && value
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

/// First non-empty line, whitespace collapsed and length capped.
fn first_line(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let collapsed = line.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= TEXT_MAX_CHARS {
        return collapsed;
    }
    collapsed
        .chars()
        .take(TEXT_MAX_CHARS)
        .collect::<String>()
        .trim_end()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::EngineProfile;

    #[tokio::test]
    async fn without_a_slack_server_there_is_no_preview() {
        let dir = tempfile::tempdir().expect("tempdir");
        let profile = EngineProfile::local(dir.path()).expect("local profile");
        let mgr = McpServers::with_vault_client(&profile, dir.path(), "test-device", None);
        let err = mgr
            .unfurl_slack_link("https://cursor.slack.com/archives/C08ABCDEF/p1754924820123456")
            .await
            .unwrap_err();
        assert!(err.contains("no enabled MCP server"), "{err}");
        let err = mgr
            .unfurl_slack_link("https://example.com/")
            .await
            .unwrap_err();
        assert!(err.contains("not a Slack message link"), "{err}");
    }

    fn link() -> SlackLinkRef {
        SlackLinkRef {
            host: "cursor.slack.com".into(),
            channel_id: "C08ABCDEF".into(),
            message_ts: "1754924820.123456".into(),
            thread_ts: None,
        }
    }

    #[test]
    fn picks_the_most_specific_tool() {
        let names = vec![
            "slack_send_message".to_string(),
            "slack_read_channel".into(),
        ];
        assert_eq!(thread_tool_for(&names), Some("slack_read_channel"));
        let both = vec!["slack_read_channel".to_string(), "slack_read_thread".into()];
        assert_eq!(thread_tool_for(&both), Some("slack_read_thread"));
        assert_eq!(thread_tool_for(&["notion_fetch".to_string()]), None);
    }

    #[test]
    fn arguments_follow_each_tool_naming() {
        let thread = thread_tool_arguments("slack_read_thread", &link());
        assert_eq!(thread["channel_id"], "C08ABCDEF");
        assert_eq!(thread["message_ts"], "1754924820.123456");
        let replies = thread_tool_arguments("conversations_replies", &link());
        assert_eq!(replies["channel"], "C08ABCDEF");
        assert_eq!(replies["ts"], "1754924820.123456");
        // A channel read is pinned to the one message by both bounds.
        let channel = thread_tool_arguments("slack_read_channel", &link());
        assert_eq!(channel["oldest"], "1754924820.123456");
        assert_eq!(channel["latest"], "1754924820.123456");
    }

    #[test]
    fn reply_link_reads_its_parent() {
        let mut reply = link();
        reply.thread_ts = Some("1754900000.000100".into());
        let args = thread_tool_arguments("slack_read_thread", &reply);
        assert_eq!(args["message_ts"], "1754900000.000100");
    }

    #[test]
    fn reads_messages_envelope() {
        let result = json!({
            "content": [{ "type": "text", "text": serde_json::to_string(&json!({
                "channel": { "name": "help-uo-support" },
                "messages": [{
                    "user": "U07TPJB1FSA",
                    "user_profile": { "display_name": "Dan Perks" },
                    "text": "can we piggyback the slack mcp\nfor a better preview?",
                    "reply_count": 7,
                }]
            })).unwrap() }]
        });
        let preview = preview_from_result(&result).expect("preview");
        assert_eq!(preview.author.as_deref(), Some("Dan Perks"));
        assert_eq!(preview.text, "can we piggyback the slack mcp");
        assert_eq!(preview.channel.as_deref(), Some("help-uo-support"));
        assert_eq!(preview.label(), "Dan Perks: can we piggyback the slack mcp");
    }

    fn text_result(text: &str) -> Value {
        json!({ "content": [{ "type": "text", "text": text }] })
    }

    /// Slack's own MCP server: `slack_read_thread` answers with prose inside a
    /// JSON `messages` string, and names no channel.
    #[test]
    fn reads_slack_mcp_thread_prose() {
        let body = json!({
            "messages": "=== THREAD PARENT MESSAGE ===\n\
                From: Jennifer Hughes <jh@example.com> (U08UM3UDMB9, external: TeachxAI)\n\
                Time: 2026-10-27 18:09:21 GMT\n\
                Message TS: 1793124561.302359\n\
                :apple-mac: *[Meetings Parity] | Oct 27*\n\
                second line\n\n\
                === THREAD REPLIES (1 total) ===\n",
            "pagination_info": "There are no more messages in this thread.\n",
        });
        let preview = preview_from_result(&text_result(&body.to_string())).expect("preview");
        assert_eq!(preview.author.as_deref(), Some("Jennifer Hughes"));
        assert_eq!(preview.text, ":apple-mac: *[Meetings Parity] | Oct 27*");
        assert_eq!(preview.channel, None);

        let concise = json!({ "messages": "THREAD: deploy is green\n\n> reply" });
        let preview = preview_from_result(&text_result(&concise.to_string())).expect("preview");
        assert_eq!(preview.text, "deploy is green");
    }

    /// `slack_read_channel` heads even an empty window with the channel.
    #[test]
    fn reads_the_channel_header() {
        let body = json!({
            "messages": "Channel: #qa-reports-chat (C0A0MDEAJFK)\n\n",
            "pagination_info": "There are no more messages available.\n",
        });
        let preview = preview_from_result(&text_result(&body.to_string())).expect("preview");
        assert_eq!(preview.channel.as_deref(), Some("qa-reports-chat"));
        assert_eq!(preview.text, "");
        assert_eq!(preview.label(), "#qa-reports-chat");
        // An id-only header names nothing.
        let ids = json!({ "messages": "Channel: (C0A0MDEAJFK)\n" });
        assert!(preview_from_result(&text_result(&ids.to_string())).is_none());
    }

    #[test]
    fn channel_from_json_shapes() {
        assert_eq!(
            channel_from_json(&json!({ "channel": { "name": "general" } })).as_deref(),
            Some("general")
        );
        assert_eq!(
            channel_from_json(&json!({ "channel_name": "#ops" })).as_deref(),
            Some("ops")
        );
        assert_eq!(channel_from_json(&json!({ "channel": "C08ABCDEF" })), None);
        let result = json!({
            "structuredContent": { "messages": [{ "text": "hi", "channel": { "name": "eng" } }] }
        });
        let preview = preview_from_result(&result).expect("preview");
        assert_eq!(preview.channel.as_deref(), Some("eng"));
    }

    #[test]
    fn prefers_structured_content() {
        let result = json!({
            "structuredContent": { "messages": [{ "user_name": "Ada", "text": "from structured" }] },
            "content": [{ "type": "text", "text": "from text" }]
        });
        let preview = preview_from_result(&result).expect("preview");
        assert_eq!(preview.text, "from structured");
        assert_eq!(preview.author.as_deref(), Some("Ada"));
    }

    #[test]
    fn prose_result_still_previews() {
        let result = json!({
            "content": [{ "type": "text", "text": "  \n deploy is green, shipping now \n more lines " }]
        });
        let preview = preview_from_result(&result).expect("preview");
        assert_eq!(preview.text, "deploy is green, shipping now");
        assert_eq!(preview.author, None);
    }

    #[test]
    fn bare_user_id_is_not_an_author() {
        let result = json!({
            "structuredContent": { "messages": [{ "user": "U07TPJB1FSA", "text": "hello" }] }
        });
        let preview = preview_from_result(&result).expect("preview");
        assert_eq!(preview.author, None);
        assert_eq!(preview.text, "hello");
    }

    #[test]
    fn empty_and_useless_results_yield_nothing() {
        assert!(preview_from_result(&json!({})).is_none());
        assert!(preview_from_result(&json!({ "content": [] })).is_none());
        assert!(
            preview_from_result(&json!({ "content": [{ "type": "text", "text": "   " }] }))
                .is_none()
        );
        // Valid JSON, no message content.
        assert!(
            preview_from_result(
                &json!({ "content": [{ "type": "text", "text": "{\"messages\":[]}" }] })
            )
            .is_none()
        );
    }

    #[test]
    fn long_text_is_capped() {
        let long = "x".repeat(400);
        let result = json!({ "content": [{ "type": "text", "text": long }] });
        let preview = preview_from_result(&result).expect("preview");
        assert_eq!(preview.text.chars().count(), TEXT_MAX_CHARS);
    }

    #[test]
    fn slack_server_detection() {
        assert!(looks_like_slack_server("Slack", None));
        assert!(looks_like_slack_server(
            "Chat",
            Some("https://mcp.example.dev/mcp/slack")
        ));
        assert!(!looks_like_slack_server(
            "Notion",
            Some("https://mcp.notion.com/mcp")
        ));
    }
}

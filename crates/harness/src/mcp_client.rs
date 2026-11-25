//! MCP *client* for user-configured servers: ACP descriptors, the tools/list
//! probe behind Settings → MCP, and the task-local list a run hands to ACP
//! `session/new` after upstream's injected server ([`with_user_servers`]).

use std::future::Future;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::time::timeout;

use zeron_proto::mcp::{
    McpConnectionKind, McpHttpTransport, McpServerPublic, McpServerSecrets, acp_server_name,
    authorization_value,
};

use crate::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

mod call_tool;
pub use call_tool::{call_tool, tool_result_text};

const PROBE_TIMEOUT: Duration = Duration::from_secs(12);
const INIT_PROTOCOL: &str = "2025-03-26";

tokio::task_local! {
    static USER_SERVERS: Vec<Value>;
}

/// Run `fut` with these ACP descriptors visible to [`scoped_user_servers`].
/// An empty list runs it unscoped.
pub async fn scope_user_servers<F: Future>(servers: Vec<Value>, fut: F) -> F::Output {
    if servers.is_empty() {
        return fut.await;
    }
    USER_SERVERS.scope(servers, fut).await
}

/// The user servers of the run being started (empty outside a scope).
pub fn scoped_user_servers() -> Vec<Value> {
    USER_SERVERS.try_with(Clone::clone).unwrap_or_default()
}

/// Carry the scoped user servers into a future that will be `tokio::spawn`ed
/// (task-locals do not cross spawns on their own).
pub fn carry<F: Future>(fut: F) -> impl Future<Output = F::Output> {
    scope_user_servers(scoped_user_servers(), fut)
}

/// ACP `session/new` / `session/load` `mcpServers`: upstream's list (its
/// injected `zeron` server), then the user's own (Settings → MCP).
pub fn with_user_servers(mut servers: Vec<Value>) -> Vec<Value> {
    servers.extend(scoped_user_servers());
    servers
}

/// Header that tells a network MCP server which agent client is calling. The
/// agent reconnects freely (a fresh MCP session per turn is normal), and its
/// `clientInfo.name` is the agent's own, so servers that scope state per
/// caller (a browser's agent tabs, say) need something stable across a chat
/// and distinct between chats. Value: [`agent_client_label`].
pub const AGENT_CLIENT_HEADER: &str = "X-Agent-Client";

/// `Zeron 92514b3d`: readable in a server's UI, unique enough per chat.
///
/// ASCII only. Node writes this header as Latin-1 and some servers decode the
/// header block as UTF-8, so a non-ASCII character gets the server dropped.
pub fn agent_client_label(chat_id: &str) -> String {
    let short: String = chat_id
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect();
    if short.is_empty() {
        "Zeron".to_string()
    } else {
        format!("Zeron {short}")
    }
}

/// Add [`AGENT_CLIENT_HEADER`] to every network descriptor (those carrying a
/// `headers` list) that does not set it already. Stdio servers are left alone.
pub fn tag_descriptors_with_chat(mut servers: Vec<Value>, chat_id: &str) -> Vec<Value> {
    let label = agent_client_label(chat_id);
    for server in &mut servers {
        let Some(headers) = server.get_mut("headers").and_then(Value::as_array_mut) else {
            continue;
        };
        let already = headers.iter().any(|h| {
            h.get("name")
                .and_then(Value::as_str)
                .is_some_and(|n| n.eq_ignore_ascii_case(AGENT_CLIENT_HEADER))
        });
        if !already {
            headers.push(json!({ "name": AGENT_CLIENT_HEADER, "value": label }));
        }
    }
    servers
}

/// ACP `mcpServers` entry with secrets already injected.
pub fn acp_descriptor(
    server: &McpServerPublic,
    secrets: &McpServerSecrets,
) -> Result<Value, String> {
    server.validate()?;
    let name = acp_server_name(&server.name, &server.id);
    match server.kind {
        McpConnectionKind::Local => {
            let command = server.command.as_deref().unwrap_or("").trim();
            let env: Vec<Value> = secrets
                .env
                .iter()
                .map(|(k, v)| json!({ "name": k, "value": v }))
                .collect();
            let mut desc = json!({
                "name": name,
                "command": command,
                "args": server.args,
                "env": env,
            });
            if let Some(cwd) = server
                .cwd
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                desc["cwd"] = json!(cwd);
            }
            Ok(desc)
        }
        McpConnectionKind::Network | McpConnectionKind::Oauth => {
            let url = server.url.as_deref().unwrap_or("").trim();
            let transport = server.transport.unwrap_or_default();
            let headers: Vec<Value> = resolved_headers(secrets)
                .into_iter()
                .map(|(k, v)| json!({ "name": k, "value": v }))
                .collect();
            Ok(json!({
                "type": transport.acp_type(),
                "name": name,
                "url": url,
                "headers": headers,
            }))
        }
    }
}

/// One icon a server advertised, straight off the wire (MCP `Icon`:
/// `{ src, mimeType, sizes }` on `Implementation` and on each `Tool`).
/// `src` may be an absolute URL, a relative URL, or a `data:` URI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpIconSource {
    pub src: String,
    pub mime_type: Option<String>,
    pub sizes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct McpProbeResult {
    pub tool_count: u32,
    pub tool_names: Vec<String>,
    /// Icons on the server's `serverInfo` (its brand mark).
    pub server_icons: Vec<McpIconSource>,
    /// Icons declared by individual tools (tool name → icons).
    pub tool_icons: Vec<(String, Vec<McpIconSource>)>,
    /// `serverInfo.websiteUrl`, a last-resort place to look for a mark.
    pub website_url: Option<String>,
}

#[derive(Debug)]
pub enum McpProbeError {
    NeedsAuth(String),
    Failed(String),
}

impl std::fmt::Display for McpProbeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NeedsAuth(m) | Self::Failed(m) => f.write_str(m),
        }
    }
}

/// Speak initialize + tools/list against one configured server.
pub async fn probe_server(
    server: &McpServerPublic,
    secrets: &McpServerSecrets,
) -> Result<McpProbeResult, McpProbeError> {
    match server.kind {
        McpConnectionKind::Local => probe_stdio(server, secrets).await,
        McpConnectionKind::Network | McpConnectionKind::Oauth => probe_http(server, secrets).await,
    }
}

async fn probe_stdio(
    server: &McpServerPublic,
    secrets: &McpServerSecrets,
) -> Result<McpProbeResult, McpProbeError> {
    let command = server
        .command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| McpProbeError::Failed("command is required".into()))?;
    let mut child = spawn_stdio(server, secrets, command)?;
    let (mut stdin, mut reader) = child_pipes(&mut child)?;

    let result = timeout(PROBE_TIMEOUT, handshake_stdio(&mut reader, &mut stdin)).await;

    drop(stdin);
    crate::shutdown_child(&mut child, Duration::from_millis(500)).await;

    match result {
        Ok(outcome) => outcome,
        Err(_) => Err(McpProbeError::Failed(format!(
            "{command} did not answer tools/list within {}s",
            PROBE_TIMEOUT.as_secs()
        ))),
    }
}

fn spawn_stdio(
    server: &McpServerPublic,
    secrets: &McpServerSecrets,
    command: &str,
) -> Result<Child, McpProbeError> {
    let mut child = Command::new(command);
    child
        .args(&server.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .env_clear();
    // The server gets its own env plus what it needs to resolve `npx` and
    // friends, not the engine's whole environment.
    for key in [
        "PATH",
        "HOME",
        "USER",
        "TMPDIR",
        "SYSTEMROOT",
        "USERPROFILE",
    ] {
        if let Some(value) = std::env::var_os(key) {
            child.env(key, value);
        }
    }
    for (k, v) in &secrets.env {
        child.env(k, v);
    }
    if let Some(cwd) = server
        .cwd
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !Path::new(cwd).is_dir() {
            return Err(McpProbeError::Failed(format!(
                "cwd is not a directory: {cwd}"
            )));
        }
        child.current_dir(cwd);
    }
    // A probed server is usually `npx`, which leaves the real server running
    // as a grandchild; its own group lets the teardown reach both.
    #[cfg(unix)]
    child.process_group(0);
    child
        .spawn()
        .map_err(|e| McpProbeError::Failed(format!("failed to start {command}: {e}")))
}

fn child_pipes(child: &mut Child) -> Result<(ChildStdin, BufReader<ChildStdout>), McpProbeError> {
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| McpProbeError::Failed("child stdin missing".into()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| McpProbeError::Failed("child stdout missing".into()))?;
    Ok((stdin, BufReader::new(stdout)))
}

async fn write_line<W: AsyncWrite + Unpin>(
    writer: &mut W,
    message: &Value,
) -> Result<(), McpProbeError> {
    let mut line = message.to_string();
    line.push('\n');
    writer
        .write_all(line.as_bytes())
        .await
        .map_err(|e| McpProbeError::Failed(e.to_string()))?;
    writer
        .flush()
        .await
        .map_err(|e| McpProbeError::Failed(e.to_string()))
}

/// The reply carrying `id`. Stdio servers interleave logging notifications
/// (and the odd non-JSON banner) on the same pipe; those are skipped.
async fn read_reply<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    id: u64,
    what: &str,
) -> Result<Value, McpProbeError> {
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .await
            .map_err(|e| McpProbeError::Failed(e.to_string()))?;
        if n == 0 {
            return Err(McpProbeError::Failed(format!(
                "server closed before {what}"
            )));
        }
        let Ok(message) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        if message.get("id").and_then(Value::as_u64) == Some(id) {
            return Ok(message);
        }
    }
}

async fn handshake_stdio<R, W>(
    reader: &mut R,
    writer: &mut W,
) -> Result<McpProbeResult, McpProbeError>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    // Newline-delimited JSON is the stdio transport's framing.
    write_line(writer, &initialize_request(1)).await?;
    let init = read_reply(reader, 1, "initialize").await?;
    let init_result = rpc_result(&init)?;
    let _ = write_line(writer, &initialized_notification()).await;
    write_line(writer, &tools_list_request(2)).await?;
    let listed = read_reply(reader, 2, "tools/list").await?;
    let mut probe = parse_tools_list(&rpc_result(&listed)?)?;
    apply_server_info(&mut probe, &init_result);
    Ok(probe)
}

async fn probe_http(
    server: &McpServerPublic,
    secrets: &McpServerSecrets,
) -> Result<McpProbeResult, McpProbeError> {
    let url = server
        .url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| McpProbeError::Failed("url is required".into()))?;
    let client = reqwest::Client::builder()
        .timeout(PROBE_TIMEOUT)
        .build()
        .map_err(|e| McpProbeError::Failed(e.to_string()))?;
    let headers = resolved_headers(secrets);
    match server.transport.unwrap_or_default() {
        McpHttpTransport::Sse => probe_sse(&client, url, &headers).await,
        McpHttpTransport::StreamableHttp => probe_streamable(&client, url, &headers).await,
    }
}

/// The headers every HTTP request to a server carries: its stored headers,
/// then the bearer (replacing any stored `Authorization`), else the OAuth
/// access token when nothing else authorizes. The probe, the ACP descriptor
/// and the engine's MCP proxy share this, so all send byte-identical
/// credentials.
pub fn resolved_headers(secrets: &McpServerSecrets) -> Vec<(String, String)> {
    let mut headers: Vec<(String, String)> = secrets
        .headers
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if let Some(bearer) = secrets
        .bearer
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        headers.retain(|(k, _)| !k.eq_ignore_ascii_case("authorization"));
        headers.push(("Authorization".into(), authorization_value(bearer)));
    }
    if let Some(oauth) = &secrets.oauth
        && !oauth.access_token.is_empty()
        && !headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("authorization"))
    {
        headers.push(("Authorization".into(), oauth.access_header()));
    }
    headers
}

async fn probe_streamable(
    client: &reqwest::Client,
    url: &str,
    headers: &[(String, String)],
) -> Result<McpProbeResult, McpProbeError> {
    let (init, session) = post_rpc(client, url, headers, initialize_request(1)).await?;
    let init_result = rpc_result(&init)?;
    // Servers that keep per-session state hand out an id on initialize and
    // reject later requests that omit it.
    let mut headers = headers.to_vec();
    if let Some(session) = session {
        headers.push(("mcp-session-id".into(), session));
    }
    let (listed, _) = post_rpc(client, url, &headers, tools_list_request(2)).await?;
    let mut probe = parse_tools_list(&rpc_result(&listed)?)?;
    apply_server_info(&mut probe, &init_result);
    Ok(probe)
}

async fn probe_sse(
    client: &reqwest::Client,
    url: &str,
    headers: &[(String, String)],
) -> Result<McpProbeResult, McpProbeError> {
    // Many SSE MCP gateways accept the same JSON-RPC POST as streamable HTTP
    // on the same URL. Try that; a 404/405 is a clear error.
    match probe_streamable(client, url, headers).await {
        Ok(ok) => Ok(ok),
        Err(McpProbeError::NeedsAuth(m)) => Err(McpProbeError::NeedsAuth(m)),
        Err(McpProbeError::Failed(m)) => Err(McpProbeError::Failed(format!(
            "SSE endpoint did not answer tools/list ({m})"
        ))),
    }
}

/// POST one JSON-RPC message, returning the reply and any `mcp-session-id`
/// the server assigned. A notification's empty `202` reads as `null`.
async fn post_rpc(
    client: &reqwest::Client,
    url: &str,
    extra: &[(String, String)],
    body: Value,
) -> Result<(Value, Option<String>), McpProbeError> {
    let mut req = client
        .post(url)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", INIT_PROTOCOL)
        .json(&body);
    for (k, v) in extra {
        req = req.header(k.as_str(), v.as_str());
    }
    let res = req
        .send()
        .await
        .map_err(|e| McpProbeError::Failed(format!("request failed: {e}")))?;
    let status = res.status();
    let session = res
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let text = res
        .text()
        .await
        .map_err(|e| McpProbeError::Failed(format!("read failed: {e}")))?;
    if status.as_u16() == 401 || status.as_u16() == 403 {
        return Err(McpProbeError::NeedsAuth(if text.trim().is_empty() {
            format!("HTTP {status}: sign in required")
        } else {
            format!(
                "HTTP {status}: {}",
                text.chars().take(240).collect::<String>()
            )
        }));
    }
    if !status.is_success() {
        return Err(McpProbeError::Failed(format!(
            "HTTP {status}: {}",
            text.chars().take(240).collect::<String>()
        )));
    }
    if text.trim().is_empty() {
        return Ok((Value::Null, session));
    }
    parse_rpc_body(&text).map(|value| (value, session))
}

fn parse_rpc_body(text: &str) -> Result<Value, McpProbeError> {
    let trimmed = text.trim();
    if trimmed.starts_with("event:") || trimmed.starts_with("data:") {
        for line in trimmed.lines() {
            if let Some(rest) = line.strip_prefix("data:") {
                let data = rest.trim();
                if data.starts_with('{') {
                    return serde_json::from_str(data)
                        .map_err(|e| McpProbeError::Failed(format!("bad SSE JSON: {e}")));
                }
            }
        }
        return Err(McpProbeError::Failed(
            "SSE reply had no JSON data line".into(),
        ));
    }
    serde_json::from_str(trimmed).map_err(|e| McpProbeError::Failed(format!("bad JSON: {e}")))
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

fn tools_list_request(id: u64) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/list",
        "params": {}
    })
}

fn initialized_notification() -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized",
        "params": {}
    })
}

fn rpc_result(msg: &Value) -> Result<Value, McpProbeError> {
    if let Some(err) = msg.get("error") {
        let message = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("MCP error");
        return Err(McpProbeError::Failed(message.to_string()));
    }
    msg.get("result")
        .cloned()
        .ok_or_else(|| McpProbeError::Failed("MCP reply missing result".into()))
}

fn parse_tools_list(result: &Value) -> Result<McpProbeResult, McpProbeError> {
    let tools = result
        .get("tools")
        .and_then(Value::as_array)
        .ok_or_else(|| McpProbeError::Failed("tools/list returned no tools array".into()))?;
    let names: Vec<String> = tools
        .iter()
        .filter_map(|t| t.get("name").and_then(Value::as_str).map(str::to_string))
        .collect();
    let tool_icons: Vec<(String, Vec<McpIconSource>)> = tools
        .iter()
        .filter_map(|tool| {
            let name = tool.get("name").and_then(Value::as_str)?.to_string();
            let icons = parse_icons(tool);
            (!icons.is_empty()).then_some((name, icons))
        })
        .collect();
    Ok(McpProbeResult {
        tool_count: tools.len() as u32,
        tool_names: names,
        tool_icons,
        ..McpProbeResult::default()
    })
}

/// Fold `initialize`'s `serverInfo` (icons, website) into a probe result.
fn apply_server_info(probe: &mut McpProbeResult, init_result: &Value) {
    let Some(info) = init_result.get("serverInfo") else {
        return;
    };
    probe.server_icons = parse_icons(info);
    probe.website_url = info
        .get("websiteUrl")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
}

/// The `icons` array on an `Implementation` or a `Tool`. Servers on older
/// protocol revisions park the same shape under `_meta`, so look there too.
fn parse_icons(owner: &Value) -> Vec<McpIconSource> {
    let array = owner
        .get("icons")
        .or_else(|| owner.get("_meta").and_then(|m| m.get("icons")))
        .and_then(Value::as_array);
    let Some(array) = array else {
        return Vec::new();
    };
    array
        .iter()
        .filter_map(|icon| {
            let src = icon
                .get("src")
                .or_else(|| icon.get("url"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())?;
            Some(McpIconSource {
                src: src.to_string(),
                mime_type: icon
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                sizes: icon
                    .get("sizes")
                    .map(|s| match s {
                        // The spec's `sizes` is a string array; some servers
                        // ship the HTML-ish single string ("48x48 96x96").
                        Value::Array(items) => items
                            .iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect(),
                        Value::String(text) => {
                            text.split_whitespace().map(str::to_string).collect()
                        }
                        _ => Vec::new(),
                    })
                    .unwrap_or_default(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeron_proto::mcp::McpOAuthTokens;

    fn local() -> (McpServerPublic, McpServerSecrets) {
        let mut server = McpServerPublic::new("s1", "GitHub", McpConnectionKind::Local);
        server.command = Some("npx".into());
        server.args = vec!["-y".into(), "@modelcontextprotocol/server-github".into()];
        server.env_names = vec!["GITHUB_TOKEN".into()];
        let mut secrets = McpServerSecrets::default();
        secrets
            .env
            .insert("GITHUB_TOKEN".into(), "ghp_not_for_workspace".into());
        (server, secrets)
    }

    #[test]
    fn chat_tag_reaches_network_servers_only() {
        let (local_server, local_secrets) = local();
        let mut network = McpServerPublic::new("s2", "Browser", McpConnectionKind::Network);
        network.url = Some("http://127.0.0.1:47100/mcp".into());
        let network_secrets = McpServerSecrets {
            bearer: Some("tok".into()),
            ..Default::default()
        };
        let mut pre_tagged = McpServerPublic::new("s3", "Other", McpConnectionKind::Network);
        pre_tagged.url = Some("https://mcp.example/mcp".into());
        let mut pre_tagged_secrets = McpServerSecrets::default();
        pre_tagged_secrets
            .headers
            .insert(AGENT_CLIENT_HEADER.into(), "custom".into());

        let tagged = tag_descriptors_with_chat(
            vec![
                acp_descriptor(&local_server, &local_secrets).unwrap(),
                acp_descriptor(&network, &network_secrets).unwrap(),
                acp_descriptor(&pre_tagged, &pre_tagged_secrets).unwrap(),
            ],
            "92514b3d-8769-456d-a3fa-12a4805055d4",
        );

        assert!(
            tagged[0].get("headers").is_none(),
            "stdio untouched: {}",
            tagged[0]
        );
        let header_values = |desc: &Value| -> Vec<String> {
            desc["headers"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|h| h["name"] == AGENT_CLIENT_HEADER)
                .map(|h| h["value"].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(header_values(&tagged[1]), vec!["Zeron 92514b3d"]);
        assert!(
            tagged[1]["headers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|h| h["name"] == "Authorization"),
            "bearer kept: {}",
            tagged[1]
        );
        assert_eq!(
            header_values(&tagged[2]),
            vec!["custom"],
            "explicit header wins"
        );
        assert_eq!(agent_client_label("   "), "Zeron");
    }

    #[test]
    fn acp_local_is_v1_stdio_without_type() {
        let (server, secrets) = local();
        let d = acp_descriptor(&server, &secrets).unwrap();
        assert_eq!(d["name"], "github");
        assert_eq!(d["command"], "npx");
        assert!(d.get("type").is_none(), "{d}");
        assert_eq!(
            d["env"],
            json!([{ "name": "GITHUB_TOKEN", "value": "ghp_not_for_workspace" }])
        );
    }

    #[test]
    fn acp_network_uses_http_type_and_bearer() {
        let mut server = McpServerPublic::new("s2", "Linear", McpConnectionKind::Network);
        server.url = Some("https://mcp.linear.app/mcp".into());
        let secrets = McpServerSecrets {
            bearer: Some("lin_secret".into()),
            ..Default::default()
        };
        let d = acp_descriptor(&server, &secrets).unwrap();
        assert_eq!(d["type"], "http");
        assert_eq!(d["url"], "https://mcp.linear.app/mcp");
        assert_eq!(
            d["headers"],
            json!([{ "name": "Authorization", "value": "Bearer lin_secret" }])
        );
    }

    fn notion_tokens(token_type: &str) -> McpOAuthTokens {
        McpOAuthTokens {
            access_token: "at_secret".into(),
            refresh_token: Some("rt_secret".into()),
            expires_at_ms: None,
            issued_at_ms: None,
            token_type: Some(token_type.into()),
            client_id: None,
            client_secret: None,
            token_endpoint: None,
            revocation_endpoint: None,
            resource: None,
        }
    }

    #[test]
    fn acp_oauth_uses_access_token() {
        let mut server = McpServerPublic::new("s3", "Notion", McpConnectionKind::Oauth);
        server.url = Some("https://mcp.notion.com/mcp".into());
        let secrets = McpServerSecrets {
            oauth: Some(notion_tokens("Bearer")),
            ..Default::default()
        };
        let d = acp_descriptor(&server, &secrets).unwrap();
        assert_eq!(d["type"], "http");
        let headers = d["headers"].as_array().unwrap();
        assert_eq!(headers[0]["value"], "Bearer at_secret");
    }

    #[test]
    fn probe_sends_bearer_capitalised_whatever_the_token_endpoint_said() {
        // Notion hands back `"token_type":"bearer"` and then 401s on a
        // lowercase scheme, so the probe must not echo it back.
        let secrets = McpServerSecrets {
            oauth: Some(notion_tokens("bearer")),
            ..Default::default()
        };
        assert_eq!(
            resolved_headers(&secrets),
            vec![("Authorization".to_string(), "Bearer at_secret".to_string())]
        );
    }

    #[test]
    fn acp_descriptor_sends_the_same_header_as_the_probe() {
        let mut server = McpServerPublic::new("s3", "Notion", McpConnectionKind::Oauth);
        server.url = Some("https://mcp.notion.com/mcp".into());
        let secrets = McpServerSecrets {
            oauth: Some(notion_tokens("bearer")),
            ..Default::default()
        };
        let descriptor = acp_descriptor(&server, &secrets).unwrap();
        let from_acp = descriptor["headers"][0]["value"].as_str().unwrap();
        let from_probe = resolved_headers(&secrets);
        assert_eq!(from_acp, "Bearer at_secret");
        assert_eq!(from_probe[0].1, from_acp);
    }

    #[test]
    fn probe_headers_are_untouched_for_non_oauth_servers() {
        // A network server with an explicit header keeps it verbatim, and an
        // empty access token never manufactures an Authorization header.
        let mut secrets = McpServerSecrets::default();
        secrets
            .headers
            .insert("X-Api-Key".into(), "hdr_value".into());
        assert_eq!(
            resolved_headers(&secrets),
            vec![("X-Api-Key".to_string(), "hdr_value".to_string())]
        );

        secrets.bearer = Some("lin_secret".into());
        let with_bearer = resolved_headers(&secrets);
        assert!(
            with_bearer.contains(&("Authorization".to_string(), "Bearer lin_secret".to_string()))
        );

        let mut blank = McpServerSecrets {
            oauth: Some(notion_tokens("bearer")),
            ..Default::default()
        };
        blank.oauth.as_mut().unwrap().access_token.clear();
        assert!(
            resolved_headers(&blank).is_empty(),
            "a forgotten credential must not send an empty Bearer"
        );
    }

    #[test]
    fn an_explicit_authorization_header_wins_over_oauth() {
        let mut secrets = McpServerSecrets {
            oauth: Some(notion_tokens("bearer")),
            ..Default::default()
        };
        secrets
            .headers
            .insert("Authorization".into(), "Bearer user_supplied".into());
        let headers = resolved_headers(&secrets);
        assert_eq!(headers.len(), 1);
        assert_eq!(headers[0].1, "Bearer user_supplied");
    }

    #[tokio::test]
    async fn user_servers_scope_and_do_not_cross_spawn_on_their_own() {
        let servers = vec![json!({ "name": "slack", "url": "https://example/mcp" })];
        let (tx, rx) = tokio::sync::oneshot::channel();
        scope_user_servers(servers.clone(), async {
            assert_eq!(scoped_user_servers(), servers);
            tokio::spawn(async move {
                let _ = tx.send(scoped_user_servers());
            })
            .await
            .unwrap();
        })
        .await;
        assert!(
            rx.await.unwrap().is_empty(),
            "a spawned task needs carry to see the list"
        );
        assert!(scoped_user_servers().is_empty());
    }

    #[tokio::test]
    async fn acp_servers_append_the_users_own_and_carry_them() {
        let zeron = json!({ "name": "zeron", "command": "zeron", "args": ["mcp"], "env": [] });
        let user =
            vec![json!({ "name": "linear", "type": "http", "url": "https://l", "headers": [] })];
        let (inside, spawned) = scope_user_servers(user.clone(), async {
            let inside = with_user_servers(vec![zeron.clone()]);
            let base = vec![zeron.clone()];
            let spawned = tokio::spawn(carry(async move { with_user_servers(base) }))
                .await
                .unwrap();
            (inside, spawned)
        })
        .await;
        let names = |v: &[Value]| -> Vec<String> {
            v.iter()
                .map(|s| s["name"].as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(names(&inside), ["zeron", "linear"]);
        assert_eq!(inside, spawned);
        assert_eq!(
            scope_user_servers(user.clone(), async { with_user_servers(Vec::new()) }).await,
            user,
            "no injection, still the user's"
        );
        assert!(with_user_servers(Vec::new()).is_empty());
    }

    #[tokio::test]
    async fn stdio_handshake_skips_notifications_and_banners() {
        let (client, server) = tokio::io::duplex(4096);
        let (server_read, mut server_write) = tokio::io::split(server);
        let fake = tokio::spawn(async move {
            let mut lines = BufReader::new(server_read).lines();
            let _init = lines.next_line().await.unwrap().unwrap();
            server_write
                .write_all(
                    b"starting up...\n{\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\"}\n\
                      {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"serverInfo\":{\"name\":\"x\"}}}\n",
                )
                .await
                .unwrap();
            let _initialized = lines.next_line().await.unwrap().unwrap();
            let _list = lines.next_line().await.unwrap().unwrap();
            server_write
                .write_all(
                    b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"tools\":[{\"name\":\"a\"}]}}\n",
                )
                .await
                .unwrap();
        });
        let (client_read, mut client_write) = tokio::io::split(client);
        let mut reader = BufReader::new(client_read);
        let probe = handshake_stdio(&mut reader, &mut client_write)
            .await
            .unwrap();
        assert_eq!(probe.tool_names, ["a"]);
        fake.await.unwrap();
    }

    #[test]
    fn parse_tools_list_counts() {
        let result = json!({ "tools": [{ "name": "a" }, { "name": "b" }] });
        let probe = parse_tools_list(&result).unwrap();
        assert_eq!(probe.tool_count, 2);
        assert_eq!(probe.tool_names, ["a", "b"]);
    }

    #[test]
    fn probe_collects_server_and_tool_icons() {
        let listed = json!({
            "tools": [
                {
                    "name": "create_issue",
                    "icons": [{ "src": "https://cdn.example/issue.svg", "mimeType": "image/svg+xml" }]
                },
                { "name": "list_issues" }
            ]
        });
        let mut probe = parse_tools_list(&listed).unwrap();
        apply_server_info(
            &mut probe,
            &json!({
                "serverInfo": {
                    "name": "linear",
                    "websiteUrl": "https://linear.app",
                    "icons": [
                        { "src": "/mark.png", "mimeType": "image/png", "sizes": ["48x48"] }
                    ]
                }
            }),
        );
        assert_eq!(probe.tool_count, 2);
        assert_eq!(probe.server_icons.len(), 1);
        assert_eq!(probe.server_icons[0].src, "/mark.png");
        assert_eq!(probe.server_icons[0].sizes, ["48x48"]);
        assert_eq!(probe.website_url.as_deref(), Some("https://linear.app"));
        assert_eq!(probe.tool_icons.len(), 1);
        assert_eq!(probe.tool_icons[0].0, "create_issue");
    }

    #[test]
    fn icons_are_read_from_meta_on_older_servers() {
        let icons = parse_icons(&json!({
            "_meta": { "icons": [{ "src": "data:image/png;base64,AAA" }] }
        }));
        assert_eq!(icons.len(), 1);
        assert_eq!(icons[0].src, "data:image/png;base64,AAA");
        assert!(icons[0].mime_type.is_none());
        assert!(parse_icons(&json!({ "name": "no-icons" })).is_empty());
    }
}

//! Settings → MCP: the person's own MCP servers (a local command, a network
//! URL, a remote that signs in with OAuth), kept by this device's engine and
//! handed to agents on their next session (crates/engine/src/mcp_servers;
//! `zeron_proto::mcp`). The GPUI app's crates/ui/src/settings/mcp.rs
//! (docs/forge-desktop-port.md, `mcp-servers`). The page is
//! ui/screens/settings/mcp.luau, over ui/account/mcp.luau.
//!
//! Each call answers with a server as the scripts see it, or rejects with a
//! word (below) or, for what the engine or a server said, its own words:
//!
//!   fork.mcp.list          → { servers }: the engine's list as it stands
//!                            (`ListMcpServers`: its cached state, it never
//!                            probes a server)
//!   fork.mcp.save({ id?, kind, enabled?, name, command, args, cwd, env,
//!                   url, transport, headers, bearer })
//!                          → the server, added (no id) or changed
//!                            (`UpsertMcpServer`). `args` is one a line;
//!                            `env` is NAME=value a line and `headers`
//!                            Name: value a line; a blank `env`, `headers`
//!                            or `bearer` keeps what's saved
//!   fork.mcp.set_enabled({ id, enabled }) → the server
//!   fork.mcp.remove(id)    → true, the server and its secrets gone
//!   fork.mcp.refresh(id)   → the server, connected to again and its tools
//!                            listed (`TestMcpServer`), held at least
//!                            [`REFRESH_FLOOR`]; nil when the engine's
//!                            answer wasn't a server (list again)
//!   fork.mcp.sign_in(id)   → { server?, error? } once the browser sign-in
//!                            lands: the page opened (`StartMcpOAuth`), asked
//!                            after until it has (`PollMcpOAuth`), then the
//!                            server connected to (`error`: why that failed)
//!   fork.mcp.sign_out(id)  → the server, its sign-in revoked and forgotten
//!   fork.mcp.import        → { imported, servers }: how many came from
//!                            `~/.cursor/mcp.json` and `~/.claude.json`, and
//!                            the list after
//!
//! A server: { id, name, enabled, kind ("local" | "network" | "oauth"),
//! command?, args, cwd?, env_names, url?, header_names, transport
//! ("streamable-http" | "sse"), status ("off" | "connecting" | "connected" |
//! "error" | "needs-auth"), tools?, error?, has_env, has_headers,
//! has_bearer, oauth ("not-applicable" | "signed-out" | "connected" |
//! "expired"), icon? (a file) }.
//!
//! Words: offline, outdated (an engine without MCP settings), invalid,
//! name_required, command_required, url_required, url_invalid, url_https,
//! timed_out (no sign-in landed), superseded (the same server's sign-in
//! started again). All but `list` are refused to a template in preview:
//! each adds, runs or forgets something of the person's.
//!
//! No secret comes back from the engine: a server names its env vars and
//! headers and says whether a token or a sign-in is saved, never their
//! values, and OAuth tokens stay in the engine (it proxies those servers).
//! On its way out a typed value is held by the editor's own state in the
//! script (ui/screens/settings/mcp.luau), `fork.mcp.save`'s argument and the
//! frame written to the engine's socket: never a shared or persisted state
//! or a log line, and an error that quoted one has it struck out
//! ([`scrubbed`]). The page a sign-in opens is the engine's URL, handed to
//! the browser and to nothing else.

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value as Json, json};
use sha2::{Digest, Sha256};
use zeron_proto::mcp::{
    McpConnectionKind, McpHttpTransport, McpIconData, McpOAuthPoll, McpOAuthPollStatus, McpOAuthPresence, McpOAuthStart,
    McpSecretPatch, McpServerPublic, McpServerView, methods, validate_mcp_url,
};
use zgx_script::{ScriptHost, Value};

use crate::auth::text;
use crate::engine;
use crate::plugins::preview::refuse;

/// How long a refresh shows as one, at least: a server that answers at once
/// still reads as looked at again, not a flicker.
const REFRESH_FLOOR: Duration = Duration::from_millis(500);
/// How often, and how many times, a browser sign-in is asked after (the
/// engine has no watch for it): about a minute, as the GPUI app waited.
const OAUTH_POLL_EVERY: Duration = Duration::from_millis(700);
const OAUTH_POLL_TRIES: usize = 90;
/// The largest mark kept for a server (the engine's own are far smaller).
const ICON_MAX_BYTES: usize = 512 * 1024;
/// Where the servers' marks are kept as files (`ui.image` draws files), in
/// the engine's data folder.
const ICON_DIR: &str = "fork-mcp-icons";
/// What stands where an error quoted a typed value.
const STRUCK: &str = "•••";

thread_local! {
    /// The latest sign-in started for each server: an earlier one's wait
    /// gives way to it.
    static SIGN_INS: RefCell<HashMap<String, u64>> = RefCell::default();
}

pub fn install(host: &ScriptHost) {
    host.async_action("fork.mcp.list", |_| async {
        let reply = call(methods::LIST_MCP_SERVERS, json!({})).await?;
        Ok(Value::record([("servers", rows(views(&reply)).await)]))
    });
    host.async_action("fork.mcp.save", |args| {
        // (A template in preview adds nothing agents would run.)
        let draft = refuse("fork.mcp.save").and_then(|()| draft(&args));
        // (`args` holds what was typed: dropped here, not kept by the call.)
        drop(args);
        async move {
            let Draft { server, secrets } = draft?;
            let params = json!({ "server": server, "secrets": secrets });
            match call(methods::UPSERT_MCP_SERVER, params).await {
                Ok(reply) => one(&reply).await.ok_or_else(|| "failed".to_string()),
                Err(error) => Err(scrubbed(error, &secrets)),
            }
        }
    });
    host.async_action("fork.mcp.set_enabled", |args| {
        let id = args.field("id").map(text).unwrap_or_default();
        let enabled = matches!(args.field("enabled"), Some(Value::Bool(true)));
        async move {
            refuse("fork.mcp.set_enabled")?;
            let reply = call(methods::SET_MCP_SERVER_ENABLED, json!({ "id": named(id)?, "enabled": enabled })).await?;
            one(&reply).await.ok_or_else(|| "failed".to_string())
        }
    });
    host.async_action("fork.mcp.remove", |id| {
        let id = text(&id);
        async move {
            refuse("fork.mcp.remove")?;
            call(methods::DELETE_MCP_SERVER, json!({ "id": named(id)? })).await.map(|_| Value::Bool(true))
        }
    });
    // (Connecting to a local server runs its command.)
    host.async_action("fork.mcp.refresh", |id| {
        let id = text(&id);
        async move {
            refuse("fork.mcp.refresh")?;
            refresh(named(id)?).await
        }
    });
    host.async_action("fork.mcp.sign_in", |id| {
        let id = text(&id);
        async move {
            refuse("fork.mcp.sign_in")?;
            sign_in(named(id)?).await
        }
    });
    host.async_action("fork.mcp.sign_out", |id| {
        let id = text(&id);
        async move {
            refuse("fork.mcp.sign_out")?;
            let reply = call(methods::REVOKE_MCP_OAUTH, json!({ "id": named(id)? })).await?;
            one(&reply).await.ok_or_else(|| "failed".to_string())
        }
    });
    host.async_action("fork.mcp.import", |_| async {
        refuse("fork.mcp.import")?;
        let reply = call(methods::IMPORT_MCP_SERVERS, json!({})).await?;
        Ok(Value::record([
            ("imported", Value::Num(imported(&reply) as f64)),
            ("servers", rows(views(&reply["servers"])).await),
        ]))
    });
}

/// One call to this device's engine: its answer, or why not as the scripts
/// are told it.
async fn call(method: &str, params: Json) -> Result<Json, String> {
    engine::get().call(method, params).await.map_err(said)
}

/// An engine error as the scripts are told it: `offline` (no engine, or the
/// connection dropped mid-call), `outdated` (an engine without the method),
/// else its own words. (Not `engine::outcome`: a server's own "sign in
/// again" or "unreachable" isn't the engine's.)
fn said(error: String) -> String {
    if error == "offline" || error == "closed" {
        "offline".into()
    } else if error.to_ascii_lowercase().contains("unknown method") {
        "outdated".into()
    } else {
        error
    }
}

/// A server's id as given, or `invalid` for none.
fn named(id: String) -> Result<String, String> {
    if id.trim().is_empty() { Err("invalid".into()) } else { Ok(id) }
}

// ── Saving ──────────────────────────────────────────────────────────────────

/// What `fork.mcp.save` sends: the server's descriptor, and the secrets
/// typed with it (which stay on the engine's device).
struct Draft {
    server: McpServerPublic,
    secrets: McpSecretPatch,
}

/// (Never its secrets: a draft printed, by a failed assertion or a log line
/// someone adds, says which server and nothing typed for it.)
impl std::fmt::Debug for Draft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Draft").field("server", &self.server).finish_non_exhaustive()
    }
}

/// A text field of the action's argument, as typed.
fn typed(args: &Value, key: &str) -> String {
    match args.field(key) {
        Some(Value::Str(text)) => text.to_string(),
        Some(Value::Text(text)) => text.to_string(),
        _ => String::new(),
    }
}

/// The editor's fields as `UpsertMcpServer` takes them, or the word for
/// what's missing. Only the fields its kind has are read: a local server's
/// command, arguments, folder and environment; a remote one's URL,
/// transport and headers, and a network one's token.
fn draft(args: &Value) -> Result<Draft, String> {
    let kind = match typed(args, "kind").as_str() {
        "local" => McpConnectionKind::Local,
        "network" => McpConnectionKind::Network,
        "oauth" => McpConnectionKind::Oauth,
        _ => return Err("invalid".into()),
    };
    let mut server = McpServerPublic::new(typed(args, "id").trim(), typed(args, "name").trim(), kind);
    // (A server edited while off stays off; a new one starts on.)
    server.enabled = !matches!(args.field("enabled"), Some(Value::Bool(false)));
    let mut secrets = McpSecretPatch::default();
    match kind {
        McpConnectionKind::Local => {
            server.command = Some(typed(args, "command").trim().to_string());
            server.args = parse_lines(&typed(args, "args"));
            server.cwd = Some(typed(args, "cwd").trim().to_string()).filter(|cwd| !cwd.is_empty());
            secrets.env = parse_pairs(&typed(args, "env"), '=');
        }
        McpConnectionKind::Network | McpConnectionKind::Oauth => {
            server.url = Some(typed(args, "url").trim().to_string());
            server.transport = Some(match typed(args, "transport").as_str() {
                "sse" => McpHttpTransport::Sse,
                _ => McpHttpTransport::StreamableHttp,
            });
            secrets.headers = parse_pairs(&typed(args, "headers"), ':');
            if kind == McpConnectionKind::Network {
                secrets.bearer = Some(typed(args, "bearer").trim().to_string()).filter(|token| !token.is_empty());
            }
        }
    }
    match problem(&server) {
        Some(word) => Err(word.into()),
        None => Ok(Draft { server, secrets }),
    }
}

/// Why the engine would refuse `server`, as a word the page says in its
/// own language (the engine's `McpServerPublic::validate`, asked first).
fn problem(server: &McpServerPublic) -> Option<&'static str> {
    if server.name.trim().is_empty() {
        return Some("name_required");
    }
    match server.kind {
        McpConnectionKind::Local => {
            if server.command.as_deref().map(str::trim).is_none_or(str::is_empty) {
                return Some("command_required");
            }
        }
        McpConnectionKind::Network | McpConnectionKind::Oauth => {
            let url = server.url.as_deref().map(str::trim).unwrap_or("");
            if url.is_empty() {
                return Some("url_required");
            }
            if validate_mcp_url(url, false).is_err() {
                return Some("url_invalid");
            }
            if server.kind == McpConnectionKind::Oauth && validate_mcp_url(url, true).is_err() {
                return Some("url_https");
            }
        }
    }
    server.validate().err().map(|_| "invalid")
}

/// One item a line, blank lines dropped (a local server's arguments).
fn parse_lines(text: &str) -> Vec<String> {
    text.lines().map(str::trim).filter(|line| !line.is_empty()).map(str::to_string).collect()
}

/// `name<sep>value` a line: split at the first `sep`, both sides trimmed. A
/// line without one, or without a name, is dropped.
fn parse_pairs(text: &str, sep: char) -> BTreeMap<String, String> {
    let mut pairs = BTreeMap::new();
    for line in text.lines() {
        if let Some((name, value)) = line.trim().split_once(sep) {
            let name = name.trim();
            if !name.is_empty() {
                pairs.insert(name.to_string(), value.trim().to_string());
            }
        }
    }
    pairs
}

/// `error` with every value typed for this save struck out. The engine's
/// words for a refused save don't quote them; this is so they never can.
/// (A value under four bytes isn't a secret worth a mangled sentence.)
fn scrubbed(mut error: String, secrets: &McpSecretPatch) -> String {
    let values = secrets.env.values().chain(secrets.headers.values()).chain(secrets.bearer.iter());
    for value in values.filter(|value| value.len() >= 4) {
        if error.contains(value.as_str()) {
            error = error.replace(value.as_str(), STRUCK);
        }
    }
    error
}

// ── Refreshing and signing in ───────────────────────────────────────────────

/// How much longer a refresh that took `elapsed` shows as one.
fn refresh_floor_remaining(elapsed: Duration) -> Duration {
    REFRESH_FLOOR.saturating_sub(elapsed)
}

/// What a `TestMcpServer` answer comes to.
#[derive(Debug, PartialEq)]
enum RefreshOutcome {
    /// The server as it is now: its row changes in place.
    Ready(Box<McpServerView>),
    /// An answer that isn't a server: the list is asked for again.
    Reload,
    /// Why it couldn't be connected to. (A server that wants a sign-in
    /// isn't this: the engine answers with the server, saying so.)
    Failed(String),
}

fn refresh_outcome(result: Result<Json, String>) -> RefreshOutcome {
    match result {
        Ok(reply) => match serde_json::from_value::<McpServerView>(reply) {
            Ok(view) => RefreshOutcome::Ready(Box::new(view)),
            Err(_) => RefreshOutcome::Reload,
        },
        Err(error) => RefreshOutcome::Failed(error),
    }
}

async fn refresh(id: String) -> Result<Value, String> {
    let started = Instant::now();
    let result = call(methods::TEST_MCP_SERVER, json!({ "id": id })).await;
    let remaining = refresh_floor_remaining(started.elapsed());
    if !remaining.is_zero() {
        zgx::timer::sleep(remaining).await;
    }
    match refresh_outcome(result) {
        RefreshOutcome::Ready(view) => Ok(rows(vec![*view]).await.list().first().cloned().unwrap_or(Value::Nil)),
        RefreshOutcome::Reload => Ok(Value::Nil),
        RefreshOutcome::Failed(error) => Err(error),
    }
}

/// What one `PollMcpOAuth` answer means for the wait.
#[derive(Debug, PartialEq)]
enum SignInStep {
    /// Not landed yet: asked again.
    Wait,
    /// The token landed: the server is connected to.
    Landed,
    /// The sign-in failed, in the engine's words.
    Failed(String),
}

fn sign_in_step(reply: Json) -> SignInStep {
    match serde_json::from_value::<McpOAuthPoll>(reply) {
        Ok(poll) => match poll.status {
            McpOAuthPollStatus::Pending => SignInStep::Wait,
            McpOAuthPollStatus::Connected => SignInStep::Landed,
            McpOAuthPollStatus::Error => SignInStep::Failed(poll.error.filter(|e| !e.trim().is_empty()).unwrap_or_else(|| "failed".into())),
        },
        Err(_) => SignInStep::Failed("failed".into()),
    }
}

/// This sign-in's turn for `id`: later than any before it.
fn begin_sign_in(id: &str) -> u64 {
    SIGN_INS.with(|turns| {
        let mut turns = turns.borrow_mut();
        let turn = turns.entry(id.to_owned()).or_default();
        *turn += 1;
        *turn
    })
}

/// Whether a later sign-in for `id` has started since `turn`.
fn superseded(id: &str, turn: u64) -> bool {
    SIGN_INS.with(|turns| turns.borrow().get(id).copied() != Some(turn))
}

async fn sign_in(id: String) -> Result<Value, String> {
    let turn = begin_sign_in(&id);
    let start = call(methods::START_MCP_OAUTH, json!({ "id": id })).await?;
    let start: McpOAuthStart = serde_json::from_value(start).map_err(|_| "failed".to_string())?;
    // The engine's page, to the browser alone: it is never a script's to
    // read, and only its host is said when it isn't opened (`no_browser`).
    if !start.url.is_empty() && crate::auth::open_sign_in(&start.url).is_err() {
        return Err("failed".into());
    }
    drop(start);
    for _ in 0..OAUTH_POLL_TRIES {
        zgx::timer::sleep(OAUTH_POLL_EVERY).await;
        if superseded(&id, turn) {
            return Err("superseded".into());
        }
        match sign_in_step(call(methods::POLL_MCP_OAUTH, json!({ "id": id })).await?) {
            SignInStep::Wait => {}
            SignInStep::Failed(error) => return Err(error),
            // The engine starts connecting as the token lands: this joins
            // it, so the row comes back connected with its tools counted.
            SignInStep::Landed => {
                return Ok(match refresh(id).await {
                    Ok(server) => Value::record([("server", server)]),
                    Err(error) => Value::record([("error", Value::from(error.as_str()))]),
                });
            }
        }
    }
    Err("timed_out".into())
}

// ── What the scripts see ────────────────────────────────────────────────────

/// The servers in a `ListMcpServers` answer (one that doesn't parse is left
/// out, the rest shown).
fn views(reply: &Json) -> Vec<McpServerView> {
    reply
        .as_array()
        .map(|list| list.iter().filter_map(|view| serde_json::from_value(view.clone()).ok()).collect())
        .unwrap_or_default()
}

/// How many servers an `ImportMcpServers` answer says it copied.
fn imported(reply: &Json) -> usize {
    reply["imported"].as_array().map_or(0, Vec::len)
}

/// One server's answer as the scripts see it; none when it isn't a server.
async fn one(reply: &Json) -> Option<Value> {
    let view: McpServerView = serde_json::from_value(reply.clone()).ok()?;
    rows(vec![view]).await.list().first().cloned()
}

/// `views` as the scripts see them, each with its mark's file: the marks
/// are written off the UI thread, and only those not kept already.
async fn rows(views: Vec<McpServerView>) -> Value {
    let dir = engine::data_dir().map(|dir| dir.join(ICON_DIR));
    let (views, icons) = match dir {
        Some(dir) if views.iter().any(|view| view.icon_data.is_some()) => {
            crate::favicons::off_thread(move || {
                let icons: Vec<Option<PathBuf>> =
                    views.iter().map(|view| view.icon_data.as_ref().and_then(|icon| icon_file(&dir, icon))).collect();
                (views, icons)
            })
            .await
            .unwrap_or_default()
        }
        _ => {
            let none = vec![None; views.len()];
            (views, none)
        }
    };
    Value::List(views.iter().zip(icons).map(|(view, icon)| row(view, icon.as_deref())).collect::<Vec<_>>().into())
}

/// A server as the scripts see it (the module's header): what it is and how
/// it stands, and of its secrets only which are saved.
fn row(view: &McpServerView, icon: Option<&Path>) -> Value {
    let server = &view.server;
    let words = |list: &[String]| Value::List(list.iter().map(|word| Value::from(word.as_str())).collect::<Vec<_>>().into());
    let mut fields = vec![
        ("id", Value::from(server.id.as_str())),
        ("name", Value::from(server.name.as_str())),
        ("enabled", Value::Bool(server.enabled)),
        ("kind", Value::from(server.kind.as_str())),
        ("args", words(&server.args)),
        ("env_names", words(&server.env_names)),
        ("header_names", words(&server.header_names)),
        ("transport", Value::from(server.transport.unwrap_or_default().as_str())),
        ("status", Value::from(view.status.as_str())),
        ("has_env", Value::Bool(view.has_env)),
        ("has_headers", Value::Bool(view.has_headers)),
        ("has_bearer", Value::Bool(view.has_bearer)),
        (
            "oauth",
            Value::from(match view.oauth {
                McpOAuthPresence::NotApplicable => "not-applicable",
                McpOAuthPresence::SignedOut => "signed-out",
                McpOAuthPresence::Connected => "connected",
                McpOAuthPresence::Expired => "expired",
            }),
        ),
    ];
    let mut text_field = |key: &'static str, value: Option<&str>| {
        if let Some(value) = value.filter(|value| !value.is_empty()) {
            fields.push((key, Value::from(value)));
        }
    };
    text_field("command", server.command.as_deref());
    text_field("cwd", server.cwd.as_deref());
    text_field("url", server.url.as_deref());
    text_field("error", view.last_error.as_deref());
    text_field("icon", icon.and_then(Path::to_str));
    if let Some(tools) = view.tool_count {
        fields.push(("tools", Value::Num(f64::from(tools))));
    }
    Value::record(fields)
}

/// A server's mark as a file in `dir` (`ui.image` draws files): named by
/// what it holds, so one kept already is found without decoding it again.
/// None for a mark the app can't draw.
fn icon_file(dir: &Path, icon: &McpIconData) -> Option<PathBuf> {
    let ext = match icon.mime.split(';').next().unwrap_or("").trim() {
        "image/svg+xml" => "svg",
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => return None,
    };
    let mut hash = Sha256::new();
    hash.update(icon.mime.as_bytes());
    hash.update(icon.base64.as_bytes());
    let name: String = hash.finalize().iter().take(12).map(|byte| format!("{byte:02x}")).collect();
    let path = dir.join(format!("{name}.{ext}"));
    if path.is_file() {
        return Some(path);
    }
    let bytes = BASE64.decode(icon.base64.as_bytes()).ok()?;
    if bytes.is_empty() || bytes.len() > ICON_MAX_BYTES || !crate::favicons::drawable(&bytes) {
        return None;
    }
    // (Whole or not at all: written beside, then moved into place.)
    std::fs::create_dir_all(dir).ok()?;
    let part = path.with_extension("part");
    std::fs::write(&part, &bytes).and_then(|()| std::fs::rename(&part, &path)).ok()?;
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::value_json;
    use zeron_proto::mcp::{McpRuntimeStatus, McpServerSecrets};

    const TOKEN: &str = "lin_api_super_secret";

    fn args(fields: &[(&str, Value)]) -> Value {
        Value::record(fields.iter().map(|(key, value)| (*key, value.clone())))
    }

    fn sample_view(status: McpRuntimeStatus) -> McpServerView {
        let server = McpServerPublic::new("slack", "Slack", McpConnectionKind::Network);
        let mut view = McpServerView::from_parts(server, &McpServerSecrets::default());
        view.status = status;
        view.tool_count = Some(13);
        view
    }

    fn field(row: &Value, key: &str) -> Option<String> {
        row.field(key).map(text)
    }

    /// crates/ui's `editor_text_parses_into_the_upsert_shape`: arguments one
    /// a line; pairs split at the first separator, a line without a name
    /// dropped.
    #[test]
    fn editor_text_parses_into_the_upsert_shape() {
        assert_eq!(parse_lines(" -y \n\n@scope/server \n"), ["-y", "@scope/server"]);
        let env = parse_pairs("TOKEN = abc\nnot a pair\n=orphan\nURL=https://x?a=b", '=');
        assert_eq!(env.get("TOKEN").map(String::as_str), Some("abc"));
        assert_eq!(env.get("URL").map(String::as_str), Some("https://x?a=b"));
        assert_eq!(env.len(), 2);
        let headers = parse_pairs("Authorization: Bearer x:y", ':');
        assert_eq!(headers.get("Authorization").map(String::as_str), Some("Bearer x:y"));
    }

    /// A new local server: its command, arguments, folder and environment,
    /// as `UpsertMcpServer` takes them; no id (the engine makes one).
    #[test]
    fn a_new_local_server_is_sent_as_the_engine_takes_it() {
        let draft = draft(&args(&[
            ("kind", "local".into()),
            ("name", "  GitHub ".into()),
            ("command", " npx ".into()),
            ("args", "-y\n@modelcontextprotocol/server-github\n".into()),
            ("cwd", "  ".into()),
            ("env", "GITHUB_TOKEN=ghp_abc\n".into()),
            // (Not a local server's: never read.)
            ("url", "https://ignored.example".into()),
            ("bearer", "ignored".into()),
        ]))
        .unwrap();
        assert_eq!(
            json!({ "server": draft.server, "secrets": draft.secrets }),
            json!({
                "server": {
                    "id": "", "name": "GitHub", "enabled": true, "kind": "local",
                    "command": "npx", "args": ["-y", "@modelcontextprotocol/server-github"],
                },
                "secrets": { "env": { "GITHUB_TOKEN": "ghp_abc" }, "replace": false },
            })
        );
    }

    /// An edit keeps the server's id and whether it's on, and a blank
    /// secret field sends nothing, so what's saved stays (crates/ui's
    /// `every_page_state_renders`: "blank env keeps the saved values").
    #[test]
    fn an_edit_keeps_its_id_and_blank_secrets_keep_what_is_saved() {
        let draft = draft(&args(&[
            ("id", "net-1".into()),
            ("kind", "network".into()),
            ("enabled", Value::Bool(false)),
            ("name", "Linear".into()),
            ("url", " https://mcp.linear.app/mcp ".into()),
            ("transport", "sse".into()),
            ("headers", "".into()),
            ("bearer", "   ".into()),
        ]))
        .unwrap();
        assert_eq!(
            json!({ "server": draft.server, "secrets": draft.secrets }),
            json!({
                "server": {
                    "id": "net-1", "name": "Linear", "enabled": false, "kind": "network",
                    "url": "https://mcp.linear.app/mcp", "transport": "sse",
                },
                "secrets": { "replace": false },
            })
        );
        // A token typed goes as the bearer; an OAuth server takes none.
        let with_token = |kind: &str| {
            draft_for(kind, &[("url", "https://mcp.linear.app/mcp".into()), ("bearer", format!(" {TOKEN} ").as_str().into())])
        };
        assert_eq!(with_token("network").unwrap().secrets.bearer.as_deref(), Some(TOKEN));
        assert_eq!(with_token("oauth").unwrap().secrets.bearer, None);
    }

    fn draft_for(kind: &str, more: &[(&str, Value)]) -> Result<Draft, String> {
        let mut fields = vec![("kind", Value::from(kind)), ("name", Value::from("Server"))];
        fields.extend(more.iter().cloned());
        draft(&args(&fields))
    }

    /// What the engine would refuse is refused here, with a word the page
    /// says in its own language (`McpServerPublic::validate`'s rules).
    #[test]
    fn a_draft_the_engine_would_refuse_is_refused_with_a_word() {
        assert_eq!(draft(&args(&[("kind", "local".into()), ("name", " ".into())])).unwrap_err(), "name_required");
        assert_eq!(draft(&args(&[("name", "x".into())])).unwrap_err(), "invalid");
        assert_eq!(draft_for("local", &[("command", "  ".into())]).unwrap_err(), "command_required");
        assert_eq!(draft_for("network", &[]).unwrap_err(), "url_required");
        assert_eq!(draft_for("network", &[("url", "javascript:alert(1)".into())]).unwrap_err(), "url_invalid");
        assert_eq!(draft_for("network", &[("url", "https://".into())]).unwrap_err(), "url_invalid");
        assert_eq!(draft_for("oauth", &[("url", "http://evil.example/mcp".into())]).unwrap_err(), "url_https");
        assert!(draft_for("oauth", &[("url", "http://127.0.0.1:9/mcp".into())]).is_ok());
        assert!(draft_for("network", &[("url", "http://mcp.example.com/mcp".into())]).is_ok());
        // Every word agrees with the engine's own check.
        for (kind, more) in [("local", vec![("command", Value::from("npx"))]), ("oauth", vec![("url", Value::from("https://mcp.notion.com/mcp"))])] {
            assert!(draft_for(kind, &more).unwrap().server.validate().is_ok());
        }
    }

    /// A refusal never quotes what was typed: a word names the field, and
    /// the engine's own words have a typed value struck out.
    #[test]
    fn an_error_never_carries_a_typed_secret() {
        let refused = draft_for("network", &[("url", "ftp://x".into()), ("bearer", TOKEN.into()), ("headers", format!("X-Api-Key: {TOKEN}").as_str().into())]);
        assert!(!refused.unwrap_err().contains(TOKEN));
        let secrets = McpSecretPatch {
            env: BTreeMap::from([("GITHUB_TOKEN".to_string(), "ghp_abcdef".to_string()), ("DEBUG".to_string(), "1".to_string())]),
            headers: BTreeMap::from([("X-Api-Key".to_string(), "key-123456".to_string())]),
            bearer: Some(TOKEN.to_string()),
            replace: false,
        };
        let said = scrubbed(format!("could not save 1 server: ghp_abcdef, key-123456 and {TOKEN}"), &secrets);
        assert_eq!(said, format!("could not save 1 server: {STRUCK}, {STRUCK} and {STRUCK}"));
        assert_eq!(scrubbed("name is required".into(), &secrets), "name is required");
    }

    /// The engine's errors as the scripts are told them: no engine is
    /// `offline`, one without MCP settings `outdated`, and a server's own
    /// words stay its own (a "sign in again" isn't Zeron's sign-in).
    #[test]
    fn an_engine_error_is_a_word_or_the_engines_own() {
        assert_eq!(said("offline".into()), "offline");
        assert_eq!(said("closed".into()), "offline");
        assert_eq!(said("unknown method: ListMcpServers".into()), "outdated");
        let rejected = "Notion rejected the saved sign-in — sign in again.";
        assert_eq!(said(rejected.into()), rejected);
        assert_eq!(said("server unreachable: connection refused".into()), "server unreachable: connection refused");
        assert_eq!(named("  ".into()).unwrap_err(), "invalid");
        assert_eq!(named("m1".into()).unwrap(), "m1");
    }

    /// crates/ui's `refresh_floor_holds_fast_probes`.
    #[test]
    fn refresh_floor_holds_fast_probes() {
        assert_eq!(refresh_floor_remaining(Duration::ZERO), REFRESH_FLOOR);
        assert_eq!(refresh_floor_remaining(Duration::from_millis(200)), Duration::from_millis(300));
        assert_eq!(refresh_floor_remaining(Duration::from_millis(900)), Duration::ZERO);
    }

    /// crates/ui's `refresh_outcome_surfaces_failures_and_patches_success`.
    #[test]
    fn refresh_outcome_surfaces_failures_and_patches_success() {
        let view = sample_view(McpRuntimeStatus::Connected);
        match refresh_outcome(Ok(serde_json::to_value(&view).unwrap())) {
            RefreshOutcome::Ready(got) => {
                assert_eq!(got.server.id, "slack");
                assert_eq!(got.tool_count, Some(13));
            }
            other => panic!("expected Ready, got {other:?}"),
        }
        assert_eq!(refresh_outcome(Ok(json!({ "nope": true }))), RefreshOutcome::Reload);
        assert_eq!(refresh_outcome(Err("handshake timed out".into())), RefreshOutcome::Failed("handshake timed out".into()));
    }

    /// crates/ui's `a_rejected_sign_in_patches_the_row_instead_of_raising_a_page_banner`:
    /// an OAuth server whose saved sign-in the remote rejected comes back as
    /// a server that needs one, with why, not as an error.
    #[test]
    fn a_rejected_sign_in_patches_the_row_instead_of_raising_an_error() {
        let mut server = McpServerPublic::new("notion", "Notion", McpConnectionKind::Oauth);
        server.url = Some("https://mcp.notion.com/mcp".into());
        server.last_status = Some(McpRuntimeStatus::NeedsAuth);
        server.last_error = Some("Notion rejected the saved sign-in — sign in again.".into());
        let view = McpServerView::from_parts(server, &McpServerSecrets::default());
        let RefreshOutcome::Ready(got) = refresh_outcome(Ok(serde_json::to_value(&view).unwrap())) else {
            panic!("a server that needs a sign-in isn't a failed refresh");
        };
        let row = row(&got, None);
        assert_eq!(field(&row, "status").as_deref(), Some("needs-auth"));
        assert_eq!(field(&row, "oauth").as_deref(), Some("signed-out"));
        assert!(!field(&row, "error").expect("a reason").contains("401"));
    }

    /// A browser sign-in is asked after until it lands or fails; an answer
    /// that isn't one ends the wait rather than run it out.
    #[test]
    fn a_sign_in_waits_until_it_lands_or_fails() {
        assert_eq!(sign_in_step(json!({ "status": "pending" })), SignInStep::Wait);
        assert_eq!(sign_in_step(json!({ "status": "connected" })), SignInStep::Landed);
        assert_eq!(sign_in_step(json!({ "status": "error", "error": "access_denied" })), SignInStep::Failed("access_denied".into()));
        assert_eq!(sign_in_step(json!({ "status": "error" })), SignInStep::Failed("failed".into()));
        assert_eq!(sign_in_step(json!({ "nope": true })), SignInStep::Failed("failed".into()));
        // About a minute in all, as the GPUI app waited.
        assert_eq!(OAUTH_POLL_EVERY * OAUTH_POLL_TRIES as u32, Duration::from_secs(63));
    }

    /// A server's sign-in started again takes over: the wait before it
    /// stops asking, another server's goes on.
    #[test]
    fn a_sign_in_started_again_supersedes_the_one_before() {
        let first = begin_sign_in("notion");
        let other = begin_sign_in("linear");
        assert!(!superseded("notion", first));
        let second = begin_sign_in("notion");
        assert!(superseded("notion", first));
        assert!(!superseded("notion", second));
        assert!(!superseded("linear", other));
    }

    /// A server as the scripts see it: what it is, how it stands, and of
    /// its secrets only that they're saved (`zeron_proto`'s
    /// `view_never_copies_secret_values`, one step on).
    #[test]
    fn a_server_names_its_secrets_and_never_holds_them() {
        let mut server = McpServerPublic::new("id-1", "GitHub", McpConnectionKind::Local);
        server.command = Some("npx".into());
        server.args = vec!["-y".into(), "@modelcontextprotocol/server-github".into()];
        server.env_names = vec!["GITHUB_TOKEN".into()];
        server.last_status = Some(McpRuntimeStatus::Connected);
        server.last_tool_count = Some(26);
        let mut secrets = McpServerSecrets::default();
        secrets.env.insert("GITHUB_TOKEN".into(), "ghp_super_secret".into());
        secrets.bearer = Some(TOKEN.into());
        let row = row(&McpServerView::from_parts(server, &secrets), None);
        let json = value_json(&row);
        assert_eq!(
            json,
            json!({
                "id": "id-1", "name": "GitHub", "enabled": true, "kind": "local", "command": "npx",
                "args": ["-y", "@modelcontextprotocol/server-github"], "env_names": ["GITHUB_TOKEN"], "header_names": [],
                "transport": "streamable-http", "status": "connected", "tools": 26,
                "has_env": true, "has_headers": false, "has_bearer": true, "oauth": "not-applicable",
            })
        );
        let json = json.to_string();
        assert!(!json.contains("ghp_super_secret") && !json.contains(TOKEN));
    }

    /// A list answer shows every server it can read, in the engine's
    /// order; an import says how many it copied.
    #[test]
    fn a_list_shows_what_it_can_read_and_an_import_counts_what_landed() {
        let list = json!([sample_view(McpRuntimeStatus::Connected), { "nope": true }, sample_view(McpRuntimeStatus::Error)]);
        let views = views(&list);
        assert_eq!(views.len(), 2);
        assert_eq!(views[1].status, McpRuntimeStatus::Error);
        assert!(super::views(&json!({ "servers": [] })).is_empty());
        // crates/ui's `import_notice_counts_what_landed`.
        assert_eq!(imported(&json!({ "imported": [] })), 0);
        assert_eq!(imported(&json!({ "imported": [{}, {}], "servers": [] })), 2);
        assert_eq!(imported(&json!({})), 0);
    }

    /// crates/ui's `icons_decode_only_renderable_mimes`: a mark is kept as
    /// a file only when the app can draw it, once.
    #[test]
    fn a_mark_is_kept_as_a_file_only_when_it_can_be_drawn() {
        let dir = tempfile::tempdir().unwrap();
        let svg = McpIconData { mime: "image/svg+xml; charset=utf-8".into(), base64: BASE64.encode(br#"<svg xmlns="http://www.w3.org/2000/svg"/>"#) };
        let path = icon_file(dir.path(), &svg).expect("an svg is drawn");
        assert!(path.extension().is_some_and(|ext| ext == "svg"));
        assert_eq!(std::fs::read(&path).unwrap(), br#"<svg xmlns="http://www.w3.org/2000/svg"/>"#);
        // Asked again, the same file (found, not written again).
        assert_eq!(icon_file(dir.path(), &svg), Some(path.clone()));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        // Not an image the app draws, by its type or by its bytes; or empty.
        let ico = McpIconData { mime: "image/x-icon".into(), base64: BASE64.encode(b"ico") };
        assert_eq!(icon_file(dir.path(), &ico), None);
        let not_png = McpIconData { mime: "image/png".into(), base64: BASE64.encode(b"<!doctype html>") };
        assert_eq!(icon_file(dir.path(), &not_png), None);
        let empty = McpIconData { mime: "image/svg+xml".into(), base64: String::new() };
        assert_eq!(icon_file(dir.path(), &empty), None);
        let garbled = McpIconData { mime: "image/png".into(), base64: "not base64!".into() };
        assert_eq!(icon_file(dir.path(), &garbled), None);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        // Its file is what a row carries.
        let mut view = sample_view(McpRuntimeStatus::Connected);
        view.icon_data = Some(svg);
        assert_eq!(field(&row(&view, Some(&path)), "icon").as_deref(), path.to_str());
        assert_eq!(field(&row(&view, None), "icon"), None);
    }
}

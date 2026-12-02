//! Cursor Cloud and Grok Bots through the edge: `{edge}/cursor-cloud/{orgId}/…`
//! (`edge/src/cursor-cloud/`).
//!
//! The edge holds the person's Cursor API keys and talks to Cursor; this
//! engine only ever sends the signed-in user's own bearer. A Cursor agent chat
//! (`cursor-agent:<slot>:<agentId>`) and a bot (`cursor-bot:<slot>:<sessionId>`)
//! have no engine hosting them — their rows name the virtual device
//! `cursor-cloud:<slot>` — so the app reaches them through the RPCs here.
//!
//! Like [`crate::cloud_client`], every method is IPC-only
//! (`zeron_rpc::local_only`): never routed by `targetDeviceId`, never in an
//! agent's token, and no reply carries a Cursor API key. A runtime that can't
//! use the edge (local-only profile, signed out, no organization) fails each
//! call with a sign-in hint and never touches the network.

use std::collections::VecDeque;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures::StreamExt;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zeron_proto::cursor_cloud::{
    CursorCloudAccounts, CursorCloudAddAccount, CursorCloudAddedAccount, CursorCloudBotEntries,
    CursorCloudBotRemoved, CursorCloudBotSent, CursorCloudBots, CursorCloudCancelled,
    CursorCloudCreateAgent, CursorCloudCreateBot, CursorCloudCreateProject, CursorCloudCreatedAgent,
    CursorCloudCreatedBot, CursorCloudCreatedProject, CursorCloudEnvironments, CursorCloudModels, CursorCloudRemoved, CursorCloudSend, CursorCloudSent, CursorCloudSteered,
    CursorCloudStreamFrame, CursorCloudSyncRequest, CursorCloudSyncResults, CursorCloudTranscript,
};
use zeron_rpc::{RpcError, RpcReply, TokenError, TokenSource, methods, parse_params};

use crate::EngineError;
use crate::http_error::describe_http_error;

/// The edge route root.
const ROOT: &str = "cursor-cloud";

/// Edge calls are a DO hop plus (for catalogs, sync, sends) a Cursor round trip.
const HTTP_TIMEOUT: Duration = Duration::from_secs(60);

/// A live stream's read gap: the edge sends heartbeats well inside it.
const STREAM_READ_TIMEOUT: Duration = Duration::from_secs(120);

/// Shown when Cursor Cloud is used on a runtime that can't reach the edge.
pub(crate) const UNAVAILABLE: &str =
    "Cursor Cloud needs a signed-in Zeron account with sync on. Sign in from Settings → Account.";

fn http() -> reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .timeout(HTTP_TIMEOUT)
                .build()
                .unwrap_or_else(|_| reqwest::Client::new())
        })
        .clone()
}

/// No total timeout (a run streams for as long as it runs), but a dead
/// connection still ends: nothing — not even a heartbeat — for two minutes.
fn stream_http() -> reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .read_timeout(STREAM_READ_TIMEOUT)
                .build()
                .unwrap_or_else(|_| reqwest::Client::new())
        })
        .clone()
}

/// The edge client for one account + organization, or the "unavailable"
/// stand-in. Cheap to clone.
#[derive(Clone)]
pub struct CursorCloudClient {
    target: Option<Arc<Target>>,
}

struct Target {
    edge_url: String,
    org_id: String,
    token: Arc<dyn TokenSource>,
    http: reqwest::Client,
    stream_http: reqwest::Client,
}

impl CursorCloudClient {
    /// A runtime that can't use the edge: every call fails with a sign-in hint.
    pub fn unavailable() -> Self {
        Self { target: None }
    }

    /// Calls `{edge_url}/cursor-cloud/{org_id}/…` with `token`'s current bearer.
    pub fn new(
        edge_url: impl Into<String>,
        org_id: impl Into<String>,
        token: Arc<dyn TokenSource>,
    ) -> Self {
        let org_id = org_id.into();
        if org_id.trim().is_empty() {
            return Self::unavailable();
        }
        Self {
            target: Some(Arc::new(Target {
                edge_url: edge_url.into(),
                org_id,
                token,
                http: http(),
                stream_http: stream_http(),
            })),
        }
    }

    pub fn is_available(&self) -> bool {
        self.target.is_some()
    }

    fn target(&self) -> Result<&Target, EngineError> {
        self.target
            .as_deref()
            .ok_or_else(|| EngineError::Other(UNAVAILABLE.into()))
    }

    // ── accounts ────────────────────────────────────────────────────────────

    /// The person's Cursor accounts (never their keys).
    pub async fn accounts(&self) -> Result<CursorCloudAccounts, EngineError> {
        self.target()?
            .json(reqwest::Method::GET, &["accounts"], &[], None, "Reading Cursor accounts")
            .await
    }

    /// Add an account by API key: the edge verifies it with Cursor, stores it
    /// encrypted, and syncs the account's projects, agents and bots.
    pub async fn add_account(
        &self,
        api_key: &str,
        label: Option<&str>,
    ) -> Result<CursorCloudAddedAccount, EngineError> {
        require_text(api_key, "the API key")?;
        let body = to_body(&CursorCloudAddAccount {
            api_key: api_key.trim().to_owned(),
            label: label.map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned),
        })?;
        self.target()?
            .json(
                reqwest::Method::POST,
                &["accounts"],
                &[],
                Some(body),
                "Adding the Cursor account",
            )
            .await
    }

    pub async fn remove_account(&self, slot_id: &str) -> Result<CursorCloudRemoved, EngineError> {
        require_segment(slot_id, "slotId")?;
        self.target()?
            .json(
                reqwest::Method::DELETE,
                &["accounts", slot_id],
                &[],
                None,
                "Removing the Cursor account",
            )
            .await
    }

    /// Re-read Cursor into the registry: one account, or all of them.
    pub async fn sync(
        &self,
        slot_id: Option<&str>,
        force: bool,
    ) -> Result<CursorCloudSyncResults, EngineError> {
        if let Some(slot) = slot_id {
            require_segment(slot, "slotId")?;
        }
        let body = to_body(&CursorCloudSyncRequest {
            slot_id: slot_id.map(str::to_owned),
            force,
        })?;
        self.target()?
            .json(reqwest::Method::POST, &["sync"], &[], Some(body), "Syncing Cursor")
            .await
    }

    // ── catalogs ────────────────────────────────────────────────────────────

    pub async fn models(
        &self,
        slot_id: Option<&str>,
        refresh: bool,
    ) -> Result<CursorCloudModels, EngineError> {
        let query = catalog_query(slot_id, refresh)?;
        self.target()?
            .json(reqwest::Method::GET, &["models"], &query, None, "Reading Cursor models")
            .await
    }

    pub async fn environments(
        &self,
        slot_id: Option<&str>,
        refresh: bool,
    ) -> Result<CursorCloudEnvironments, EngineError> {
        let query = catalog_query(slot_id, refresh)?;
        self.target()?
            .json(
                reqwest::Method::GET,
                &["environments"],
                &query,
                None,
                "Reading Cursor environments",
            )
            .await
    }

    // ── projects, agents ────────────────────────────────────────────────────

    pub async fn create_project(
        &self,
        request: &CursorCloudCreateProject,
    ) -> Result<CursorCloudCreatedProject, EngineError> {
        self.target()?
            .json(
                reqwest::Method::POST,
                &["projects"],
                &[],
                Some(to_body(request)?),
                "Creating the Cursor project",
            )
            .await
    }

    pub async fn create_agent(
        &self,
        request: &CursorCloudCreateAgent,
    ) -> Result<CursorCloudCreatedAgent, EngineError> {
        self.target()?
            .json(
                reqwest::Method::POST,
                &["agents"],
                &[],
                Some(to_body(request)?),
                "Creating the Cursor agent",
            )
            .await
    }

    /// An agent's conversation, and whether a run is live.
    pub async fn transcript(
        &self,
        slot_id: &str,
        agent_id: &str,
    ) -> Result<CursorCloudTranscript, EngineError> {
        require_segment(slot_id, "slotId")?;
        require_segment(agent_id, "agentId")?;
        self.target()?
            .json(
                reqwest::Method::GET,
                &["agents", slot_id, agent_id, "transcript"],
                &[],
                None,
                "Reading the agent",
            )
            .await
    }

    /// Start a run with a message.
    pub async fn send(
        &self,
        slot_id: &str,
        agent_id: &str,
        request: &CursorCloudSend,
    ) -> Result<CursorCloudSent, EngineError> {
        require_segment(slot_id, "slotId")?;
        require_segment(agent_id, "agentId")?;
        require_text(&request.prompt, "the message")?;
        self.target()?
            .json(
                reqwest::Method::POST,
                &["agents", slot_id, agent_id, "send"],
                &[],
                Some(to_body(request)?),
                "Sending to the agent",
            )
            .await
    }

    /// Put a message into the live run (`run_id` defaults to the latest).
    pub async fn steer(
        &self,
        slot_id: &str,
        agent_id: &str,
        prompt: &str,
        run_id: Option<&str>,
    ) -> Result<CursorCloudSteered, EngineError> {
        require_segment(slot_id, "slotId")?;
        require_segment(agent_id, "agentId")?;
        require_text(prompt, "the message")?;
        let mut body = json!({ "prompt": prompt });
        if let Some(run_id) = run_id {
            body["runId"] = json!(run_id);
        }
        self.target()?
            .json(
                reqwest::Method::POST,
                &["agents", slot_id, agent_id, "steer"],
                &[],
                Some(body),
                "Steering the agent",
            )
            .await
    }

    /// Stop the live run (`run_id` defaults to the latest).
    pub async fn cancel(
        &self,
        slot_id: &str,
        agent_id: &str,
        run_id: Option<&str>,
    ) -> Result<CursorCloudCancelled, EngineError> {
        require_segment(slot_id, "slotId")?;
        require_segment(agent_id, "agentId")?;
        let body = run_id.map_or_else(|| json!({}), |run_id| json!({ "runId": run_id }));
        self.target()?
            .json(
                reqwest::Method::POST,
                &["agents", slot_id, agent_id, "cancel"],
                &[],
                Some(body),
                "Stopping the agent",
            )
            .await
    }

    /// The SSE stream of an agent's latest run, after `cursor` when resuming.
    pub async fn agent_stream(
        &self,
        slot_id: &str,
        agent_id: &str,
        cursor: Option<&str>,
    ) -> Result<CursorStream, EngineError> {
        require_segment(slot_id, "slotId")?;
        require_segment(agent_id, "agentId")?;
        let target = self.target()?;
        let query: Vec<(&str, &str)> = cursor
            .filter(|c| !c.is_empty())
            .map(|c| ("cursor", c))
            .into_iter()
            .collect();
        let response = target
            .send(
                &target.stream_http,
                reqwest::Method::GET,
                &["agents", slot_id, agent_id, "stream"],
                &query,
                None,
                "Streaming the agent",
            )
            .await?;
        Ok(CursorStream {
            response,
            buffer: Vec::new(),
            ready: VecDeque::new(),
        })
    }

    // ── bots ────────────────────────────────────────────────────────────────

    pub async fn bots(&self) -> Result<CursorCloudBots, EngineError> {
        self.target()?
            .json(reqwest::Method::GET, &["bots"], &[], None, "Reading Cursor bots")
            .await
    }

    pub async fn create_bot(
        &self,
        request: &CursorCloudCreateBot,
    ) -> Result<CursorCloudCreatedBot, EngineError> {
        require_text(&request.name, "the bot's name")?;
        if let Some(slot) = request.slot_id.as_deref() {
            require_segment(slot, "slotId")?;
        }
        self.target()?
            .json(
                reqwest::Method::POST,
                &["bots"],
                &[],
                Some(to_body(request)?),
                "Creating the Cursor bot",
            )
            .await
    }

    /// Remove a bot from the registry; `remote` deletes it at Cursor too.
    pub async fn delete_bot(
        &self,
        slot_id: &str,
        bot_id: &str,
        remote: bool,
    ) -> Result<CursorCloudBotRemoved, EngineError> {
        require_segment(slot_id, "slotId")?;
        require_segment(bot_id, "botId")?;
        let query: &[(&str, &str)] = if remote { &[("remote", "1")] } else { &[] };
        self.target()?
            .json(
                reqwest::Method::DELETE,
                &["bots", slot_id, bot_id],
                query,
                None,
                "Removing the Cursor bot",
            )
            .await
    }

    /// A bot's entries; `after_updated_seq` reads only what changed since.
    pub async fn bot_entries(
        &self,
        slot_id: &str,
        bot_id: &str,
        after_updated_seq: Option<&str>,
        limit: Option<u32>,
    ) -> Result<CursorCloudBotEntries, EngineError> {
        require_segment(slot_id, "slotId")?;
        require_segment(bot_id, "botId")?;
        let limit = limit.map(|l| l.to_string());
        let mut query: Vec<(&str, &str)> = Vec::new();
        if let Some(after) = after_updated_seq.filter(|a| !a.is_empty()) {
            query.push(("afterUpdatedSeq", after));
        }
        if let Some(limit) = &limit {
            query.push(("limit", limit));
        }
        self.target()?
            .json(
                reqwest::Method::GET,
                &["bots", slot_id, bot_id, "entries"],
                &query,
                None,
                "Reading the bot",
            )
            .await
    }

    pub async fn bot_send(
        &self,
        slot_id: &str,
        bot_id: &str,
        text: &str,
        message_id: Option<&str>,
    ) -> Result<CursorCloudBotSent, EngineError> {
        require_segment(slot_id, "slotId")?;
        require_segment(bot_id, "botId")?;
        require_text(text, "the message")?;
        let mut body = json!({ "text": text });
        if let Some(message_id) = message_id {
            body["messageId"] = json!(message_id);
        }
        self.target()?
            .json(
                reqwest::Method::POST,
                &["bots", slot_id, bot_id, "send"],
                &[],
                Some(body),
                "Sending to the bot",
            )
            .await
    }

    pub async fn bot_interrupt(
        &self,
        slot_id: &str,
        bot_id: &str,
        reason: Option<&str>,
    ) -> Result<(), EngineError> {
        require_segment(slot_id, "slotId")?;
        require_segment(bot_id, "botId")?;
        let body = reason.map_or_else(|| json!({}), |reason| json!({ "reason": reason }));
        let _: Value = self
            .target()?
            .json(
                reqwest::Method::POST,
                &["bots", slot_id, bot_id, "interrupt"],
                &[],
                Some(body),
                "Stopping the bot",
            )
            .await?;
        Ok(())
    }
}

fn catalog_query<'a>(
    slot_id: Option<&'a str>,
    refresh: bool,
) -> Result<Vec<(&'a str, &'a str)>, EngineError> {
    let mut query = Vec::new();
    if let Some(slot) = slot_id.filter(|s| !s.is_empty()) {
        require_segment(slot, "slotId")?;
        query.push(("slotId", slot));
    }
    if refresh {
        query.push(("refresh", "1"));
    }
    Ok(query)
}

fn to_body<T: Serialize>(value: &T) -> Result<Value, EngineError> {
    serde_json::to_value(value).map_err(|e| EngineError::Other(e.to_string()))
}

fn require_text(value: &str, what: &str) -> Result<(), EngineError> {
    if value.trim().is_empty() {
        return Err(EngineError::Other(format!("{what} is empty")));
    }
    Ok(())
}

/// A value interpolated into an edge path: Cursor's own ids (`bc-1.x_y`,
/// numeric session ids) and the edge's slot ids, never one that could add a
/// segment, a query, or climb with `.` / `..`.
fn require_segment(value: &str, what: &str) -> Result<(), EngineError> {
    let ok = !value.is_empty()
        && value.len() <= 256
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'));
    if ok {
        Ok(())
    } else {
        Err(EngineError::Other(format!("malformed {what}")))
    }
}

impl Target {
    /// `{edge}/cursor-cloud/{orgId}/{segments…}?{query}`: every segment
    /// percent-encoded.
    fn url(&self, segments: &[&str], query: &[(&str, &str)]) -> Result<reqwest::Url, EngineError> {
        let mut url = reqwest::Url::parse(&self.edge_url)
            .map_err(|e| EngineError::Other(format!("invalid edge url: {e}")))?;
        {
            let mut path = url
                .path_segments_mut()
                .map_err(|_| EngineError::Other("invalid edge url".into()))?;
            path.pop_if_empty();
            path.push(ROOT);
            path.push(&self.org_id);
            path.extend(segments);
        }
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        Ok(url)
    }

    async fn send(
        &self,
        http: &reqwest::Client,
        method: reqwest::Method,
        segments: &[&str],
        query: &[(&str, &str)],
        body: Option<Value>,
        what: &str,
    ) -> Result<reqwest::Response, EngineError> {
        let url = self.url(segments, query)?;
        let token = self.token.token().await.map_err(token_error)?;
        let mut request = http.request(method, url).bearer_auth(token);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.map_err(|e| {
            EngineError::Other(format!(
                "Couldn't reach Zeron's servers: {}",
                describe_http_error(e)
            ))
        })?;
        let status = response.status().as_u16();
        if (200..300).contains(&status) {
            return Ok(response);
        }
        let bytes = response.bytes().await.unwrap_or_default();
        Err(edge_error(status, &bytes, what))
    }

    async fn json<T: DeserializeOwned>(
        &self,
        method: reqwest::Method,
        segments: &[&str],
        query: &[(&str, &str)],
        body: Option<Value>,
        what: &str,
    ) -> Result<T, EngineError> {
        let response = self.send(&self.http, method, segments, query, body, what).await?;
        let bytes = response.bytes().await.map_err(|e| {
            EngineError::Other(format!(
                "{what}: the reply was cut off: {}",
                describe_http_error(e)
            ))
        })?;
        serde_json::from_slice(&bytes).map_err(|e| {
            EngineError::Other(format!(
                "{what}: unexpected reply from Zeron's servers ({e})"
            ))
        })
    }
}

fn token_error(error: TokenError) -> EngineError {
    EngineError::Other(match error {
        TokenError::SignedOut => UNAVAILABLE.to_string(),
        other => format!("Couldn't refresh your Zeron session: {other}"),
    })
}

/// The edge's `{error, message}` body as text a person can act on: the
/// edge's own `message` is written for users and wins.
fn edge_error(status: u16, body: &[u8], what: &str) -> EngineError {
    #[derive(Deserialize)]
    struct Body {
        #[serde(default)]
        error: Option<String>,
        #[serde(default)]
        message: Option<String>,
    }
    let parsed = serde_json::from_slice::<Body>(body).ok();
    let message = parsed
        .as_ref()
        .and_then(|b| b.message.as_deref())
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_owned);
    let code = parsed.and_then(|b| b.error);
    let text = message.unwrap_or_else(|| match status {
        400 => format!("{what}: the request was rejected."),
        401 => "Your Zeron session expired — sign in again.".into(),
        403 => "This account can't use Cursor Cloud for this workspace.".into(),
        404 => format!("{what}: not found."),
        409 => "Cursor Cloud is busy with another change — try again in a moment.".into(),
        429 => "Too many requests — try again in a moment.".into(),
        501 | 503 => "Cursor Cloud isn't available on this Zeron server yet.".into(),
        status if status >= 500 => {
            format!("{what} failed on Zeron's servers ({status}) — try again.")
        }
        status => format!("{what} failed ({status})."),
    });
    tracing::warn!(status, code = code.as_deref().unwrap_or(""), %what, "cursor cloud: edge refused");
    EngineError::Other(text)
}

// ── the agent stream ────────────────────────────────────────────────────────

/// An open agent stream: [`CursorStream::next`] yields its frames until the
/// edge closes it.
pub struct CursorStream {
    response: reqwest::Response,
    buffer: Vec<u8>,
    ready: VecDeque<CursorCloudStreamFrame>,
}

impl CursorStream {
    /// The next frame; `None` when the stream ended. Frames of a type this
    /// build doesn't know are skipped.
    pub async fn next(&mut self) -> Result<Option<CursorCloudStreamFrame>, EngineError> {
        loop {
            if let Some(frame) = self.ready.pop_front() {
                return Ok(Some(frame));
            }
            let chunk = self.response.chunk().await.map_err(|e| {
                EngineError::Other(format!("The agent stream broke: {}", describe_http_error(e)))
            })?;
            match chunk {
                Some(bytes) => {
                    self.buffer.extend_from_slice(&bytes);
                    self.drain_events();
                }
                None => {
                    // A last event the edge didn't terminate with a blank line.
                    if !self.buffer.is_empty() {
                        self.buffer.extend_from_slice(b"\n\n");
                        self.drain_events();
                    }
                    return Ok(self.ready.pop_front());
                }
            }
        }
    }

    fn drain_events(&mut self) {
        while let Some((end, gap)) = event_end(&self.buffer) {
            let block: Vec<u8> = self.buffer.drain(..end + gap).take(end).collect();
            if let Some(frame) = parse_event(&String::from_utf8_lossy(&block)) {
                self.ready.push_back(frame);
            }
        }
    }
}

/// Where the first complete SSE event in `buffer` ends: its length and the
/// length of the blank-line gap after it.
fn event_end(buffer: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0;
    while i < buffer.len() {
        for gap in [&b"\r\n\r\n"[..], b"\n\n", b"\r\r"] {
            if buffer[i..].starts_with(gap) {
                return Some((i, gap.len()));
            }
        }
        i += 1;
    }
    None
}

/// One event's `data:` lines as a frame; comments and unknown events yield none.
fn parse_event(block: &str) -> Option<CursorCloudStreamFrame> {
    let mut data = String::new();
    for line in block.lines() {
        if let Some(rest) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }
    if data.is_empty() {
        return None;
    }
    match serde_json::from_str(&data) {
        Ok(frame) => Some(frame),
        Err(err) => {
            tracing::debug!(error = %err, "skipping a Cursor stream frame this build can't read");
            None
        }
    }
}

/// The frames of `stream` as an RPC stream: each is the edge's frame as JSON.
/// A stream that breaks ends with one `error` frame (an RPC stream has no
/// other way to say why it stopped).
fn frame_values(stream: CursorStream) -> futures::stream::BoxStream<'static, Value> {
    futures::stream::unfold(Some(stream), |state| async move {
        let mut stream = state?;
        let frame = match stream.next().await {
            Ok(Some(frame)) => frame,
            Ok(None) => return None,
            Err(error) => {
                return Some((
                    serde_json::to_value(CursorCloudStreamFrame::Error {
                        code: "stream".into(),
                        message: error.to_string(),
                        cursor: None,
                    })
                    .unwrap_or(Value::Null),
                    None,
                ));
            }
        };
        let value = serde_json::to_value(&frame).ok()?;
        Some((value, Some(stream)))
    })
    .boxed()
}

// ── RPC surface ─────────────────────────────────────────────────────────────

/// The IPC-only methods this module answers.
pub(crate) fn handles(method: &str) -> bool {
    matches!(
        method,
        methods::CURSOR_CLOUD_ACCOUNTS
            | methods::CURSOR_CLOUD_ADD_ACCOUNT
            | methods::CURSOR_CLOUD_REMOVE_ACCOUNT
            | methods::CURSOR_CLOUD_SYNC
            | methods::CURSOR_CLOUD_MODELS
            | methods::CURSOR_CLOUD_ENVIRONMENTS
            | methods::CURSOR_CLOUD_CREATE_PROJECT
            | methods::CURSOR_CLOUD_CREATE_AGENT
            | methods::CURSOR_CLOUD_BOTS
            | methods::CURSOR_CLOUD_CREATE_BOT
            | methods::CURSOR_CLOUD_DELETE_BOT
            | methods::CURSOR_CLOUD_TRANSCRIPT
            | methods::CURSOR_CLOUD_SEND
            | methods::CURSOR_CLOUD_STEER
            | methods::CURSOR_CLOUD_CANCEL
            | methods::CURSOR_CLOUD_WATCH_AGENT_STREAM
            | methods::CURSOR_CLOUD_BOT_ENTRIES
            | methods::CURSOR_CLOUD_BOT_SEND
            | methods::CURSOR_CLOUD_BOT_INTERRUPT
    )
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct CatalogParams {
    #[serde(default)]
    slot_id: Option<String>,
    #[serde(default)]
    refresh: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SlotParams {
    slot_id: String,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct SyncParams {
    #[serde(default)]
    slot_id: Option<String>,
    #[serde(default)]
    force: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeleteBotParams {
    slot_id: String,
    bot_id: String,
    #[serde(default)]
    remote: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentParams {
    slot_id: String,
    agent_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentSendParams {
    slot_id: String,
    agent_id: String,
    #[serde(flatten)]
    request: CursorCloudSend,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentSteerParams {
    slot_id: String,
    agent_id: String,
    prompt: String,
    #[serde(default)]
    run_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentRunParams {
    slot_id: String,
    agent_id: String,
    #[serde(default)]
    run_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentStreamParams {
    slot_id: String,
    agent_id: String,
    #[serde(default)]
    cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BotEntriesParams {
    slot_id: String,
    bot_id: String,
    #[serde(default)]
    after_updated_seq: Option<String>,
    #[serde(default)]
    limit: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BotSendParams {
    slot_id: String,
    bot_id: String,
    text: String,
    #[serde(default)]
    message_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BotInterruptParams {
    slot_id: String,
    bot_id: String,
    #[serde(default)]
    reason: Option<String>,
}

/// `{}`-shaped params may arrive as `null` (the frame omits them).
fn params<T: DeserializeOwned>(params: Value) -> Result<T, RpcError> {
    parse_params(if params.is_null() { json!({}) } else { params })
}

fn failed(error: EngineError) -> RpcError {
    RpcError::Failed(error.to_string())
}

/// Answer one Cursor Cloud method for this runtime's user.
pub(crate) async fn dispatch(
    client: CursorCloudClient,
    method: &str,
    raw: Value,
) -> Result<RpcReply, RpcError> {
    match method {
        methods::CURSOR_CLOUD_ACCOUNTS => RpcReply::value(&client.accounts().await.map_err(failed)?),
        methods::CURSOR_CLOUD_ADD_ACCOUNT => {
            let p: CursorCloudAddAccount = params(raw)?;
            RpcReply::value(
                &client
                    .add_account(&p.api_key, p.label.as_deref())
                    .await
                    .map_err(failed)?,
            )
        }
        methods::CURSOR_CLOUD_REMOVE_ACCOUNT => {
            let p: SlotParams = params(raw)?;
            RpcReply::value(&client.remove_account(&p.slot_id).await.map_err(failed)?)
        }
        methods::CURSOR_CLOUD_SYNC => {
            let p: SyncParams = params(raw)?;
            RpcReply::value(
                &client
                    .sync(p.slot_id.as_deref().filter(|s| !s.is_empty()), p.force)
                    .await
                    .map_err(failed)?,
            )
        }
        methods::CURSOR_CLOUD_MODELS => {
            let p: CatalogParams = params(raw)?;
            RpcReply::value(&client.models(p.slot_id.as_deref(), p.refresh).await.map_err(failed)?)
        }
        methods::CURSOR_CLOUD_ENVIRONMENTS => {
            let p: CatalogParams = params(raw)?;
            RpcReply::value(
                &client
                    .environments(p.slot_id.as_deref(), p.refresh)
                    .await
                    .map_err(failed)?,
            )
        }
        methods::CURSOR_CLOUD_CREATE_PROJECT => {
            let p: CursorCloudCreateProject = params(raw)?;
            RpcReply::value(&client.create_project(&p).await.map_err(failed)?)
        }
        methods::CURSOR_CLOUD_CREATE_AGENT => {
            let p: CursorCloudCreateAgent = params(raw)?;
            RpcReply::value(&client.create_agent(&p).await.map_err(failed)?)
        }
        methods::CURSOR_CLOUD_BOTS => RpcReply::value(&client.bots().await.map_err(failed)?),
        methods::CURSOR_CLOUD_CREATE_BOT => {
            let p: CursorCloudCreateBot = params(raw)?;
            RpcReply::value(&client.create_bot(&p).await.map_err(failed)?)
        }
        methods::CURSOR_CLOUD_DELETE_BOT => {
            let p: DeleteBotParams = params(raw)?;
            RpcReply::value(
                &client
                    .delete_bot(&p.slot_id, &p.bot_id, p.remote)
                    .await
                    .map_err(failed)?,
            )
        }
        methods::CURSOR_CLOUD_TRANSCRIPT => {
            let p: AgentParams = params(raw)?;
            RpcReply::value(&client.transcript(&p.slot_id, &p.agent_id).await.map_err(failed)?)
        }
        methods::CURSOR_CLOUD_SEND => {
            let p: AgentSendParams = params(raw)?;
            RpcReply::value(
                &client
                    .send(&p.slot_id, &p.agent_id, &p.request)
                    .await
                    .map_err(failed)?,
            )
        }
        methods::CURSOR_CLOUD_STEER => {
            let p: AgentSteerParams = params(raw)?;
            RpcReply::value(
                &client
                    .steer(&p.slot_id, &p.agent_id, &p.prompt, p.run_id.as_deref())
                    .await
                    .map_err(failed)?,
            )
        }
        methods::CURSOR_CLOUD_CANCEL => {
            let p: AgentRunParams = params(raw)?;
            RpcReply::value(
                &client
                    .cancel(&p.slot_id, &p.agent_id, p.run_id.as_deref())
                    .await
                    .map_err(failed)?,
            )
        }
        methods::CURSOR_CLOUD_WATCH_AGENT_STREAM => {
            let p: AgentStreamParams = params(raw)?;
            // Connect first: a refusal (a bad slot, signed out) fails the call
            // rather than arriving as a frame.
            let stream = client
                .agent_stream(&p.slot_id, &p.agent_id, p.cursor.as_deref())
                .await
                .map_err(failed)?;
            Ok(RpcReply::Stream(frame_values(stream)))
        }
        methods::CURSOR_CLOUD_BOT_ENTRIES => {
            let p: BotEntriesParams = params(raw)?;
            RpcReply::value(
                &client
                    .bot_entries(&p.slot_id, &p.bot_id, p.after_updated_seq.as_deref(), p.limit)
                    .await
                    .map_err(failed)?,
            )
        }
        methods::CURSOR_CLOUD_BOT_SEND => {
            let p: BotSendParams = params(raw)?;
            RpcReply::value(
                &client
                    .bot_send(&p.slot_id, &p.bot_id, &p.text, p.message_id.as_deref())
                    .await
                    .map_err(failed)?,
            )
        }
        methods::CURSOR_CLOUD_BOT_INTERRUPT => {
            let p: BotInterruptParams = params(raw)?;
            client
                .bot_interrupt(&p.slot_id, &p.bot_id, p.reason.as_deref())
                .await
                .map_err(failed)?;
            RpcReply::value(&json!({}))
        }
        other => Err(RpcError::UnknownMethod(other.into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[derive(Debug, Clone)]
    struct Recorded {
        method: String,
        target: String,
        authorization: Option<String>,
        body: Value,
    }

    /// `(status, content-type, body)`.
    type Reply = (u16, &'static str, String);
    type Route = fn(&str, &str, &Value) -> Reply;

    fn json_reply(status: u16, body: Value) -> Reply {
        (status, "application/json", body.to_string())
    }

    /// A tiny HTTP/1.1 edge: one request per connection, answered by `route`.
    struct MockEdge {
        url: String,
        requests: Arc<Mutex<Vec<Recorded>>>,
    }

    impl MockEdge {
        async fn start(route: Route) -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let requests = Arc::new(Mutex::new(Vec::new()));
            let log = requests.clone();
            tokio::spawn(async move {
                while let Ok((mut stream, _)) = listener.accept().await {
                    let log = log.clone();
                    tokio::spawn(async move {
                        let mut raw = Vec::new();
                        let mut chunk = [0u8; 4096];
                        let header_end = loop {
                            let Ok(n) = stream.read(&mut chunk).await else {
                                return;
                            };
                            if n == 0 {
                                return;
                            }
                            raw.extend_from_slice(&chunk[..n]);
                            if let Some(at) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                                break at + 4;
                            }
                        };
                        let head = String::from_utf8_lossy(&raw[..header_end]).to_string();
                        let mut lines = head.lines();
                        let mut request_line = lines.next().unwrap_or("").split_whitespace();
                        let method = request_line.next().unwrap_or("").to_string();
                        let target = request_line.next().unwrap_or("").to_string();
                        let mut length = 0usize;
                        let mut authorization = None;
                        for line in lines {
                            if let Some((name, value)) = line.split_once(':') {
                                let value = value.trim();
                                if name.eq_ignore_ascii_case("content-length") {
                                    length = value.parse().unwrap_or(0);
                                } else if name.eq_ignore_ascii_case("authorization") {
                                    authorization = Some(value.to_string());
                                }
                            }
                        }
                        while raw.len() < header_end + length {
                            let Ok(n) = stream.read(&mut chunk).await else {
                                return;
                            };
                            if n == 0 {
                                break;
                            }
                            raw.extend_from_slice(&chunk[..n]);
                        }
                        let body = serde_json::from_slice(&raw[header_end..]).unwrap_or(Value::Null);
                        let (status, content_type, reply) = route(&method, &target, &body);
                        log.lock().unwrap().push(Recorded {
                            method,
                            target,
                            authorization,
                            body,
                        });
                        let response = format!(
                            "HTTP/1.1 {status} X\r\ncontent-type: {content_type}\r\n\
                             content-length: {}\r\nconnection: close\r\n\r\n{reply}",
                            reply.len()
                        );
                        let _ = stream.write_all(response.as_bytes()).await;
                        let _ = stream.shutdown().await;
                    });
                }
            });
            Self { url, requests }
        }

        fn client(&self, org: &str) -> CursorCloudClient {
            CursorCloudClient::new(
                self.url.clone(),
                org,
                Arc::new(zeron_rpc::StaticToken("user-bearer".into())),
            )
        }

        fn requests(&self) -> Vec<Recorded> {
            self.requests.lock().unwrap().clone()
        }
    }

    const SLOT: &str = "kabc123456";

    fn account() -> Value {
        json!({"slotId": SLOT, "label": "Work", "email": "dev@example.com", "apiKeyName": "zeron",
            "createdAt": 1, "lastSyncAt": 5, "lastError": null, "keyStorage": "encrypted",
            "synced": {"projects": 1, "agents": 2, "bots": 1}})
    }

    fn bot_view() -> Value {
        json!({"id": format!("cursor-bot:{SLOT}:77"), "slotId": SLOT, "botId": "77", "name": "Reviewer",
            "provider": "cursor-grokbot", "status": "idle", "accountEmail": "dev@example.com",
            "createdAt": 1, "updatedAt": 2})
    }

    fn edge(method: &str, target: &str, body: &Value) -> Reply {
        let (path, _) = target.split_once('?').unwrap_or((target, ""));
        match (method, path) {
            ("GET", "/cursor-cloud/org_1/accounts") => {
                json_reply(200, json!({"maxAccounts": 16, "accounts": [account()]}))
            }
            ("POST", "/cursor-cloud/org_1/accounts") => {
                if body["apiKey"] == "crsr_bad" {
                    return json_reply(
                        401,
                        json!({"error": "invalid_api_key", "message": "Cursor didn't accept that API key."}),
                    );
                }
                json_reply(201, json!({"account": account(), "deduplicated": false}))
            }
            ("DELETE", "/cursor-cloud/org_1/accounts/kabc123456") => {
                json_reply(200, json!({"removed": true, "tombstonesPending": 0}))
            }
            ("POST", "/cursor-cloud/org_1/sync") => json_reply(
                200,
                json!({"results": [{"slotId": SLOT, "projects": 1, "agents": 2, "bots": 1,
                    "upserted": 4, "deleted": 0}]}),
            ),
            ("GET", "/cursor-cloud/org_1/models") => json_reply(
                200,
                json!({"slots": [{"slotId": SLOT, "items": [{"id": "composer-2", "displayName": "Composer 2"}]}]}),
            ),
            ("GET", "/cursor-cloud/org_1/environments") => {
                json_reply(200, json!({"slots": [{"slotId": SLOT, "items": [{"id": "env_1", "name": "Default"}]}]}))
            }
            ("POST", "/cursor-cloud/org_1/projects") => json_reply(
                201,
                json!({"slotId": SLOT, "project": {"id": "proj_1", "name": "Billing", "status": "ACTIVE"},
                    "spaceId": format!("cursor-proj:{SLOT}:proj_1"), "synced": true}),
            ),
            ("POST", "/cursor-cloud/org_1/agents") => json_reply(
                201,
                json!({"slotId": SLOT, "agent": {"id": "bc-1", "status": "ACTIVE"},
                    "chatId": format!("cursor-agent:{SLOT}:bc-1"),
                    "spaceId": format!("cursor-inbox:{SLOT}"), "synced": true}),
            ),
            ("GET", "/cursor-cloud/org_1/bots") => json_reply(200, json!({"bots": [bot_view()]})),
            ("POST", "/cursor-cloud/org_1/bots") => {
                json_reply(201, json!({"bot": bot_view(), "created": true, "synced": true}))
            }
            ("DELETE", "/cursor-cloud/org_1/bots/kabc123456/77") => {
                json_reply(200, json!({"removed": true, "remote": target.contains("remote=1")}))
            }
            ("GET", "/cursor-cloud/org_1/agents/kabc123456/bc-1.x/transcript") => json_reply(
                200,
                json!({"slotId": SLOT, "agentId": "bc-1.x", "status": "ACTIVE",
                    "messages": [{"id": "m1", "role": "user", "text": "hi"},
                                 {"id": "m2", "role": "assistant", "text": "hello"}],
                    "runs": [{"id": "r1", "status": "RUNNING", "active": true}]}),
            ),
            ("POST", "/cursor-cloud/org_1/agents/kabc123456/bc-1.x/send") => {
                json_reply(201, json!({"slotId": SLOT, "agentId": "bc-1.x", "run": {"id": "r2", "status": "RUNNING", "active": true}}))
            }
            ("POST", "/cursor-cloud/org_1/agents/kabc123456/bc-1.x/steer") => {
                json_reply(200, json!({"runId": "r1", "delivery": "steered"}))
            }
            ("POST", "/cursor-cloud/org_1/agents/kabc123456/bc-1.x/cancel") => {
                json_reply(200, json!({"runId": "r1", "cancelled": true}))
            }
            ("GET", "/cursor-cloud/org_1/agents/kabc123456/bc-1.x/stream") => (
                200,
                "text/event-stream",
                concat!(
                    "id: c1\nevent: assistant\ndata: {\"type\":\"assistant\",\"text\":\"hel\",\"cursor\":\"c1\"}\n\n",
                    ": hb\n\n",
                    "event: widget\ndata: {\"type\":\"widget\"}\n\n",
                    "data: {\"type\":\"assistant\",\"text\":\"lo\",\"cursor\":\"c2\"}\n\n",
                    "data: {\"type\":\"done\",\"cursor\":\"c3\"}\n\n",
                )
                .to_string(),
            ),
            ("GET", "/cursor-cloud/org_1/bots/kabc123456/77/entries") => json_reply(
                200,
                json!({"slotId": SLOT, "botId": "77", "cursor": "9007199254740993",
                    "entries": [{"seq": "9007199254740993", "updatedSeq": "9007199254740993",
                        "kind": "message", "role": "assistant", "text": "done"}],
                    "turn": {"idle": true, "inFlight": false, "queued": 0, "state": "idle"}}),
            ),
            ("POST", "/cursor-cloud/org_1/bots/kabc123456/77/send") => {
                json_reply(202, json!({"messageId": "mid-1", "delivery": "queued"}))
            }
            ("POST", "/cursor-cloud/org_1/bots/kabc123456/77/interrupt") => json_reply(200, json!({"ok": true})),
            _ => json_reply(404, json!({"error": "not_found", "message": "Not found."})),
        }
    }

    #[tokio::test]
    async fn accounts_sync_and_catalogs_act_as_the_user_against_the_org_route() {
        let edge = MockEdge::start(edge).await;
        let client = edge.client("org_1");

        let accounts = client.accounts().await.unwrap();
        assert_eq!(accounts.accounts[0].display_name(), "Work");
        assert_eq!(accounts.max_accounts, 16);

        let added = client.add_account("  crsr_ok  ", Some(" Work ")).await.unwrap();
        assert_eq!(added.account.slot_id, SLOT);
        assert!(client.remove_account(SLOT).await.unwrap().removed);
        let synced = client.sync(Some(SLOT), true).await.unwrap();
        assert_eq!(synced.results[0].upserted, 4);
        client.sync(None, false).await.unwrap();
        assert_eq!(client.models(Some(SLOT), true).await.unwrap().slots[0].items[0].id, "composer-2");
        assert_eq!(client.environments(None, false).await.unwrap().slots[0].items[0].id, "env_1");

        let requests = edge.requests();
        assert!(requests.iter().all(|r| r.authorization.as_deref() == Some("Bearer user-bearer")));
        let add = requests.iter().find(|r| r.method == "POST" && r.target.ends_with("/accounts")).unwrap();
        assert_eq!(add.body, json!({"apiKey": "crsr_ok", "label": "Work"}), "the key is trimmed, the label kept");
        let forced = requests.iter().filter(|r| r.target.ends_with("/sync")).collect::<Vec<_>>();
        assert_eq!(forced[0].body, json!({"slotId": SLOT, "force": true}));
        assert_eq!(forced[1].body, json!({}), "an unforced sync of every account sends no fields");
        assert!(requests.iter().any(|r| r.target == "/cursor-cloud/org_1/models?slotId=kabc123456&refresh=1"));
        assert!(requests.iter().any(|r| r.target == "/cursor-cloud/org_1/environments"));
    }

    #[tokio::test]
    async fn projects_agents_and_bots_are_created_and_removed() {
        let edge = MockEdge::start(edge).await;
        let client = edge.client("org_1");

        let project = client
            .create_project(&CursorCloudCreateProject {
                slot_id: Some(SLOT.into()),
                name: Some("Billing".into()),
                prompt: Some("start".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(project.space_id, format!("cursor-proj:{SLOT}:proj_1"));
        let agent = client
            .create_agent(&CursorCloudCreateAgent {
                prompt: Some("fix it".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(agent.chat_id, format!("cursor-agent:{SLOT}:bc-1"));

        assert_eq!(client.bots().await.unwrap().bots[0].bot_id, "77");
        let created = client
            .create_bot(&CursorCloudCreateBot {
                slot_id: Some(SLOT.into()),
                name: "Reviewer".into(),
                description: None,
            })
            .await
            .unwrap();
        assert!(created.created);
        assert!(client.delete_bot(SLOT, "77", true).await.unwrap().remote);
        assert!(!client.delete_bot(SLOT, "77", false).await.unwrap().remote);
        assert!(
            client
                .create_bot(&CursorCloudCreateBot { name: "  ".into(), ..Default::default() })
                .await
                .is_err(),
            "a nameless bot never reaches the edge"
        );

        let requests = edge.requests();
        let created = requests.iter().find(|r| r.method == "POST" && r.target.ends_with("/projects")).unwrap();
        assert_eq!(created.body, json!({"slotId": SLOT, "name": "Billing", "prompt": "start"}));
        assert!(requests.iter().any(|r| r.method == "DELETE" && r.target == "/cursor-cloud/org_1/bots/kabc123456/77?remote=1"));
    }

    #[tokio::test]
    async fn an_agent_is_read_driven_and_streamed_through_its_routes() {
        let edge = MockEdge::start(edge).await;
        let client = edge.client("org_1");

        let transcript = client.transcript(SLOT, "bc-1.x").await.unwrap();
        assert_eq!(transcript.messages.len(), 2);
        assert!(transcript.active_run().is_some());

        let sent = client
            .send(SLOT, "bc-1.x", &CursorCloudSend { prompt: "go".into(), ..Default::default() })
            .await
            .unwrap();
        assert_eq!(sent.run.unwrap().id, "r2");
        assert_eq!(client.steer(SLOT, "bc-1.x", "and more", Some("r1")).await.unwrap().delivery, "steered");
        assert!(client.cancel(SLOT, "bc-1.x", None).await.unwrap().cancelled);
        assert!(client.send(SLOT, "bc-1.x", &CursorCloudSend::default()).await.is_err());

        let mut stream = client.agent_stream(SLOT, "bc-1.x", Some("c0")).await.unwrap();
        let mut frames = Vec::new();
        while let Some(frame) = stream.next().await.unwrap() {
            frames.push(frame);
        }
        assert_eq!(
            frames,
            [
                CursorCloudStreamFrame::Assistant { text: "hel".into(), cursor: Some("c1".into()) },
                CursorCloudStreamFrame::Assistant { text: "lo".into(), cursor: Some("c2".into()) },
                CursorCloudStreamFrame::Done { cursor: Some("c3".into()) },
            ],
            "comments and unknown frame types are skipped"
        );

        let requests = edge.requests();
        assert!(requests.iter().any(|r| r.target == "/cursor-cloud/org_1/agents/kabc123456/bc-1.x/stream?cursor=c0"));
        let steer = requests.iter().find(|r| r.target.ends_with("/steer")).unwrap();
        assert_eq!(steer.body, json!({"prompt": "and more", "runId": "r1"}));
        let send = requests.iter().find(|r| r.target.ends_with("/send")).unwrap();
        assert_eq!(send.body, json!({"prompt": "go"}));
    }

    #[tokio::test]
    async fn a_bot_is_read_and_driven_through_its_routes() {
        let edge = MockEdge::start(edge).await;
        let client = edge.client("org_1");

        let entries = client.bot_entries(SLOT, "77", Some("5"), Some(50)).await.unwrap();
        assert_eq!(entries.cursor, "9007199254740993", "sequence numbers stay decimal strings");
        assert!(entries.turn.is_idle());
        let sent = client.bot_send(SLOT, "77", "hello", Some("mid-1")).await.unwrap();
        assert_eq!(sent.message_id.as_deref(), Some("mid-1"));
        client.bot_interrupt(SLOT, "77", Some("user")).await.unwrap();
        assert!(client.bot_send(SLOT, "77", " ", None).await.is_err());

        let requests = edge.requests();
        assert!(requests.iter().any(|r| r.target == "/cursor-cloud/org_1/bots/kabc123456/77/entries?afterUpdatedSeq=5&limit=50"));
        let send = requests.iter().find(|r| r.target.ends_with("/send")).unwrap();
        assert_eq!(send.body, json!({"text": "hello", "messageId": "mid-1"}));
        let interrupt = requests.iter().find(|r| r.target.ends_with("/interrupt")).unwrap();
        assert_eq!(interrupt.body, json!({"reason": "user"}));
    }

    #[tokio::test]
    async fn the_edges_own_words_reach_the_caller() {
        let edge = MockEdge::start(edge).await;
        let client = edge.client("org_1");
        let error = client.add_account("crsr_bad", None).await.unwrap_err();
        assert_eq!(error.to_string(), "Cursor didn't accept that API key.");
        let missing = edge.client("org_gone").accounts().await.unwrap_err();
        assert!(missing.to_string().contains("Not found"), "{missing}");
    }

    #[tokio::test]
    async fn unavailable_runtimes_and_malformed_ids_never_reach_the_network() {
        let edge = MockEdge::start(edge).await;
        for client in [
            CursorCloudClient::unavailable(),
            CursorCloudClient::new(
                edge.url.clone(),
                "  ",
                Arc::new(zeron_rpc::StaticToken("t".into())),
            ),
        ] {
            assert!(!client.is_available());
            let error = client.accounts().await.unwrap_err();
            assert!(error.to_string().contains("sign"), "{error}");
            assert!(client.bots().await.is_err());
            assert!(client.add_account("crsr_x", None).await.is_err());
        }
        let client = edge.client("org_1");
        for bad in ["", "..", "a/b", "a?b", "a b", "a#b"] {
            assert!(client.transcript(bad, "bc-1").await.is_err(), "{bad:?}");
            assert!(client.transcript(SLOT, bad).await.is_err(), "{bad:?}");
            assert!(client.bot_entries(SLOT, bad, None, None).await.is_err(), "{bad:?}");
        }
        assert!(edge.requests().is_empty());
    }

    #[tokio::test]
    async fn the_rpc_handlers_decode_params_and_reply_with_the_wire_types() {
        let edge = MockEdge::start(edge).await;
        let call = |method: &'static str, params: Value| {
            let client = edge.client("org_1");
            async move {
                match dispatch(client, method, params).await? {
                    RpcReply::Value(value) => Ok::<Value, RpcError>(value),
                    RpcReply::Stream(_) => panic!("{method} streams"),
                }
            }
        };

        let accounts = call(methods::CURSOR_CLOUD_ACCOUNTS, Value::Null).await.unwrap();
        assert_eq!(accounts["accounts"][0]["slotId"], SLOT);
        assert!(
            !accounts.to_string().contains("crsr_"),
            "no reply carries a Cursor API key"
        );
        let added = call(
            methods::CURSOR_CLOUD_ADD_ACCOUNT,
            json!({"apiKey": "crsr_ok", "label": "Work"}),
        )
        .await
        .unwrap();
        assert_eq!(added["account"]["email"], "dev@example.com");
        let refused = call(methods::CURSOR_CLOUD_ADD_ACCOUNT, json!({"apiKey": "crsr_bad"}))
            .await
            .unwrap_err();
        assert!(matches!(&refused, RpcError::Failed(m) if m == "Cursor didn't accept that API key."), "{refused:?}");
        assert!(matches!(
            call(methods::CURSOR_CLOUD_ADD_ACCOUNT, json!({})).await,
            Err(RpcError::BadParams(_))
        ));
        let removed = call(methods::CURSOR_CLOUD_REMOVE_ACCOUNT, json!({"slotId": SLOT})).await.unwrap();
        assert_eq!(removed["removed"], true);
        let synced = call(methods::CURSOR_CLOUD_SYNC, json!({"slotId": SLOT, "force": true})).await.unwrap();
        assert_eq!(synced["results"][0]["bots"], 1);
        assert_eq!(
            call(methods::CURSOR_CLOUD_MODELS, json!({"refresh": true})).await.unwrap()["slots"][0]["items"][0]["id"],
            "composer-2"
        );
        assert_eq!(
            call(methods::CURSOR_CLOUD_ENVIRONMENTS, json!({})).await.unwrap()["slots"][0]["items"][0]["name"],
            "Default"
        );
        let project = call(methods::CURSOR_CLOUD_CREATE_PROJECT, json!({"name": "Billing", "repoUrl": "x"})).await.unwrap();
        assert_eq!(project["project"]["id"], "proj_1");
        let agent = call(methods::CURSOR_CLOUD_CREATE_AGENT, json!({"prompt": "go"})).await.unwrap();
        assert_eq!(agent["chatId"], format!("cursor-agent:{SLOT}:bc-1"));
        assert_eq!(call(methods::CURSOR_CLOUD_BOTS, json!({})).await.unwrap()["bots"][0]["botId"], "77");
        let bot = call(methods::CURSOR_CLOUD_CREATE_BOT, json!({"name": "Reviewer"})).await.unwrap();
        assert_eq!(bot["created"], true);
        let deleted = call(methods::CURSOR_CLOUD_DELETE_BOT, json!({"slotId": SLOT, "botId": "77", "remote": true})).await.unwrap();
        assert_eq!(deleted["remote"], true);

        let agent_ids = json!({"slotId": SLOT, "agentId": "bc-1.x"});
        let transcript = call(methods::CURSOR_CLOUD_TRANSCRIPT, agent_ids.clone()).await.unwrap();
        assert_eq!(transcript["messages"][1]["text"], "hello");
        let sent = call(methods::CURSOR_CLOUD_SEND, json!({"slotId": SLOT, "agentId": "bc-1.x", "prompt": "go", "mode": "plan"}))
            .await
            .unwrap();
        assert_eq!(sent["run"]["id"], "r2");
        let steered = call(methods::CURSOR_CLOUD_STEER, json!({"slotId": SLOT, "agentId": "bc-1.x", "prompt": "more"}))
            .await
            .unwrap();
        assert_eq!(steered["delivery"], "steered");
        assert_eq!(call(methods::CURSOR_CLOUD_CANCEL, agent_ids).await.unwrap()["cancelled"], true);

        let entries = call(methods::CURSOR_CLOUD_BOT_ENTRIES, json!({"slotId": SLOT, "botId": "77"})).await.unwrap();
        assert_eq!(entries["turn"]["state"], "idle");
        let bot_sent = call(methods::CURSOR_CLOUD_BOT_SEND, json!({"slotId": SLOT, "botId": "77", "text": "hi"}))
            .await
            .unwrap();
        assert_eq!(bot_sent["messageId"], "mid-1");
        assert_eq!(
            call(methods::CURSOR_CLOUD_BOT_INTERRUPT, json!({"slotId": SLOT, "botId": "77"})).await.unwrap(),
            json!({})
        );

        let requests = edge.requests();
        let send = requests.iter().find(|r| r.target.ends_with("/agents/kabc123456/bc-1.x/send")).unwrap();
        assert_eq!(send.body, json!({"prompt": "go", "mode": "plan"}));
        let project = requests.iter().find(|r| r.target.ends_with("/projects")).unwrap();
        assert_eq!(project.body["repoUrl"], "x", "fields Cursor owns ride through");
        assert!(requests.iter().all(|r| r.authorization.as_deref() == Some("Bearer user-bearer")));
    }

    #[tokio::test]
    async fn watching_an_agent_forwards_the_edges_frames_resumed_from_the_cursor() {
        let edge = MockEdge::start(edge).await;
        let reply = dispatch(
            edge.client("org_1"),
            methods::CURSOR_CLOUD_WATCH_AGENT_STREAM,
            json!({"slotId": SLOT, "agentId": "bc-1.x", "cursor": "c0"}),
        )
        .await
        .unwrap();
        let RpcReply::Stream(stream) = reply else {
            panic!("a watch streams");
        };
        let frames: Vec<Value> = stream.collect().await;
        assert_eq!(
            frames,
            [
                json!({"type": "assistant", "text": "hel", "cursor": "c1"}),
                json!({"type": "assistant", "text": "lo", "cursor": "c2"}),
                json!({"type": "done", "cursor": "c3"}),
            ]
        );
        assert!(
            edge.requests()
                .iter()
                .any(|r| r.target == "/cursor-cloud/org_1/agents/kabc123456/bc-1.x/stream?cursor=c0")
        );

        // A refusal fails the call; it never arrives as a frame.
        let refused = dispatch(
            edge.client("org_1"),
            methods::CURSOR_CLOUD_WATCH_AGENT_STREAM,
            json!({"slotId": "kmissing000", "agentId": "bc-1.x"}),
        )
        .await;
        assert!(matches!(refused, Err(RpcError::Failed(_))));
        // And an unavailable runtime fails every method, streams included.
        for method in [methods::CURSOR_CLOUD_ACCOUNTS, methods::CURSOR_CLOUD_WATCH_AGENT_STREAM] {
            let refused = dispatch(
                CursorCloudClient::unavailable(),
                method,
                json!({"slotId": SLOT, "agentId": "bc-1.x"}),
            )
            .await;
            assert!(matches!(&refused, Err(RpcError::Failed(m)) if m.contains("sign")), "{method}");
        }
    }

    #[test]
    fn this_module_answers_exactly_the_cursor_cloud_methods() {
        for method in [
            methods::CURSOR_CLOUD_ACCOUNTS,
            methods::CURSOR_CLOUD_WATCH_AGENT_STREAM,
            methods::CURSOR_CLOUD_BOT_INTERRUPT,
        ] {
            assert!(handles(method), "{method}");
            assert!(zeron_rpc::local_only(method), "{method}");
        }
        assert!(!handles(methods::WATCH_BOTS));
        assert!(!handles(methods::CLOUD_STATUS));
    }
}

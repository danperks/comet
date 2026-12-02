//! Cursor Cloud through Zeron's edge: `{edge}/cursor-cloud/{org}/…`.
//!
//! The edge holds the person's Cursor API keys and talks to Cursor; the
//! client only ever sends its own bearer. Accounts, catalogs, creating
//! projects / agents / bots, and the live agent and bot routes are here; a
//! Cursor chat or bot opened as a session is driven by [`session`].
//!
//! Errors are the edge's `{error, message}` bodies, in words a person can
//! act on ([`crate::cloud::edge_error`]).

pub(crate) mod session;

use std::sync::OnceLock;
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use zeron_proto::cursor_cloud::{
    CursorCloudAccounts, CursorCloudAddAccount, CursorCloudAddedAccount, CursorCloudBotEntries,
    CursorCloudBotRemoved, CursorCloudBotSent, CursorCloudBots, CursorCloudCancelled,
    CursorCloudCreateAgent, CursorCloudCreateBot, CursorCloudCreateProject, CursorCloudCreatedAgent,
    CursorCloudCreatedBot, CursorCloudCreatedProject, CursorCloudEnvironments, CursorCloudModels,
    CursorCloudRemoved, CursorCloudSend, CursorCloudSent, CursorCloudSteered, CursorCloudStreamFrame,
    CursorCloudSyncRequest, CursorCloudSyncResults, CursorCloudTranscript,
};

use crate::client::{Client, ClientInner};
use crate::error::{ClientError, Result};

/// The edge route root.
const ROOT: &str = "cursor-cloud";

/// A long-lived stream's read gap: the edge sends heartbeats well inside it.
const STREAM_READ_TIMEOUT: Duration = Duration::from_secs(120);

/// No total timeout (a run streams for as long as it runs), but a dead
/// connection still ends: nothing — not even a heartbeat — for two minutes.
fn stream_http() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(STREAM_READ_TIMEOUT)
            .build()
            .expect("reqwest client")
    })
}

impl ClientInner {
    /// `{edge}/cursor-cloud/{org}/{segments…}?{query}`.
    fn cursor_url(&self, segments: &[&str], query: &[(&str, &str)]) -> Result<reqwest::Url> {
        let live = self
            .live()
            .ok_or_else(|| ClientError::Unsupported("Cursor Cloud needs an account.".into()))?;
        let mut url = reqwest::Url::parse(&live.edge)
            .map_err(|e| ClientError::Internal(format!("invalid edge url: {e}")))?;
        {
            let mut path = url
                .path_segments_mut()
                .map_err(|_| ClientError::Internal("invalid edge url".into()))?;
            path.pop_if_empty();
            path.push(ROOT);
            path.push(self.credentials.org_id());
            path.extend(segments);
        }
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        Ok(url)
    }

    async fn cursor_send(
        &self,
        http: &reqwest::Client,
        method: reqwest::Method,
        segments: &[&str],
        query: &[(&str, &str)],
        body: Option<Value>,
        what: &str,
    ) -> Result<reqwest::Response> {
        let url = self.cursor_url(segments, query)?;
        let token = self.tokens.bearer().await?;
        let mut request = http.request(method, url).bearer_auth(token);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.map_err(|e| {
            ClientError::Network(format!("Couldn't reach Zeron's servers: {e}"))
        })?;
        let status = response.status().as_u16();
        if (200..300).contains(&status) {
            return Ok(response);
        }
        let bytes = response.bytes().await.unwrap_or_default();
        Err(crate::cloud::edge_error(status, &bytes, what))
    }

    /// One JSON call: the reply decoded as `T`.
    pub(crate) async fn cursor_json<T: DeserializeOwned>(
        &self,
        method: reqwest::Method,
        segments: &[&str],
        query: &[(&str, &str)],
        body: Option<Value>,
        what: &str,
    ) -> Result<T> {
        let response = self
            .cursor_send(crate::auth::http(), method, segments, query, body, what)
            .await?;
        let bytes = response.bytes().await.map_err(|e| {
            ClientError::Network(format!("{what}: the reply was cut off: {e}"))
        })?;
        serde_json::from_slice(&bytes).map_err(|e| {
            ClientError::HostError(format!(
                "{what}: unexpected reply from Zeron's servers ({e})"
            ))
        })
    }

    /// The SSE stream of an agent's latest run, from `cursor` when resuming.
    pub(crate) async fn cursor_stream(
        &self,
        slot: &str,
        agent_id: &str,
        cursor: Option<&str>,
    ) -> Result<CursorStream> {
        let query: Vec<(&str, &str)> = cursor.map(|c| ("cursor", c)).into_iter().collect();
        let response = self
            .cursor_send(
                stream_http(),
                reqwest::Method::GET,
                &["agents", slot, agent_id, "stream"],
                &query,
                None,
                "Streaming the agent",
            )
            .await?;
        Ok(CursorStream {
            response,
            buffer: Vec::new(),
            ready: std::collections::VecDeque::new(),
        })
    }
}

/// An open agent stream: [`CursorStream::next`] yields its frames until the
/// edge closes it.
pub struct CursorStream {
    response: reqwest::Response,
    buffer: Vec<u8>,
    ready: std::collections::VecDeque<CursorCloudStreamFrame>,
}

impl std::fmt::Debug for CursorStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CursorStream").finish_non_exhaustive()
    }
}

impl CursorStream {
    /// The next frame; `None` when the stream ended. Frames of a type this
    /// build doesn't know are skipped.
    pub async fn next(&mut self) -> Result<Option<CursorCloudStreamFrame>> {
        loop {
            if let Some(frame) = self.ready.pop_front() {
                return Ok(Some(frame));
            }
            let chunk = self
                .response
                .chunk()
                .await
                .map_err(|e| ClientError::Network(format!("The agent stream broke: {e}")))?;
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

fn to_body<T: Serialize>(value: &T) -> Result<Value> {
    serde_json::to_value(value).map_err(|e| ClientError::Internal(e.to_string()))
}

fn require(what: &str, value: &str) -> Result<()> {
    if value.trim().is_empty() {
        return Err(ClientError::InvalidArgument(format!("{what} is empty")));
    }
    Ok(())
}

impl Client {
    // ── accounts ────────────────────────────────────────────────────────────

    /// The person's Cursor accounts (up to the edge's slot limit).
    pub async fn cursor_cloud_accounts(&self) -> Result<CursorCloudAccounts> {
        self.inner
            .cursor_json(reqwest::Method::GET, &["accounts"], &[], None, "Reading Cursor accounts")
            .await
    }

    /// Add an account by API key. The edge verifies it with Cursor, stores it
    /// encrypted, and syncs the account's projects, agents and bots.
    pub async fn cursor_cloud_add_account(
        &self,
        api_key: &str,
        label: Option<&str>,
    ) -> Result<CursorCloudAddedAccount> {
        require("the API key", api_key)?;
        let body = to_body(&CursorCloudAddAccount {
            api_key: api_key.trim().to_owned(),
            label: label.map(str::to_owned),
        })?;
        self.inner
            .cursor_json(
                reqwest::Method::POST,
                &["accounts"],
                &[],
                Some(body),
                "Adding the Cursor account",
            )
            .await
    }

    /// Remove an account: its rows leave every device.
    pub async fn cursor_cloud_remove_account(&self, slot_id: &str) -> Result<CursorCloudRemoved> {
        require("the account", slot_id)?;
        self.inner
            .cursor_json(
                reqwest::Method::DELETE,
                &["accounts", slot_id],
                &[],
                None,
                "Removing the Cursor account",
            )
            .await
    }

    /// Re-read Cursor into the registry: one account, or all of them.
    pub async fn cursor_cloud_sync(
        &self,
        slot_id: Option<&str>,
        force: bool,
    ) -> Result<CursorCloudSyncResults> {
        let body = to_body(&CursorCloudSyncRequest {
            slot_id: slot_id.map(str::to_owned),
            force,
        })?;
        self.inner
            .cursor_json(
                reqwest::Method::POST,
                &["sync"],
                &[],
                Some(body),
                "Syncing Cursor",
            )
            .await
    }

    // ── catalogs ────────────────────────────────────────────────────────────

    /// Models per account (`refresh` skips the edge's cache).
    pub async fn cursor_cloud_models(
        &self,
        slot_id: Option<&str>,
        refresh: bool,
    ) -> Result<CursorCloudModels> {
        let query = catalog_query(slot_id, refresh);
        self.inner
            .cursor_json(
                reqwest::Method::GET,
                &["models"],
                &query,
                None,
                "Reading Cursor models",
            )
            .await
    }

    /// Cloud environments per account.
    pub async fn cursor_cloud_environments(
        &self,
        slot_id: Option<&str>,
        refresh: bool,
    ) -> Result<CursorCloudEnvironments> {
        let query = catalog_query(slot_id, refresh);
        self.inner
            .cursor_json(
                reqwest::Method::GET,
                &["environments"],
                &query,
                None,
                "Reading Cursor environments",
            )
            .await
    }

    // ── projects, agents ────────────────────────────────────────────────────

    pub async fn cursor_cloud_create_project(
        &self,
        request: &CursorCloudCreateProject,
    ) -> Result<CursorCloudCreatedProject> {
        self.inner
            .cursor_json(
                reqwest::Method::POST,
                &["projects"],
                &[],
                Some(to_body(request)?),
                "Creating the Cursor project",
            )
            .await
    }

    pub async fn cursor_cloud_create_agent(
        &self,
        request: &CursorCloudCreateAgent,
    ) -> Result<CursorCloudCreatedAgent> {
        self.inner
            .cursor_json(
                reqwest::Method::POST,
                &["agents"],
                &[],
                Some(to_body(request)?),
                "Creating the Cursor agent",
            )
            .await
    }

    /// An agent's conversation, and whether a run is live.
    pub async fn cursor_cloud_agent_transcript(
        &self,
        slot_id: &str,
        agent_id: &str,
    ) -> Result<CursorCloudTranscript> {
        self.inner.agent_transcript(slot_id, agent_id).await
    }

    /// The live run's frames (SSE); `cursor` resumes after a frame.
    pub async fn cursor_cloud_agent_stream(
        &self,
        slot_id: &str,
        agent_id: &str,
        cursor: Option<&str>,
    ) -> Result<CursorStream> {
        self.inner.cursor_stream(slot_id, agent_id, cursor).await
    }

    /// Start a run with a message.
    pub async fn cursor_cloud_agent_send(
        &self,
        slot_id: &str,
        agent_id: &str,
        request: &CursorCloudSend,
    ) -> Result<CursorCloudSent> {
        self.inner.agent_send(slot_id, agent_id, request).await
    }

    /// Put a message into the live run. `run_id` defaults to the latest.
    pub async fn cursor_cloud_agent_steer(
        &self,
        slot_id: &str,
        agent_id: &str,
        prompt: &str,
        run_id: Option<&str>,
    ) -> Result<CursorCloudSteered> {
        self.inner.agent_steer(slot_id, agent_id, prompt, run_id).await
    }

    /// Stop the live run. `run_id` defaults to the latest.
    pub async fn cursor_cloud_agent_cancel(
        &self,
        slot_id: &str,
        agent_id: &str,
        run_id: Option<&str>,
    ) -> Result<CursorCloudCancelled> {
        self.inner.agent_cancel(slot_id, agent_id, run_id).await
    }

    // ── bots ────────────────────────────────────────────────────────────────

    pub async fn cursor_cloud_bots(&self) -> Result<CursorCloudBots> {
        self.inner
            .cursor_json(reqwest::Method::GET, &["bots"], &[], None, "Reading Cursor bots")
            .await
    }

    pub async fn cursor_cloud_create_bot(
        &self,
        request: &CursorCloudCreateBot,
    ) -> Result<CursorCloudCreatedBot> {
        require("the bot's name", &request.name)?;
        self.inner
            .cursor_json(
                reqwest::Method::POST,
                &["bots"],
                &[],
                Some(to_body(request)?),
                "Creating the Cursor bot",
            )
            .await
    }

    /// Remove a bot from the registry; `remote` deletes it at Cursor too.
    pub async fn cursor_cloud_delete_bot(
        &self,
        slot_id: &str,
        bot_id: &str,
        remote: bool,
    ) -> Result<CursorCloudBotRemoved> {
        let query: &[(&str, &str)] = if remote { &[("remote", "1")] } else { &[] };
        self.inner
            .cursor_json(
                reqwest::Method::DELETE,
                &["bots", slot_id, bot_id],
                query,
                None,
                "Removing the Cursor bot",
            )
            .await
    }

    /// A bot's entries; `after_updated_seq` reads only what changed since.
    pub async fn cursor_cloud_bot_entries(
        &self,
        slot_id: &str,
        bot_id: &str,
        after_updated_seq: Option<&str>,
        limit: Option<u32>,
    ) -> Result<CursorCloudBotEntries> {
        self.inner
            .bot_entries(slot_id, bot_id, after_updated_seq, limit)
            .await
    }

    pub async fn cursor_cloud_bot_send(
        &self,
        slot_id: &str,
        bot_id: &str,
        text: &str,
        message_id: Option<&str>,
    ) -> Result<CursorCloudBotSent> {
        self.inner.bot_send(slot_id, bot_id, text, message_id).await
    }

    pub async fn cursor_cloud_bot_interrupt(
        &self,
        slot_id: &str,
        bot_id: &str,
        reason: Option<&str>,
    ) -> Result<()> {
        self.inner.bot_interrupt(slot_id, bot_id, reason).await
    }
}

fn catalog_query<'a>(slot_id: Option<&'a str>, refresh: bool) -> Vec<(&'a str, &'a str)> {
    let mut query = Vec::new();
    if let Some(slot) = slot_id {
        query.push(("slotId", slot));
    }
    if refresh {
        query.push(("refresh", "1"));
    }
    query
}

// ── the agent and bot routes a session drives ───────────────────────────────

impl ClientInner {
    pub(crate) async fn agent_transcript(
        &self,
        slot: &str,
        agent_id: &str,
    ) -> Result<CursorCloudTranscript> {
        self.cursor_json(
            reqwest::Method::GET,
            &["agents", slot, agent_id, "transcript"],
            &[],
            None,
            "Reading the agent",
        )
        .await
    }

    pub(crate) async fn agent_send(
        &self,
        slot: &str,
        agent_id: &str,
        request: &CursorCloudSend,
    ) -> Result<CursorCloudSent> {
        require("the message", &request.prompt)?;
        self.cursor_json(
            reqwest::Method::POST,
            &["agents", slot, agent_id, "send"],
            &[],
            Some(to_body(request)?),
            "Sending to the agent",
        )
        .await
    }

    pub(crate) async fn agent_steer(
        &self,
        slot: &str,
        agent_id: &str,
        prompt: &str,
        run_id: Option<&str>,
    ) -> Result<CursorCloudSteered> {
        require("the message", prompt)?;
        let mut body = json!({ "prompt": prompt });
        if let Some(run_id) = run_id {
            body["runId"] = json!(run_id);
        }
        self.cursor_json(
            reqwest::Method::POST,
            &["agents", slot, agent_id, "steer"],
            &[],
            Some(body),
            "Steering the agent",
        )
        .await
    }

    pub(crate) async fn agent_cancel(
        &self,
        slot: &str,
        agent_id: &str,
        run_id: Option<&str>,
    ) -> Result<CursorCloudCancelled> {
        let body = run_id.map_or_else(|| json!({}), |run_id| json!({ "runId": run_id }));
        self.cursor_json(
            reqwest::Method::POST,
            &["agents", slot, agent_id, "cancel"],
            &[],
            Some(body),
            "Stopping the agent",
        )
        .await
    }

    pub(crate) async fn bot_entries(
        &self,
        slot: &str,
        bot_id: &str,
        after_updated_seq: Option<&str>,
        limit: Option<u32>,
    ) -> Result<CursorCloudBotEntries> {
        let limit = limit.map(|l| l.to_string());
        let mut query: Vec<(&str, &str)> = Vec::new();
        if let Some(after) = after_updated_seq {
            query.push(("afterUpdatedSeq", after));
        }
        if let Some(limit) = &limit {
            query.push(("limit", limit));
        }
        self.cursor_json(
            reqwest::Method::GET,
            &["bots", slot, bot_id, "entries"],
            &query,
            None,
            "Reading the bot",
        )
        .await
    }

    pub(crate) async fn bot_send(
        &self,
        slot: &str,
        bot_id: &str,
        text: &str,
        message_id: Option<&str>,
    ) -> Result<CursorCloudBotSent> {
        require("the message", text)?;
        let mut body = json!({ "text": text });
        if let Some(message_id) = message_id {
            body["messageId"] = json!(message_id);
        }
        self.cursor_json(
            reqwest::Method::POST,
            &["bots", slot, bot_id, "send"],
            &[],
            Some(body),
            "Sending to the bot",
        )
        .await
    }

    pub(crate) async fn bot_interrupt(
        &self,
        slot: &str,
        bot_id: &str,
        reason: Option<&str>,
    ) -> Result<()> {
        let body = reason.map_or_else(|| json!({}), |reason| json!({ "reason": reason }));
        let _: Value = self
            .cursor_json(
                reqwest::Method::POST,
                &["bots", slot, bot_id, "interrupt"],
                &[],
                Some(body),
                "Stopping the bot",
            )
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_split_on_any_blank_line_and_decode() {
        let mut stream_buffer =
            b"id: c1\nevent: assistant\ndata: {\"type\":\"assistant\",\"text\":\"hi\",\"cursor\":\"c1\"}\n\n: hb\n\nevent: widget\ndata: {\"type\":\"widget\"}\r\n\r\npartial".to_vec();
        let mut frames = Vec::new();
        while let Some((end, gap)) = event_end(&stream_buffer) {
            let block: Vec<u8> = stream_buffer.drain(..end + gap).take(end).collect();
            frames.extend(parse_event(&String::from_utf8_lossy(&block)));
        }
        assert_eq!(
            frames,
            [CursorCloudStreamFrame::Assistant {
                text: "hi".into(),
                cursor: Some("c1".into())
            }],
            "comments and unknown frame types are skipped"
        );
        assert_eq!(stream_buffer, b"partial", "an unfinished event waits for more");
    }
}

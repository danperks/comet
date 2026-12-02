//! A Cursor Cloud agent chat or a Grok Bot, opened as an ordinary session.
//!
//! Nothing here is a room: the transcript lives on Cursor, behind the edge's
//! `/cursor-cloud/{org}/…` routes. The driver writes what those routes
//! return into the session's own (never-synced) doc, so the snapshot, the
//! composer and every renderer see an ordinary transcript.
//!
//! * An **agent chat** (`cursor-agent:<slot>:<agentId>`, hosted by
//!   `cursor-cloud:<slot>`) loads `/transcript` once, then follows a live run
//!   over SSE `/stream` — text, thinking and tool calls — until it ends.
//!   Sends start a run (`/send`), or steer the live one (`/steer`); stop is
//!   `/cancel`.
//! * A **bot** (`cursor-bot:<slot>:<sessionId>`) loads `/entries`, then polls
//!   `?afterUpdatedSeq=` while its turn runs. Sends are `/send`, stop is
//!   `/interrupt`.
//!
//! Sends echo into the transcript at once; a failed one says so there.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use serde_json::Value;
use tokio_util::sync::CancellationToken;
use zeron_doc::{
    MessagePart, MessageRole, MessageStatus, SegmentWriter, SessionMessageEntry,
    fold_event_into_parts,
};
use zeron_proto::cursor_cloud::{
    CursorCloudBotEntries, CursorCloudBotEntry, CursorCloudMessage, CursorCloudSend,
    CursorCloudStreamFrame, CursorCloudTranscript, CursorTarget,
};
use zeron_proto::{AgentEvent, ToolCall};

use crate::client::ClientInner;
use crate::error::{ClientError, Result};
use crate::session::{SendOutcome, SendRequest, SessionCore, TranscriptLoad};
use crate::workspace::WorkspaceStore;
use crate::{lock, new_id, now_ms};

/// How often a running bot is read.
const BOT_POLL_RUNNING: Duration = Duration::from_millis(700);
/// How often an idle bot on screen is read (it may be answering elsewhere).
const BOT_POLL_IDLE: Duration = Duration::from_secs(5);
/// A failed read or stream retries on this ladder.
const BACKOFF: [Duration; 5] = [
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
];
/// Stream reconnects that bring nothing before the run counts as over.
const EMPTY_RECONNECTS: u32 = 3;

pub(crate) struct CursorSession {
    core: Weak<SessionCore>,
    client: Weak<ClientInner>,
    target: CursorTarget,
    /// `cursor-cloud:<slot>`: who the entries say wrote them.
    host: String,
    chat_id: String,
    /// A turn is running at Cursor (the composer's stop button, "working").
    running: AtomicBool,
    /// The last read of the transcript failed.
    failing: AtomicBool,
    /// A stream task is following the live run.
    streaming: AtomicBool,
    /// Which stream task is current: a newer one (or a stop) retires the rest,
    /// and wakes them from whatever they are waiting on.
    epoch: tokio::sync::watch::Sender<u64>,
    cancel: CancellationToken,
    /// A bot's poll loop (and the transcript's retry) waits on this.
    wake: tokio::sync::Notify,
    state: Mutex<DocState>,
}

#[derive(Default)]
struct DocState {
    /// The assistant entry being written.
    open: Option<OpenEntry>,
    /// Tool calls already folded this run (a repeat frame updates, never adds).
    tools: HashSet<String>,
    /// Agent: the last stream frame's resume cursor.
    cursor: Option<String>,
    /// Bot: what to pass as `afterUpdatedSeq`.
    after: Option<String>,
    /// Bot: entries shown, by sequence, with the text shown.
    known: HashMap<u64, String>,
    /// Bot: this device's sends the server hasn't echoed yet (doc id, text).
    echoes: Vec<(String, String)>,
}

struct OpenEntry {
    id: String,
    created_at: i64,
    /// Its place in the doc's message list, once written.
    index: Option<usize>,
    written: Vec<MessagePart>,
    folded: Vec<MessagePart>,
    /// Bot: the sequence number this entry shows.
    bot_seq: Option<u64>,
}

impl OpenEntry {
    fn new(bot_seq: Option<u64>, created_at: i64) -> Self {
        Self {
            id: format!("cursor-a-{}", new_id()),
            created_at,
            index: None,
            written: Vec::new(),
            folded: Vec::new(),
            bot_seq,
        }
    }
}

/// How a run's stream ended.
enum Ended {
    /// Finished, or stopped (`Aborted`).
    Over(MessageStatus),
    /// Cursor said it failed.
    Failed(String),
}

impl CursorSession {
    pub(crate) fn new(
        core: &Arc<SessionCore>,
        client: &Arc<ClientInner>,
        target: CursorTarget,
        host: String,
    ) -> Arc<Self> {
        Arc::new(Self {
            core: Arc::downgrade(core),
            client: Arc::downgrade(client),
            target,
            host,
            chat_id: core.chat_id.clone(),
            running: AtomicBool::new(false),
            failing: AtomicBool::new(false),
            streaming: AtomicBool::new(false),
            epoch: tokio::sync::watch::channel(0).0,
            cancel: core.child_token(),
            wake: tokio::sync::Notify::new(),
            state: Mutex::new(DocState::default()),
        })
    }

    /// Begin loading (and, for a live run, following).
    pub(crate) fn start(self: &Arc<Self>) {
        let this = self.clone();
        crate::runtime::shared().spawn(async move {
            match this.target.clone() {
                CursorTarget::Agent { slot, agent_id } => this.run_agent(slot, agent_id).await,
                CursorTarget::Bot { slot, bot_id } => this.run_bot(slot, bot_id).await,
            }
        });
    }

    pub(crate) fn running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    pub(crate) fn host_device_id(&self) -> &str {
        &self.host
    }

    /// A bot's name (an agent chat has a row title of its own).
    pub(crate) fn title(&self, workspace: &WorkspaceStore) -> Option<String> {
        match self.target {
            CursorTarget::Bot { .. } => workspace.bot(&self.chat_id).map(|bot| bot.name),
            CursorTarget::Agent { .. } => None,
        }
    }

    pub(crate) fn host_name(&self, workspace: &WorkspaceStore) -> String {
        match self.target {
            CursorTarget::Bot { .. } => workspace
                .bot(&self.chat_id)
                .and_then(|bot| bot.account_email)
                .unwrap_or_else(|| "Cursor".into()),
            CursorTarget::Agent { .. } => "Cursor Cloud".into(),
        }
    }

    /// Why an empty transcript is empty.
    pub(crate) fn load(&self, hydrated: bool, network: bool) -> TranscriptLoad {
        if hydrated {
            TranscriptLoad::Ready
        } else if !network {
            TranscriptLoad::Offline
        } else if self.failing.load(Ordering::Acquire) {
            TranscriptLoad::Reconnecting
        } else {
            TranscriptLoad::Syncing
        }
    }

    /// A view came on screen: read again now rather than at the next tick.
    pub(crate) fn on_attach(&self) {
        self.wake.notify_one();
    }

    // ── sending ─────────────────────────────────────────────────────────────

    pub(crate) fn send(
        self: &Arc<Self>,
        client: &Arc<ClientInner>,
        request: SendRequest,
    ) -> Result<SendOutcome> {
        if !request.attachments.is_empty() {
            return Err(ClientError::Unsupported(
                "Cursor chats take text only for now".into(),
            ));
        }
        let text = request.text.trim_end().to_owned();
        if text.trim().is_empty() {
            return Err(ClientError::InvalidArgument("empty message".into()));
        }
        let message_id = new_id();
        let busy = self.running.swap(true, Ordering::AcqRel);
        {
            let mut st = lock(&self.state);
            // A steer lands mid-run: what streams after it is a new entry,
            // below the message that changed its course.
            self.finish_open(&mut st, MessageStatus::Complete);
            self.push_user(&client.config.device_id, &message_id, &text, now_ms());
            if matches!(self.target, CursorTarget::Bot { .. }) {
                st.echoes.push((message_id.clone(), text.clone()));
            }
        }
        let this = self.clone();
        let client = client.clone();
        let id = message_id.clone();
        crate::runtime::shared().spawn(async move {
            this.deliver(&client, &id, text, busy).await;
        });
        Ok(if busy {
            SendOutcome::Steered { message_id }
        } else {
            SendOutcome::Started { message_id }
        })
    }

    async fn deliver(self: Arc<Self>, client: &Arc<ClientInner>, id: &str, text: String, busy: bool) {
        let outcome: Result<()> = match &self.target {
            CursorTarget::Agent { slot, agent_id } if busy => client
                .agent_steer(slot, agent_id, &text, None)
                .await
                .map(|_| {
                    if !self.streaming.load(Ordering::Acquire) {
                        self.spawn_stream();
                    }
                }),
            CursorTarget::Agent { slot, agent_id } => client
                .agent_send(
                    slot,
                    agent_id,
                    &CursorCloudSend {
                        prompt: text,
                        ..Default::default()
                    },
                )
                .await
                .map(|_| {
                    lock(&self.state).cursor = None;
                    self.spawn_stream();
                }),
            CursorTarget::Bot { slot, bot_id } => client
                .bot_send(slot, bot_id, &text, Some(id))
                .await
                .map(|_| self.wake.notify_one()),
        };
        if let Err(err) = outcome {
            tracing::warn!(chat = %self.chat_id, error = %err, "cursor send failed");
            if !busy {
                self.end_turn(Ended::Failed(format!("Couldn't send: {err}")));
            } else {
                let mut st = lock(&self.state);
                self.push_error(&mut st, &format!("Couldn't send: {err}"));
            }
        }
    }

    pub(crate) fn interrupt(self: &Arc<Self>, client: &Arc<ClientInner>) -> Result<()> {
        if !self.running() {
            return Ok(());
        }
        let this = self.clone();
        let client = client.clone();
        crate::runtime::shared().spawn(async move {
            let stopped: Result<()> = match &this.target {
                CursorTarget::Agent { slot, agent_id } => {
                    client.agent_cancel(slot, agent_id, None).await.map(|_| ())
                }
                CursorTarget::Bot { slot, bot_id } => {
                    client.bot_interrupt(slot, bot_id, None).await
                }
            };
            match stopped {
                Ok(()) => match this.target {
                    CursorTarget::Agent { .. } => {
                        this.end_turn(Ended::Over(MessageStatus::Aborted));
                    }
                    CursorTarget::Bot { .. } => this.wake.notify_one(),
                },
                Err(err) => {
                    tracing::warn!(chat = %this.chat_id, error = %err, "cursor stop failed");
                    let mut st = lock(&this.state);
                    this.push_error(&mut st, &format!("Couldn't stop: {err}"));
                }
            }
        });
        Ok(())
    }

    // ── an agent chat ───────────────────────────────────────────────────────

    async fn run_agent(self: Arc<Self>, slot: String, agent_id: String) {
        let mut attempt = 0;
        let transcript = loop {
            let Some(client) = self.client.upgrade() else { return };
            match client.agent_transcript(&slot, &agent_id).await {
                Ok(transcript) => break transcript,
                Err(err) => {
                    tracing::debug!(chat = %self.chat_id, error = %err, "cursor transcript failed");
                    self.failing.store(true, Ordering::Release);
                    self.touch_core();
                    let wait = BACKOFF[attempt.min(BACKOFF.len() - 1)];
                    attempt += 1;
                    if !self.pause(wait).await {
                        return;
                    }
                }
            }
        };
        self.failing.store(false, Ordering::Release);
        let active = transcript.active_run().is_some();
        self.show_transcript(transcript);
        if active {
            self.set_running(true);
            self.spawn_stream();
        }
    }

    /// The conversation as it stood, into the doc. A run still going will
    /// replay its own output over the stream, so its unfinished reply is
    /// left out here.
    fn show_transcript(&self, transcript: CursorCloudTranscript) {
        let active = transcript.active_run().is_some();
        let mut messages: Vec<CursorCloudMessage> = transcript.messages;
        if active {
            while messages.last().is_some_and(|m| !m.is_user()) {
                messages.pop();
            }
        }
        let Some(core) = self.core.upgrade() else { return };
        let base = self
            .client
            .upgrade()
            .and_then(|client| client.workspace.chat(&self.chat_id))
            .map_or_else(now_ms, |chat| chat.created_at.timestamp_millis());
        let entries: Vec<SessionMessageEntry> = messages
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let id = if m.id.is_empty() {
                    format!("cursor-m{i}")
                } else {
                    format!("cursor-m-{}", m.id)
                };
                entry(
                    id,
                    if m.is_user() { MessageRole::User } else { MessageRole::Assistant },
                    vec![MessagePart::Text { id: "t0".into(), text: m.text.clone() }],
                    base + i as i64,
                    &self.host,
                    MessageStatus::Complete,
                )
            })
            .collect();
        let _serial = lock(&self.state);
        if let Err(err) = core.write_local(|doc| {
            for entry in &entries {
                doc.push_message(entry)?;
            }
            Ok(())
        }) {
            tracing::warn!(chat = %self.chat_id, error = %err, "cursor transcript write failed");
        }
        core.set_hydrated();
        core.refresh();
    }

    /// Follow the latest run, replacing any earlier follower.
    fn spawn_stream(self: &Arc<Self>) {
        let epoch = self.retire_streams();
        let this = self.clone();
        crate::runtime::shared().spawn(async move { this.follow(epoch).await });
    }

    /// Every stream task so far is stale; the new epoch is the next one's.
    fn retire_streams(&self) -> u64 {
        let mut next = 0;
        self.epoch.send_modify(|epoch| {
            *epoch += 1;
            next = *epoch;
        });
        next
    }

    fn stale(&self, epoch: u64) -> bool {
        self.cancel.is_cancelled() || *self.epoch.borrow() != epoch
    }

    async fn follow(self: Arc<Self>, epoch: u64) {
        let CursorTarget::Agent { slot, agent_id } = self.target.clone() else { return };
        self.streaming.store(true, Ordering::Release);
        let mut retired = self.epoch.subscribe();
        let mut failures = 0usize;
        let mut empty = 0u32;
        let ended = 'run: loop {
            if self.stale(epoch) {
                return;
            }
            let Some(client) = self.client.upgrade() else { return };
            let cursor = lock(&self.state).cursor.clone();
            match client.cursor_stream(&slot, &agent_id, cursor.as_deref()).await {
                Ok(mut stream) => {
                    failures = 0;
                    let mut got = false;
                    loop {
                        let next = tokio::select! {
                            _ = self.cancel.cancelled() => return,
                            _ = retired.changed() => return,
                            next = stream.next() => next,
                        };
                        if self.stale(epoch) {
                            return;
                        }
                        match next {
                            Ok(Some(frame)) => {
                                got = true;
                                if let Some(ended) = self.apply_frame(frame) {
                                    break 'run ended;
                                }
                            }
                            Ok(None) => break,
                            Err(err) => {
                                tracing::debug!(chat = %self.chat_id, error = %err, "cursor stream broke");
                                break;
                            }
                        }
                    }
                    // The stream closed with the run unfinished: pick it up
                    // after the last frame, unless nothing more is coming.
                    empty = if got { 0 } else { empty + 1 };
                    if empty >= EMPTY_RECONNECTS {
                        break 'run Ended::Over(MessageStatus::Complete);
                    }
                }
                Err(err) => {
                    failures += 1;
                    tracing::debug!(chat = %self.chat_id, error = %err, "cursor stream failed to open");
                    if failures > BACKOFF.len() {
                        break 'run Ended::Failed(format!("Lost the connection to Cursor: {err}"));
                    }
                }
            }
            let wait = BACKOFF[failures.max(empty as usize).min(BACKOFF.len() - 1)];
            tokio::select! {
                _ = self.cancel.cancelled() => return,
                _ = retired.changed() => return,
                _ = tokio::time::sleep(wait) => {}
            }
        };
        if self.stale(epoch) {
            return;
        }
        self.end_turn(ended);
    }

    /// One frame into the doc. `Some` when the run is over.
    fn apply_frame(&self, frame: CursorCloudStreamFrame) -> Option<Ended> {
        let mut st = lock(&self.state);
        if let Some(cursor) = frame.cursor() {
            st.cursor = Some(cursor.to_owned());
        }
        let mut ended = None;
        match frame {
            CursorCloudStreamFrame::Status { state, .. } => match state.as_str() {
                "starting" | "running" | "waiting" => {
                    drop(st);
                    self.set_running(true);
                    return None;
                }
                "finished" => ended = Some(Ended::Over(MessageStatus::Complete)),
                "cancelled" | "expired" => ended = Some(Ended::Over(MessageStatus::Aborted)),
                "error" => ended = Some(Ended::Failed("The run failed.".into())),
                _ => {}
            },
            CursorCloudStreamFrame::Assistant { text, .. } => {
                self.fold(&mut st, &AgentEvent::TextDelta { text });
            }
            CursorCloudStreamFrame::Thinking { text, .. } => {
                self.fold(&mut st, &AgentEvent::ReasoningDelta { text });
            }
            CursorCloudStreamFrame::Tool {
                call_id,
                name,
                status,
                args,
                result,
                ..
            } => {
                if st.tools.insert(call_id.clone()) {
                    self.fold(
                        &mut st,
                        &AgentEvent::ToolCall {
                            id: call_id.clone(),
                            call: tool_call(&name, args.as_ref()),
                        },
                    );
                }
                if status != "running" {
                    let (output, is_error) = tool_output(result.as_ref());
                    self.fold(
                        &mut st,
                        &AgentEvent::ToolResult {
                            id: call_id,
                            is_error,
                            output,
                            diff: None,
                            preview_paths: Vec::new(),
                            image_payloads: Vec::new(),
                            exit_code: None,
                        },
                    );
                }
            }
            CursorCloudStreamFrame::Result {
                status, text, error, ..
            } => {
                // The answer, when nothing streamed it.
                let said = st
                    .open
                    .as_ref()
                    .is_some_and(|o| o.folded.iter().any(|p| matches!(p, MessagePart::Text { .. })));
                if let Some(text) = text.filter(|t| !said && !t.trim().is_empty()) {
                    self.fold(&mut st, &AgentEvent::TextDelta { text });
                }
                ended = Some(match (error, status.as_str()) {
                    (Some(error), _) => Ended::Failed(error.message),
                    (None, "cancelled" | "expired") => Ended::Over(MessageStatus::Aborted),
                    (None, "error") => Ended::Failed("The run failed.".into()),
                    _ => Ended::Over(MessageStatus::Complete),
                });
            }
            CursorCloudStreamFrame::Error { message, code, .. } => {
                ended = Some(Ended::Failed(if message.is_empty() { code } else { message }));
            }
            CursorCloudStreamFrame::Done { .. } => {
                ended = Some(Ended::Over(MessageStatus::Complete));
            }
            CursorCloudStreamFrame::Interaction { .. } | CursorCloudStreamFrame::Heartbeat { .. } => {}
        }
        self.flush(&mut st);
        ended
    }

    // ── a bot ───────────────────────────────────────────────────────────────

    async fn run_bot(self: Arc<Self>, slot: String, bot_id: String) {
        let mut attempt = 0;
        loop {
            let Some(client) = self.client.upgrade() else { return };
            match client.bot_entries(&slot, &bot_id, None, None).await {
                Ok(entries) => {
                    self.failing.store(false, Ordering::Release);
                    self.show_bot(entries);
                    if let Some(core) = self.core.upgrade() {
                        core.set_hydrated();
                        core.refresh();
                    }
                    break;
                }
                Err(err) => {
                    tracing::debug!(chat = %self.chat_id, error = %err, "cursor bot read failed");
                    self.failing.store(true, Ordering::Release);
                    self.touch_core();
                    let wait = BACKOFF[attempt.min(BACKOFF.len() - 1)];
                    attempt += 1;
                    if !self.pause(wait).await {
                        return;
                    }
                }
            }
        }
        loop {
            let running = self.running();
            let attached = self.core.upgrade().is_some_and(|core| core.view_attached());
            let woken = if running {
                tokio::select! {
                    _ = self.cancel.cancelled() => return,
                    _ = self.wake.notified() => true,
                    _ = tokio::time::sleep(BOT_POLL_RUNNING) => false,
                }
            } else if attached {
                tokio::select! {
                    _ = self.cancel.cancelled() => return,
                    _ = self.wake.notified() => true,
                    _ = tokio::time::sleep(BOT_POLL_IDLE) => false,
                }
            } else {
                // Nothing on screen, nothing running: until something asks.
                tokio::select! {
                    _ = self.cancel.cancelled() => return,
                    _ = self.wake.notified() => true,
                }
            };
            let _ = woken;
            let Some(client) = self.client.upgrade() else { return };
            let after = lock(&self.state).after.clone();
            match client.bot_entries(&slot, &bot_id, after.as_deref(), None).await {
                Ok(entries) => {
                    self.failing.store(false, Ordering::Release);
                    self.show_bot(entries);
                }
                Err(err) => {
                    tracing::debug!(chat = %self.chat_id, error = %err, "cursor bot poll failed");
                }
            }
        }
    }

    /// Entries (all of them, or those changed since the last read) into the doc.
    fn show_bot(&self, result: CursorCloudBotEntries) {
        let idle = result.turn.is_idle();
        let mut entries: Vec<(u64, CursorCloudBotEntry)> = result
            .entries
            .into_iter()
            .filter_map(|e| Some((e.seq.parse::<u64>().ok()?, e)))
            .collect();
        entries.sort_by_key(|(seq, _)| *seq);
        let last = entries.len().saturating_sub(1);
        let mut st = lock(&self.state);
        if !result.cursor.is_empty() {
            st.after = Some(result.cursor);
        }
        for (i, (seq, e)) in entries.into_iter().enumerate() {
            let text = e.text.clone().unwrap_or_default();
            if let Some(shown) = st.known.get(&seq).cloned() {
                // The entry still being written grows in place.
                let writing = st.open.as_ref().is_some_and(|o| o.bot_seq == Some(seq));
                if shown != text && writing {
                    if let Some(open) = st.open.as_mut() {
                        open.folded = bot_parts(&e.kind, &text);
                    }
                    st.known.insert(seq, text);
                    self.flush(&mut st);
                }
                continue;
            }
            st.known.insert(seq, text.clone());
            if text.trim().is_empty() {
                continue;
            }
            self.finish_open(&mut st, MessageStatus::Complete);
            let created_at = e.created_at.unwrap_or_else(now_ms);
            match e.role.as_deref() {
                Some("user") => {
                    // Our own send, coming back: it is already shown.
                    if let Some(at) = st.echoes.iter().position(|(_, t)| t.trim() == text.trim()) {
                        st.echoes.remove(at);
                    } else {
                        self.push_user(&self.host, &format!("cursor-bot-{seq}"), &text, created_at);
                    }
                }
                role => {
                    let parts = bot_parts(&e.kind, &text);
                    if i == last && !idle {
                        let mut open = OpenEntry::new(Some(seq), created_at);
                        open.folded = parts;
                        st.open = Some(open);
                        self.flush(&mut st);
                    } else {
                        let role = if role == Some("system") { MessageRole::System } else { MessageRole::Assistant };
                        self.push(
                            entry(
                                format!("cursor-bot-{seq}"),
                                role,
                                parts,
                                created_at,
                                &self.host,
                                MessageStatus::Complete,
                            ),
                        );
                    }
                }
            }
        }
        if idle {
            self.finish_open(&mut st, MessageStatus::Complete);
        }
        drop(st);
        self.set_running(!idle);
    }

    // ── the doc ─────────────────────────────────────────────────────────────

    fn push(&self, entry: SessionMessageEntry) {
        let Some(core) = self.core.upgrade() else { return };
        if let Err(err) = core.write_local(|doc| doc.push_message(&entry)) {
            tracing::warn!(chat = %self.chat_id, error = %err, "cursor transcript write failed");
        }
    }

    fn push_user(&self, device_id: &str, id: &str, text: &str, created_at: i64) {
        let Some(core) = self.core.upgrade() else { return };
        let message = entry(
            id.to_owned(),
            MessageRole::User,
            vec![MessagePart::Text { id: "t0".into(), text: text.to_owned() }],
            created_at,
            device_id,
            MessageStatus::Complete,
        );
        if let Err(err) = core.write_local(|doc| doc.push_message(&message)) {
            tracing::warn!(chat = %self.chat_id, error = %err, "cursor transcript write failed");
        }
    }

    fn push_error(&self, st: &mut DocState, message: &str) {
        let _ = st;
        self.push(
            entry(
                format!("cursor-e-{}", new_id()),
                MessageRole::Assistant,
                vec![MessagePart::Error { id: "e0".into(), message: message.to_owned() }],
                now_ms(),
                &self.host,
                MessageStatus::Complete,
            ),
        );
    }

    /// Fold an event into the open assistant entry (opening one).
    fn fold(&self, st: &mut DocState, event: &AgentEvent) {
        let open = st.open.get_or_insert_with(|| OpenEntry::new(None, now_ms()));
        fold_event_into_parts(&mut open.folded, event);
    }

    /// Write the open entry's parts, opening its doc entry on the first.
    fn flush(&self, st: &mut DocState) {
        let (Some(core), Some(open)) = (self.core.upgrade(), st.open.as_mut()) else { return };
        let host = self.host.clone();
        let result = core.write_local(|doc| {
            let (index, written) = match open.index {
                Some(index) => (index, std::mem::take(&mut open.written)),
                None => SegmentWriter::begin(doc, &open.id, &host, open.created_at)?.into_state(),
            };
            let mut writer = SegmentWriter::resume(doc, index, written);
            writer.sync(&open.folded)?;
            Ok(writer.into_state())
        });
        match result {
            Ok((index, written)) => {
                open.index = Some(index);
                open.written = written;
            }
            Err(err) => tracing::warn!(chat = %self.chat_id, error = %err, "cursor stream write failed"),
        }
    }

    fn finish_open(&self, st: &mut DocState, status: MessageStatus) {
        self.flush(st);
        let (Some(core), Some(open)) = (self.core.upgrade(), st.open.take()) else { return };
        let Some(index) = open.index else { return };
        if let Err(err) = core.write_local(|doc| {
            SegmentWriter::resume(doc, index, open.written).finish(&open.folded, status)
        }) {
            tracing::warn!(chat = %self.chat_id, error = %err, "cursor stream finish failed");
        }
    }

    /// The run is over: close the entry, say why if it failed, stop "working".
    fn end_turn(&self, ended: Ended) {
        // Whatever stream is still reading is done.
        self.retire_streams();
        self.streaming.store(false, Ordering::Release);
        {
            let mut st = lock(&self.state);
            st.tools.clear();
            match ended {
                Ended::Over(status) => self.finish_open(&mut st, status),
                Ended::Failed(message) => {
                    self.finish_open(&mut st, MessageStatus::Aborted);
                    self.push_error(&mut st, &message);
                }
            }
        }
        self.set_running(false);
    }

    fn set_running(&self, on: bool) {
        if self.running.swap(on, Ordering::AcqRel) != on {
            self.touch_core();
        }
    }

    fn touch_core(&self) {
        if let Some(core) = self.core.upgrade() {
            core.refresh();
        }
    }

    /// Sleep `wait`, ending early on a wake; `false` when the session is gone.
    async fn pause(&self, wait: Duration) -> bool {
        tokio::select! {
            _ = self.cancel.cancelled() => false,
            _ = self.wake.notified() => true,
            _ = tokio::time::sleep(wait) => true,
        }
    }
}

fn entry(
    id: String,
    role: MessageRole,
    parts: Vec<MessagePart>,
    created_at: i64,
    device_id: &str,
    status: MessageStatus,
) -> SessionMessageEntry {
    SessionMessageEntry {
        id,
        role,
        parts,
        created_at,
        device_id: device_id.to_owned(),
        status: Some(status),
        continuation_of: None,
        duration_ms: None,
    }
}

/// A bot entry's body: its thinking, or its words.
fn bot_parts(kind: &str, text: &str) -> Vec<MessagePart> {
    let kind = kind.to_ascii_lowercase();
    if kind.contains("think") || kind.contains("reason") {
        vec![MessagePart::Reasoning { id: "r0".into(), text: text.to_owned() }]
    } else {
        vec![MessagePart::Text { id: "t0".into(), text: text.to_owned() }]
    }
}

/// Cursor's tool names, as the chips Zeron draws for the same work.
fn tool_call(name: &str, args: Option<&Value>) -> ToolCall {
    let arg = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| args?.get(*key)?.as_str())
            .map(str::to_owned)
    };
    match name.to_ascii_lowercase().as_str() {
        "shell" | "bash" | "terminal" | "exec" | "run_terminal_cmd" => ToolCall::Exec {
            command: arg(&["command", "cmd"]).unwrap_or_default(),
        },
        "read" | "read_file" | "readfile" => ToolCall::ReadFile {
            path: arg(&["path", "file_path", "target_file"]).unwrap_or_default(),
        },
        "write" | "write_file" | "writefile" => ToolCall::WriteFile {
            path: arg(&["path", "file_path"]).unwrap_or_default(),
            content: None,
        },
        "edit" | "edit_file" | "editfile" | "str_replace" => ToolCall::EditFile {
            path: arg(&["path", "file_path", "target_file"]).unwrap_or_default(),
            old_string: None,
            new_string: None,
        },
        "glob" => ToolCall::Glob {
            pattern: arg(&["pattern", "glob_pattern"]).unwrap_or_default(),
        },
        "grep" | "search" | "ripgrep" => ToolCall::Search {
            pattern: arg(&["pattern", "query"]).unwrap_or_default(),
            path: arg(&["path"]),
        },
        "web_fetch" | "webfetch" => ToolCall::WebFetch {
            url: arg(&["url"]).unwrap_or_default(),
            prompt: None,
        },
        "web_search" | "websearch" => ToolCall::WebSearch {
            query: arg(&["query", "search_term"]).unwrap_or_default(),
        },
        _ => ToolCall::Unknown {
            name: name.to_owned(),
            input: args.cloned(),
        },
    }
}

/// A finished tool's output as text, and whether it failed.
fn tool_output(result: Option<&Value>) -> (Option<String>, bool) {
    let Some(result) = result.filter(|r| !r.is_null()) else {
        return (None, false);
    };
    let failed = result.get("isError").and_then(Value::as_bool).unwrap_or(false)
        || result.get("error").is_some_and(|e| !e.is_null());
    let text = match result {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    (Some(text.chars().take(4000).collect()), failed)
}

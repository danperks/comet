//! A Cursor Cloud agent chat or a Grok Bot, opened as an ordinary chat.
//!
//! Nothing here is a doc: no engine hosts these chats, and the transcript
//! lives on Cursor, behind the engine's Cursor Cloud calls
//! (crates/engine/src/cursor_cloud.rs, through the edge). This module reads
//! it there and hands the chat's view the frames `WatchDocMessages` would
//! (`reset`, `upsert`, `append`, `remove`), so the one transcript builder,
//! draft and tool rows serve them too, and keeps the chat's turn (`running`).
//!
//! * An **agent chat** (`cursor-agent:<slot>:<agentId>`) loads
//!   `CursorCloudTranscript`, then follows a live run over
//!   `CursorCloudWatchAgentStream` (text, thinking, tool calls) until it
//!   ends. A send starts a run, or steers the live one; stop cancels it.
//! * A **bot** (`cursor-bot:<slot>:<sessionId>`) loads `CursorCloudBotEntries`
//!   and reads what changed (`afterUpdatedSeq`) while its turn runs, and,
//!   open, every few seconds besides. A send is `CursorCloudBotSend`, stop is
//!   `CursorCloudBotInterrupt`.
//!
//! A send is in the transcript at once; one that fails is taken out again,
//! and the error is the send's.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::{Rc, Weak},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde_json::{Value as Json, json};
use zeron_proto::cursor_cloud::{
    BOT_PROVIDER, CursorCloudBotEntries, CursorCloudStreamFrame, CursorCloudTranscript, CursorTarget, PROVIDER, device_id, parse_agent_chat_id,
    parse_bot_id,
};
use zgx_script::Value;

use super::{CHATS, Open, View};
use crate::engine::{self, rpc::Watch};

/// How often a running bot is read.
const BOT_POLL_RUNNING: Duration = Duration::from_millis(700);
/// How often an idle bot on screen is read (it may be answering elsewhere).
const BOT_POLL_IDLE: Duration = Duration::from_secs(5);
/// A failed read or stream tries again on this ladder.
const BACKOFF: [Duration; 5] = [
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
];
/// Stream reconnects that bring nothing before the run counts as over.
const EMPTY_RECONNECTS: u32 = 3;

thread_local! {
    /// The Cursor chats whose turn runs now (`Chats::running` reads it: their
    /// turn is Cursor's, there is no session row for it).
    static RUNNING: RefCell<HashSet<String>> = RefCell::default();
}

/// Whether Cursor chat `id`'s turn runs.
pub(super) fn running(id: &str) -> bool {
    RUNNING.with(|r| r.borrow().contains(id))
}

/// What chat or bot `id` is on Cursor, when it is one: no row is needed, the
/// id says it.
pub(super) fn target_of(id: &str) -> Option<CursorTarget> {
    if let Some((slot, bot)) = parse_bot_id(id) {
        return Some(CursorTarget::Bot { slot: slot.to_owned(), bot_id: bot.to_owned() });
    }
    let (slot, agent) = parse_agent_chat_id(id)?;
    Some(CursorTarget::Agent { slot: slot.to_owned(), agent_id: agent.to_owned() })
}

/// A bot as a chat row, for the chat view's title and host: a bot has no
/// chat row of its own. Known from the bots list when that has it, else
/// from its id.
pub(super) fn bot_chat(id: &str, bots: &HashMap<String, Json>) -> Option<Json> {
    let Some(CursorTarget::Bot { slot, .. }) = target_of(id) else { return None };
    let bot = bots.get(id).cloned().unwrap_or(Json::Null);
    let mut chat = json!({
        "id": id,
        "title": bot["name"].as_str().filter(|n| !n.trim().is_empty()).unwrap_or("Bot"),
        "deviceId": device_id(&slot),
        "provider": BOT_PROVIDER,
    });
    for (wire, from) in [("createdAt", "createdAt"), ("lastMessageAt", "updatedAt"), ("cursorAccountEmail", "accountEmail")] {
        if let Some(v) = bot.get(from).filter(|v| !v.is_null()) {
            chat[wire] = v.clone();
        }
    }
    Some(chat)
}

/// What `chat.session` says of a Cursor chat (nothing for any other):
/// `provider`, `remote_only` (no folder, terminal, branch or local agent on
/// this device), and what its row has of `cursor_url` (the page "Open in
/// Cursor" opens), `cursor_account_email`, `cursor_role` and `cursor_status`.
pub(super) fn session_fields(id: &str, chat: &Json) -> Vec<(&'static str, Value)> {
    let provider = match target_of(id) {
        Some(CursorTarget::Bot { .. }) => BOT_PROVIDER,
        Some(CursorTarget::Agent { .. }) => PROVIDER,
        None => match chat["provider"].as_str() {
            Some(p) if p == PROVIDER => PROVIDER,
            Some(p) if p == BOT_PROVIDER => BOT_PROVIDER,
            _ => return Vec::new(),
        },
    };
    let mut fields = vec![("provider", Value::from(provider)), ("remote_only", Value::Bool(true))];
    for (key, wire) in [
        ("cursor_url", "cursorUrl"),
        ("cursor_account_email", "cursorAccountEmail"),
        ("cursor_role", "cursorRole"),
        ("cursor_status", "cursorStatus"),
    ] {
        if let Some(v) = chat[wire].as_str().filter(|v| !v.is_empty()) {
            fields.push((key, Value::from(v)));
        }
    }
    fields
}

/// Starts reading `target` for `view`'s open chat `id`, in place of any
/// session it had.
pub(super) fn start(view: &Rc<View>, target: CursorTarget, id: String) {
    let session = Session::new(view, target, id);
    let old = view.open.borrow_mut().as_mut().and_then(|open| open.cursor.replace(session.clone()));
    if let Some(old) = old {
        old.stop();
    }
    session.begin();
}

/// `open`'s chat is let go: its reading stops.
pub(super) fn leave(open: &mut Open) {
    if let Some(session) = open.cursor.take() {
        session.stop();
    }
}

/// The Cursor session `view` has open as `id`.
fn session_of(view: &View, id: &str) -> Option<Rc<Session>> {
    view.open.borrow().as_ref().filter(|open| open.id == id).and_then(|open| open.cursor.clone())
}

/// A message sent from `view` to Cursor chat `id`: `Ok` once Cursor has it,
/// else why not, as a sentence.
pub(super) async fn send(view: &Rc<View>, id: &str, text: String, message_id: String) -> Result<(), String> {
    let session = session_of(view, id).ok_or("Open the chat before sending to it.")?;
    session.send(text, message_id).await
}

/// Chat `id`'s turn stopped, in whichever view has it open.
pub(super) async fn interrupt(id: &str) -> Result<(), String> {
    let session = CHATS.with(|chats| chats.views().iter().find_map(|view| session_of(view, id)));
    match session {
        Some(session) => session.interrupt().await,
        None => Ok(()),
    }
}

// ── the transcript ──────────────────────────────────────────────────────────

/// How a run ended.
pub(super) enum Ended {
    /// Finished (`complete`) or stopped (`aborted`).
    Over(&'static str),
    /// Cursor said it failed.
    Failed(String),
}

/// What one stream frame did.
#[derive(Default)]
pub(super) struct Applied {
    pub frames: Vec<Json>,
    pub ended: Option<Ended>,
    /// The turn is running (a status frame said so).
    pub running: bool,
}

/// The transcript as the chat's view should hold it, kept in step by the
/// frames each change returns (`count` in each, as the engine's carry).
#[derive(Default)]
pub(super) struct Model {
    /// `cursor-cloud:<slot>`: who the entries say wrote them.
    host: String,
    entries: Vec<Json>,
    /// The assistant entry being written.
    open: Option<Writing>,
    /// Tool calls already in the open entry (a repeat updates, never adds).
    tools: HashSet<String>,
    /// Agent: the last stream frame's resume cursor.
    pub cursor: Option<String>,
    /// Bot: what to pass as `afterUpdatedSeq`.
    pub after: Option<String>,
    /// Bot: entries shown, by sequence, with the text shown.
    known: HashMap<u64, String>,
    /// Bot: this device's sends the server hasn't echoed yet (id, text).
    echoes: Vec<(String, String)>,
    seq: u64,
}

struct Writing {
    id: String,
    /// Bot: the sequence number this entry shows.
    bot_seq: Option<u64>,
}

fn entry(id: &str, role: &str, parts: Vec<Json>, created_at: i64, device: &str, status: &str) -> Json {
    json!({ "id": id, "role": role, "parts": parts, "createdAt": created_at, "deviceId": device, "status": status })
}

fn words_part(id: &str, kind: &str, text: &str) -> Json {
    json!({ "id": id, "kind": kind, "text": text })
}

pub(super) fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

impl Model {
    pub(super) fn new(host: String) -> Self {
        Self { host, ..Self::default() }
    }

    #[cfg(test)]
    pub(super) fn entries(&self) -> &[Json] {
        &self.entries
    }

    fn index_of(&self, id: &str) -> Option<usize> {
        self.entries.iter().rposition(|e| e["id"].as_str() == Some(id))
    }

    fn reset_frame(&self) -> Json {
        json!({ "reset": self.entries, "count": self.entries.len() })
    }

    fn upsert_frame(&self, id: &str) -> Vec<Json> {
        let Some(at) = self.index_of(id) else { return Vec::new() };
        let after = at.checked_sub(1).map_or(Json::Null, |before| self.entries[before]["id"].clone());
        vec![json!({ "upsert": [{ "entry": self.entries[at], "after": after }], "count": self.entries.len() })]
    }

    fn append_frame(&self, id: &str, part: &Json, delta: &str, len: usize) -> Json {
        json!({ "append": [{ "entry": id, "part": part, "text": delta, "len": len }], "count": self.entries.len() })
    }

    fn next_id(&mut self, prefix: &str) -> String {
        self.seq += 1;
        format!("{prefix}{}", self.seq)
    }

    /// The conversation as it stood, whole. A run still going replays its
    /// own output over the stream, so its unfinished reply is left out.
    pub(super) fn show_transcript(&mut self, transcript: &CursorCloudTranscript, base_ms: i64) -> Vec<Json> {
        let active = transcript.active_run().is_some();
        let mut messages: Vec<_> = transcript.messages.iter().collect();
        if active {
            while messages.last().is_some_and(|m| !m.is_user()) {
                messages.pop();
            }
        }
        self.open = None;
        self.tools.clear();
        self.entries = messages
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let id = if m.id.is_empty() { format!("cursor-m{i}") } else { format!("cursor-m-{}", m.id) };
                let user = m.is_user();
                entry(&id, if user { "user" } else { "assistant" }, vec![words_part("t0", "text", &m.text)], base_ms + i as i64, &self.host, "complete")
            })
            .collect();
        vec![self.reset_frame()]
    }

    /// The conversation can't be read: it says why, until it can.
    pub(super) fn show_error(&mut self, message: &str, now: i64) -> Vec<Json> {
        self.open = None;
        self.tools.clear();
        self.entries = vec![entry(
            "cursor-load-error",
            "assistant",
            vec![json!({ "id": "e0", "kind": "error", "message": message })],
            now,
            &self.host,
            "complete",
        )];
        vec![self.reset_frame()]
    }

    /// A message sent from here, shown at once (an open reply is closed
    /// first: what streams after a steer is a new entry below it).
    pub(super) fn user_echo(&mut self, id: &str, text: &str, now: i64, device: &str, bot: bool) -> Vec<Json> {
        let mut frames = self.finish_open("complete");
        self.entries.push(entry(id, "user", vec![words_part("t0", "text", text)], now, device, "complete"));
        if bot {
            self.echoes.push((id.to_owned(), text.to_owned()));
        }
        frames.extend(self.upsert_frame(id));
        frames
    }

    /// A message that didn't go, taken out again.
    pub(super) fn remove_echo(&mut self, id: &str) -> Vec<Json> {
        self.echoes.retain(|(echo, _)| echo != id);
        let before = self.entries.len();
        self.entries.retain(|e| e["id"].as_str() != Some(id));
        if self.entries.len() == before {
            return Vec::new();
        }
        vec![json!({ "remove": [id], "count": self.entries.len() })]
    }

    /// An error said in the transcript (a send or a stop that failed).
    pub(super) fn push_error(&mut self, message: &str, now: i64) -> Vec<Json> {
        let mut frames = self.finish_open("complete");
        let id = self.next_id("cursor-e-");
        let host = self.host.clone();
        self.entries.push(entry(&id, "assistant", vec![json!({ "id": "e0", "kind": "error", "message": message })], now, &host, "complete"));
        frames.extend(self.upsert_frame(&id));
        frames
    }

    /// The assistant entry being written, opened if there is none. Whether
    /// it was just opened.
    fn ensure_open(&mut self, now: i64) -> (usize, bool) {
        if let Some(at) = self.open.as_ref().and_then(|w| self.index_of(&w.id)) {
            return (at, false);
        }
        let id = self.next_id("cursor-a-");
        let host = self.host.clone();
        self.entries.push(entry(&id, "assistant", Vec::new(), now, &host, "streaming"));
        self.open = Some(Writing { id, bot_seq: None });
        (self.entries.len() - 1, true)
    }

    fn finish_open(&mut self, status: &str) -> Vec<Json> {
        let Some(writing) = self.open.take() else { return Vec::new() };
        let Some(at) = self.index_of(&writing.id) else { return Vec::new() };
        self.entries[at]["status"] = Json::from(status);
        self.upsert_frame(&writing.id)
    }

    /// Words of the open entry's last part when it is `kind`, else a part of
    /// their own.
    fn fold_words(&mut self, kind: &str, delta: &str, now: i64) -> Vec<Json> {
        if delta.is_empty() {
            return Vec::new();
        }
        let (at, opened) = self.ensure_open(now);
        let id = self.entries[at]["id"].as_str().unwrap_or_default().to_owned();
        let grew = {
            let parts = self.entries[at]["parts"].as_array_mut().expect("parts");
            match parts.last_mut().filter(|last| last["kind"].as_str() == Some(kind)) {
                Some(last) => {
                    let mut text = last["text"].as_str().unwrap_or_default().to_owned();
                    text.push_str(delta);
                    let len = text.len();
                    let part = last["id"].clone();
                    last["text"] = Json::String(text);
                    Some((part, len))
                }
                None => {
                    // (Named apart from a tool's, whose id is Cursor's call id.)
                    let part = format!("{}-{}", if kind == "text" { "text" } else { "think" }, parts.len());
                    parts.push(words_part(&part, kind, delta));
                    None
                }
            }
        };
        match grew {
            Some((part, len)) if !opened => vec![self.append_frame(&id, &part, delta, len)],
            _ => self.upsert_frame(&id),
        }
    }

    fn fold_tool(&mut self, call_id: &str, name: &str, status: &str, args: Option<&Json>, result: Option<&Json>, now: i64) -> Vec<Json> {
        let (at, _) = self.ensure_open(now);
        let id = self.entries[at]["id"].as_str().unwrap_or_default().to_owned();
        let mut changed = false;
        if self.tools.insert(call_id.to_owned()) {
            let part = json!({ "id": call_id, "kind": "tool", "call": tool_call(name, args), "isError": false, "resolved": false });
            self.entries[at]["parts"].as_array_mut().expect("parts").push(part);
            changed = true;
        }
        if status != "running" {
            let (output, failed) = tool_output(result);
            let part = self.entries[at]["parts"].as_array_mut().expect("parts").iter_mut().find(|p| p["id"].as_str() == Some(call_id));
            if let Some(part) = part {
                part["resolved"] = Json::Bool(true);
                part["isError"] = Json::Bool(failed);
                if let Some(output) = output {
                    part["output"] = Json::String(output);
                }
                changed = true;
            }
        }
        if changed { self.upsert_frame(&id) } else { Vec::new() }
    }

    /// One stream frame into the transcript.
    pub(super) fn apply_stream(&mut self, frame: CursorCloudStreamFrame, now: i64) -> Applied {
        let mut applied = Applied::default();
        if let Some(cursor) = frame.cursor() {
            self.cursor = Some(cursor.to_owned());
        }
        match frame {
            CursorCloudStreamFrame::Status { state, .. } => match state.as_str() {
                "starting" | "running" | "waiting" => applied.running = true,
                "finished" => applied.ended = Some(Ended::Over("complete")),
                "cancelled" | "expired" => applied.ended = Some(Ended::Over("aborted")),
                "error" => applied.ended = Some(Ended::Failed("The run failed.".into())),
                _ => {}
            },
            CursorCloudStreamFrame::Assistant { text, .. } => applied.frames = self.fold_words("text", &text, now),
            CursorCloudStreamFrame::Thinking { text, .. } => applied.frames = self.fold_words("reasoning", &text, now),
            CursorCloudStreamFrame::Tool { call_id, name, status, args, result, .. } => {
                applied.frames = self.fold_tool(&call_id, &name, &status, args.as_ref(), result.as_ref(), now);
            }
            CursorCloudStreamFrame::Result { status, text, error, .. } => {
                // The answer, when nothing streamed it.
                let said = self.open.as_ref().and_then(|w| self.index_of(&w.id)).is_some_and(|at| {
                    self.entries[at]["parts"].as_array().is_some_and(|parts| parts.iter().any(|p| p["kind"].as_str() == Some("text")))
                });
                if let Some(text) = text.filter(|t| !said && !t.trim().is_empty()) {
                    applied.frames = self.fold_words("text", &text, now);
                }
                applied.ended = Some(match (error, status.as_str()) {
                    (Some(error), _) => Ended::Failed(error.message),
                    (None, "cancelled" | "expired") => Ended::Over("aborted"),
                    (None, "error") => Ended::Failed("The run failed.".into()),
                    _ => Ended::Over("complete"),
                });
            }
            CursorCloudStreamFrame::Error { message, code, .. } => {
                applied.ended = Some(Ended::Failed(if message.is_empty() { code } else { message }));
            }
            CursorCloudStreamFrame::Done { .. } => applied.ended = Some(Ended::Over("complete")),
            CursorCloudStreamFrame::Interaction { .. } | CursorCloudStreamFrame::Heartbeat { .. } => {}
        }
        applied
    }

    /// The run is over: its entry closed, and why said if it failed.
    pub(super) fn end_turn(&mut self, ended: Ended, now: i64) -> Vec<Json> {
        self.tools.clear();
        match ended {
            Ended::Over(status) => self.finish_open(status),
            Ended::Failed(message) => {
                let mut frames = self.finish_open("aborted");
                frames.extend(self.push_error(&message, now));
                frames
            }
        }
    }

    /// A bot's entries (all of them, `whole`, or those changed since the
    /// last read) into the transcript, and whether its turn is over.
    pub(super) fn show_bot(&mut self, result: CursorCloudBotEntries, now: i64, whole: bool) -> (Vec<Json>, bool) {
        let idle = result.turn.is_idle();
        let mut entries: Vec<_> = result.entries.into_iter().filter_map(|e| Some((e.seq.parse::<u64>().ok()?, e))).collect();
        entries.sort_by_key(|(seq, _)| *seq);
        let last = entries.len().saturating_sub(1);
        if !result.cursor.is_empty() {
            self.after = Some(result.cursor);
        }
        let mut frames = Vec::new();
        for (i, (seq, e)) in entries.into_iter().enumerate() {
            let text = e.text.clone().unwrap_or_default();
            let id = format!("cursor-bot-{seq}");
            if let Some(shown) = self.known.get(&seq).cloned() {
                // An entry Cursor changed (one still being written, or
                // finished since the last read) shows what it says now.
                if shown != text {
                    self.known.insert(seq, text.clone());
                    frames.extend(self.grow(&id, bot_parts(&e.kind, &text)));
                }
                continue;
            }
            self.known.insert(seq, text.clone());
            if text.trim().is_empty() {
                continue;
            }
            frames.extend(self.finish_open("complete"));
            let created_at = e.created_at.unwrap_or(now);
            match e.role.as_deref() {
                Some("user") => {
                    // Our own send, coming back: it is already shown.
                    if let Some(at) = self.echoes.iter().position(|(_, t)| t.trim() == text.trim()) {
                        self.echoes.remove(at);
                    } else {
                        let host = self.host.clone();
                        self.entries.push(entry(&id, "user", vec![words_part("t0", "text", &text)], created_at, &host, "complete"));
                        frames.extend(self.upsert_frame(&id));
                    }
                }
                role => {
                    let host = self.host.clone();
                    let writing = i == last && !idle;
                    let role = if role == Some("system") { "system" } else { "assistant" };
                    let status = if writing { "streaming" } else { "complete" };
                    self.entries.push(entry(&id, role, bot_parts(&e.kind, &text), created_at, &host, status));
                    if writing {
                        self.open = Some(Writing { id: id.clone(), bot_seq: Some(seq) });
                    }
                    frames.extend(self.upsert_frame(&id));
                }
            }
        }
        if idle {
            frames.extend(self.finish_open("complete"));
        }
        if whole {
            frames = vec![self.reset_frame()];
        }
        (frames, idle)
    }

    /// An entry's parts replaced by `parts`: as more words when they only
    /// grew, else it whole.
    fn grow(&mut self, id: &str, parts: Vec<Json>) -> Vec<Json> {
        let Some(at) = self.index_of(id) else { return Vec::new() };
        let old = self.entries[at]["parts"][0].clone();
        let new = parts.first().cloned().unwrap_or(Json::Null);
        self.entries[at]["parts"] = Json::Array(parts);
        if let (Some(before), Some(now)) = (old["text"].as_str(), new["text"].as_str())
            && old["id"] == new["id"]
            && now.len() > before.len()
            && now.starts_with(before)
        {
            return vec![self.append_frame(id, &new["id"], &now[before.len()..], now.len())];
        }
        self.upsert_frame(id)
    }
}

/// A bot entry's body: its thinking, or its words.
fn bot_parts(kind: &str, text: &str) -> Vec<Json> {
    let kind = kind.to_ascii_lowercase();
    if kind.contains("think") || kind.contains("reason") {
        vec![words_part("r0", "reasoning", text)]
    } else {
        vec![words_part("t0", "text", text)]
    }
}

/// Cursor's tool names, as the chips Zeron draws for the same work.
fn tool_call(name: &str, args: Option<&Json>) -> Json {
    let arg = |keys: &[&str]| keys.iter().find_map(|key| args?.get(*key)?.as_str()).map(str::to_owned);
    let or_empty = |keys: &[&str]| arg(keys).unwrap_or_default();
    match name.to_ascii_lowercase().as_str() {
        "shell" | "bash" | "terminal" | "exec" | "run_terminal_cmd" => json!({ "kind": "exec", "command": or_empty(&["command", "cmd"]) }),
        "read" | "read_file" | "readfile" => json!({ "kind": "readFile", "path": or_empty(&["path", "file_path", "target_file"]) }),
        "write" | "write_file" | "writefile" => json!({ "kind": "writeFile", "path": or_empty(&["path", "file_path"]) }),
        "edit" | "edit_file" | "editfile" | "str_replace" => json!({ "kind": "editFile", "path": or_empty(&["path", "file_path", "target_file"]) }),
        "glob" => json!({ "kind": "glob", "pattern": or_empty(&["pattern", "glob_pattern"]) }),
        "grep" | "search" | "ripgrep" => {
            let mut call = json!({ "kind": "search", "pattern": or_empty(&["pattern", "query"]) });
            if let Some(path) = arg(&["path"]) {
                call["path"] = Json::from(path);
            }
            call
        }
        "web_fetch" | "webfetch" => json!({ "kind": "webFetch", "url": or_empty(&["url"]) }),
        "web_search" | "websearch" => json!({ "kind": "webSearch", "query": or_empty(&["query", "search_term"]) }),
        _ => {
            let mut call = json!({ "kind": "unknown", "name": name });
            if let Some(args) = args.filter(|a| !a.is_null()) {
                call["input"] = args.clone();
            }
            call
        }
    }
}

/// A finished tool's output as text, and whether it failed.
fn tool_output(result: Option<&Json>) -> (Option<String>, bool) {
    let Some(result) = result.filter(|r| !r.is_null()) else { return (None, false) };
    let failed = result.get("isError").and_then(Json::as_bool).unwrap_or(false) || result.get("error").is_some_and(|e| !e.is_null());
    let text = match result {
        Json::String(text) => text.clone(),
        other => other.to_string(),
    };
    (Some(text.chars().take(4000).collect()), failed)
}

// ── the session ─────────────────────────────────────────────────────────────

struct State {
    model: Model,
    /// Moves on every new stream and on a stop: an older one's frames and
    /// waits are dropped.
    epoch: u64,
    stopped: bool,
    loaded: bool,
    running: bool,
    stream: Option<Watch>,
    /// Frames came since the stream opened, and it said it broke.
    got: bool,
    broke: bool,
    failures: usize,
    empty: u32,
    /// A bot's poll waits no longer.
    wake: bool,
}

pub(super) struct Session {
    view: Weak<View>,
    /// The view's generation when it began: a view moved on drops its frames.
    generation: u64,
    target: CursorTarget,
    chat_id: String,
    state: RefCell<State>,
}

impl Session {
    fn new(view: &Rc<View>, target: CursorTarget, chat_id: String) -> Rc<Self> {
        let host = device_id(target.slot());
        Rc::new(Self {
            view: Rc::downgrade(view),
            generation: view.generation.get(),
            target,
            chat_id,
            state: RefCell::new(State {
                model: Model::new(host),
                epoch: 0,
                stopped: false,
                loaded: false,
                running: false,
                stream: None,
                got: false,
                broke: false,
                failures: 0,
                empty: 0,
                wake: false,
            }),
        })
    }

    fn begin(self: &Rc<Self>) {
        let (this, epoch) = (self.clone(), self.state.borrow().epoch);
        engine::get().spawn(async move {
            match this.target.clone() {
                CursorTarget::Agent { slot, agent_id } => this.run_agent(epoch, slot, agent_id).await,
                CursorTarget::Bot { slot, bot_id } => this.run_bot(epoch, slot, bot_id).await,
            }
        });
    }

    fn stop(&self) {
        let stream = {
            let mut st = self.state.borrow_mut();
            st.stopped = true;
            st.epoch += 1;
            st.running = false;
            st.stream.take()
        };
        drop(stream);
        RUNNING.with(|r| r.borrow_mut().remove(&self.chat_id));
    }

    fn stale(&self, epoch: u64) -> bool {
        let st = self.state.borrow();
        st.stopped || st.epoch != epoch
    }

    fn rpc(&self) -> Option<crate::engine::rpc::Rpc> {
        self.view
            .upgrade()
            .and_then(|view| view.rpc.borrow().clone())
            .filter(|rpc| !rpc.is_closed())
            .or_else(|| engine::get().current())
    }

    /// Frames to the chat's view, if it still shows this chat. Never with
    /// the state borrowed: the view publishes as it hears them.
    fn deliver(&self, frames: Vec<Json>) {
        let Some(view) = self.view.upgrade() else { return };
        if view.generation.get() != self.generation || view.open_id().as_deref() != Some(self.chat_id.as_str()) {
            return;
        }
        for frame in frames {
            view.heard_frame(frame);
        }
    }

    fn set_running(&self, on: bool) {
        if self.state.borrow().stopped {
            return;
        }
        if std::mem::replace(&mut self.state.borrow_mut().running, on) == on {
            return;
        }
        RUNNING.with(|r| {
            if on {
                r.borrow_mut().insert(self.chat_id.clone());
            } else {
                r.borrow_mut().remove(&self.chat_id);
            }
        });
        if let Some(view) = self.view.upgrade()
            && view.generation.get() == self.generation
        {
            view.publish_session();
            view.publish_messages();
        }
        CHATS.with(|chats| chats.publish_views());
    }

    fn is_running(&self) -> bool {
        self.state.borrow().running
    }

    async fn call(&self, method: &str, params: Json) -> Result<Json, String> {
        engine::get().call(method, params).await
    }

    async fn nap(&self, epoch: u64, wait: Duration) -> bool {
        let mut waited = Duration::ZERO;
        let tick = Duration::from_millis(100);
        while waited < wait {
            if self.stale(epoch) {
                return false;
            }
            if std::mem::take(&mut self.state.borrow_mut().wake) {
                return true;
            }
            zgx::timer::sleep(tick).await;
            waited += tick;
        }
        !self.stale(epoch)
    }

    fn base_ms(&self) -> i64 {
        CHATS
            .with(|chats| chats.chat(&self.chat_id))
            .and_then(|chat| chat["createdAt"].as_str().and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok()).map(|at| at.timestamp_millis()))
            .unwrap_or_else(now_ms)
    }

    // ── an agent chat ───────────────────────────────────────────────────────

    async fn run_agent(self: Rc<Self>, epoch: u64, slot: String, agent: String) {
        let mut attempt = 0;
        let transcript = loop {
            if self.stale(epoch) {
                return;
            }
            match self.call("CursorCloudTranscript", json!({ "slotId": slot, "agentId": agent })).await {
                Ok(reply) => match serde_json::from_value::<CursorCloudTranscript>(reply) {
                    Ok(transcript) => break transcript,
                    Err(error) => eprintln!("zeron-zgx: cursor cloud: transcript unreadable: {error}"),
                },
                Err(error) => {
                    eprintln!("zeron-zgx: cursor cloud: transcript failed: {}", error.lines().next().unwrap_or_default());
                    if attempt == 0 && !self.state.borrow().loaded {
                        let frames = self.state.borrow_mut().model.show_error(&format!("Couldn't load this chat from Cursor: {}", crate::cursor_cloud::words(&error)), now_ms());
                        self.deliver(frames);
                    }
                }
            }
            let wait = BACKOFF[attempt.min(BACKOFF.len() - 1)];
            attempt += 1;
            zgx::timer::sleep(wait).await;
        };
        if self.stale(epoch) {
            return;
        }
        let active = transcript.active_run().is_some();
        let frames = {
            let mut st = self.state.borrow_mut();
            st.loaded = true;
            st.model.show_transcript(&transcript, self.base_ms())
        };
        self.deliver(frames);
        if active {
            self.set_running(true);
            self.follow();
        }
    }

    /// Follows the latest run, in place of any stream before it.
    fn follow(self: &Rc<Self>) {
        let CursorTarget::Agent { slot, agent_id } = &self.target else { return };
        let Some(rpc) = self.rpc() else { return };
        let (epoch, cursor) = {
            let mut st = self.state.borrow_mut();
            if st.stopped {
                return;
            }
            st.epoch += 1;
            st.got = false;
            st.broke = false;
            st.stream = None;
            (st.epoch, st.model.cursor.clone())
        };
        let mut params = json!({ "slotId": slot, "agentId": agent_id });
        if let Some(cursor) = cursor {
            params["cursor"] = Json::from(cursor);
        }
        let (on_item, on_end) = (Rc::downgrade(self), Rc::downgrade(self));
        let watch = rpc.watch_ending(
            "CursorCloudWatchAgentStream",
            params,
            move |item| {
                if let Some(me) = on_item.upgrade() {
                    me.heard_stream(epoch, item);
                }
            },
            move |why| {
                if let Some(me) = on_end.upgrade() {
                    me.stream_ended(epoch, why);
                }
            },
        );
        let mut st = self.state.borrow_mut();
        if st.epoch == epoch && !st.stopped {
            st.stream = Some(watch);
        }
    }

    fn heard_stream(self: &Rc<Self>, epoch: u64, item: Json) {
        if self.stale(epoch) {
            return;
        }
        let Ok(frame) = serde_json::from_value::<CursorCloudStreamFrame>(item) else { return };
        // The engine's word for a stream that broke: the end that follows
        // reconnects, as for any other.
        if let CursorCloudStreamFrame::Error { code, .. } = &frame
            && code == "stream"
        {
            self.state.borrow_mut().broke = true;
            return;
        }
        let applied = {
            let mut st = self.state.borrow_mut();
            st.got = true;
            st.failures = 0;
            st.model.apply_stream(frame, now_ms())
        };
        self.deliver(applied.frames);
        if applied.running {
            self.set_running(true);
        }
        if let Some(ended) = applied.ended {
            self.end_turn(ended);
        }
    }

    fn stream_ended(self: &Rc<Self>, epoch: u64, why: String) {
        if why == "closed" {
            // (The engine's connection went: the next one starts this chat again.)
            return;
        }
        let (wait, over) = {
            let mut st = self.state.borrow_mut();
            if st.stopped || st.epoch != epoch || !st.running {
                return;
            }
            st.stream = None;
            let errored = why != "done" || st.broke;
            if st.got {
                st.empty = 0;
            } else {
                st.empty += 1;
            }
            st.failures = if errored { st.failures + 1 } else { 0 };
            let over = if st.failures > BACKOFF.len() {
                Some(Ended::Failed(format!("Lost the connection to Cursor: {why}")))
            } else if !errored && st.empty >= EMPTY_RECONNECTS {
                Some(Ended::Over("complete"))
            } else {
                None
            };
            (BACKOFF[st.failures.max(st.empty as usize).min(BACKOFF.len() - 1)], over)
        };
        if let Some(ended) = over {
            self.end_turn(ended);
            return;
        }
        let this = self.clone();
        engine::get().spawn(async move {
            zgx::timer::sleep(wait).await;
            if !this.stale(epoch) {
                this.follow();
            }
        });
    }

    fn end_turn(self: &Rc<Self>, ended: Ended) {
        let (frames, stream) = {
            let mut st = self.state.borrow_mut();
            st.epoch += 1;
            (st.model.end_turn(ended, now_ms()), st.stream.take())
        };
        drop(stream);
        self.deliver(frames);
        self.set_running(false);
    }

    // ── a bot ───────────────────────────────────────────────────────────────

    async fn run_bot(self: Rc<Self>, epoch: u64, slot: String, bot: String) {
        let mut attempt = 0;
        loop {
            if self.stale(epoch) {
                return;
            }
            match self.call("CursorCloudBotEntries", json!({ "slotId": slot, "botId": bot })).await {
                Ok(reply) => match serde_json::from_value::<CursorCloudBotEntries>(reply) {
                    Ok(entries) => {
                        let (frames, idle) = {
                            let mut st = self.state.borrow_mut();
                            st.loaded = true;
                            st.model.show_bot(entries, now_ms(), true)
                        };
                        self.deliver(frames);
                        self.set_running(!idle);
                        break;
                    }
                    Err(error) => eprintln!("zeron-zgx: cursor cloud: bot entries unreadable: {error}"),
                },
                Err(error) => {
                    eprintln!("zeron-zgx: cursor cloud: bot read failed: {}", error.lines().next().unwrap_or_default());
                    if attempt == 0 && !self.state.borrow().loaded {
                        let frames = self.state.borrow_mut().model.show_error(&format!("Couldn't load this bot from Cursor: {}", crate::cursor_cloud::words(&error)), now_ms());
                        self.deliver(frames);
                    }
                }
            }
            let wait = BACKOFF[attempt.min(BACKOFF.len() - 1)];
            attempt += 1;
            zgx::timer::sleep(wait).await;
        }
        loop {
            let wait = if self.is_running() { BOT_POLL_RUNNING } else { BOT_POLL_IDLE };
            if !self.nap(epoch, wait).await {
                return;
            }
            let after = self.state.borrow().model.after.clone();
            let mut params = json!({ "slotId": slot, "botId": bot });
            if let Some(after) = after {
                params["afterUpdatedSeq"] = Json::from(after);
            }
            match self.call("CursorCloudBotEntries", params).await {
                Ok(reply) => {
                    let Ok(entries) = serde_json::from_value::<CursorCloudBotEntries>(reply) else { continue };
                    if self.stale(epoch) {
                        return;
                    }
                    let (frames, idle) = self.state.borrow_mut().model.show_bot(entries, now_ms(), false);
                    self.deliver(frames);
                    self.set_running(!idle);
                }
                Err(error) => eprintln!("zeron-zgx: cursor cloud: bot poll failed: {}", error.lines().next().unwrap_or_default()),
            }
        }
    }

    // ── sending ─────────────────────────────────────────────────────────────

    async fn send(self: Rc<Self>, text: String, message_id: String) -> Result<(), String> {
        let text = text.trim_end().to_owned();
        if text.trim().is_empty() {
            return Err("Write a message first.".into());
        }
        if !self.state.borrow().loaded {
            return Err("This chat is still loading. Try again in a moment.".into());
        }
        let busy = self.is_running();
        let device = CHATS.with(|chats| chats.here.borrow().clone()).unwrap_or_default();
        let bot = matches!(self.target, CursorTarget::Bot { .. });
        let frames = self.state.borrow_mut().model.user_echo(&message_id, &text, now_ms(), &device, bot);
        self.deliver(frames);
        self.set_running(true);
        let sent = match &self.target {
            CursorTarget::Agent { slot, agent_id } if busy => {
                let steered = self.call("CursorCloudSteer", json!({ "slotId": slot, "agentId": agent_id, "prompt": text })).await;
                if steered.is_ok() && self.state.borrow().stream.is_none() {
                    self.follow();
                }
                steered
            }
            CursorTarget::Agent { slot, agent_id } => {
                let started = self.call("CursorCloudSend", json!({ "slotId": slot, "agentId": agent_id, "prompt": text })).await;
                if started.is_ok() {
                    self.state.borrow_mut().model.cursor = None;
                    self.follow();
                }
                started
            }
            CursorTarget::Bot { slot, bot_id } => {
                let sent = self.call("CursorCloudBotSend", json!({ "slotId": slot, "botId": bot_id, "text": text, "messageId": message_id })).await;
                if sent.is_ok() {
                    self.state.borrow_mut().wake = true;
                }
                sent
            }
        };
        match sent {
            Ok(_) => Ok(()),
            Err(error) => {
                eprintln!("zeron-zgx: cursor cloud: send failed: {}", error.lines().next().unwrap_or_default());
                let frames = self.state.borrow_mut().model.remove_echo(&message_id);
                self.deliver(frames);
                if !busy {
                    self.set_running(false);
                }
                Err(crate::cursor_cloud::words(&error))
            }
        }
    }

    async fn interrupt(self: Rc<Self>) -> Result<(), String> {
        if !self.is_running() {
            return Ok(());
        }
        let stopped = match &self.target {
            CursorTarget::Agent { slot, agent_id } => self.call("CursorCloudCancel", json!({ "slotId": slot, "agentId": agent_id })).await,
            CursorTarget::Bot { slot, bot_id } => self.call("CursorCloudBotInterrupt", json!({ "slotId": slot, "botId": bot_id })).await,
        };
        match stopped {
            Ok(_) => {
                match self.target {
                    CursorTarget::Agent { .. } => self.end_turn(Ended::Over("aborted")),
                    CursorTarget::Bot { .. } => self.state.borrow_mut().wake = true,
                }
                Ok(())
            }
            Err(error) => {
                let said = crate::cursor_cloud::words(&error);
                let frames = self.state.borrow_mut().model.push_error(&format!("Couldn't stop: {said}"), now_ms());
                self.deliver(frames);
                Err(said)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::{Entry, apply};
    use zeron_proto::cursor_cloud::{CursorCloudBotEntry, CursorCloudBotTurn, CursorCloudError, CursorCloudMessage, CursorCloudRun};

    /// The chat view's copy, kept in step by frames as it keeps its own.
    struct Copy(Vec<Entry>);

    impl Copy {
        fn hear(&mut self, frames: Vec<Json>) {
            for mut frame in frames {
                apply(&mut self.0, &mut frame).expect("a frame in step with the copy");
            }
        }

        fn json(&self) -> Vec<Json> {
            self.0.iter().map(|e| e.json.clone().expect("whole entry")).collect()
        }
    }

    fn model() -> (Model, Copy) {
        (Model::new("cursor-cloud:k1".into()), Copy(Vec::new()))
    }

    fn assistant(words: &str) -> CursorCloudStreamFrame {
        CursorCloudStreamFrame::Assistant { text: words.into(), cursor: Some("c".into()) }
    }

    fn message(id: &str, role: &str, text: &str) -> CursorCloudMessage {
        CursorCloudMessage { id: id.into(), role: role.into(), text: text.into() }
    }

    fn run(active: bool) -> CursorCloudRun {
        CursorCloudRun { id: "r1".into(), active, ..Default::default() }
    }

    #[test]
    fn ids_say_what_is_on_cursor() {
        assert_eq!(target_of("cursor-agent:k1:a9"), Some(CursorTarget::Agent { slot: "k1".into(), agent_id: "a9".into() }));
        assert_eq!(target_of("cursor-bot:k1:77"), Some(CursorTarget::Bot { slot: "k1".into(), bot_id: "77".into() }));
        assert_eq!(target_of("cursor-agent:k1"), None);
        assert_eq!(target_of("0a1b2c"), None);
    }

    #[test]
    fn a_transcript_is_a_reset_and_a_live_runs_unfinished_reply_is_left_to_the_stream() {
        let (mut m, mut copy) = model();
        let transcript = CursorCloudTranscript {
            messages: vec![message("1", "user", "hi"), message("2", "assistant", "hello"), message("3", "user", "go on"), message("4", "assistant", "half")],
            runs: vec![run(true)],
            ..Default::default()
        };
        copy.hear(m.show_transcript(&transcript, 1_000));
        let json = copy.json();
        assert_eq!(json.iter().map(|e| e["id"].as_str().unwrap()).collect::<Vec<_>>(), ["cursor-m-1", "cursor-m-2", "cursor-m-3"]);
        assert_eq!(json[1]["role"], "assistant");
        assert_eq!(json[1]["parts"][0]["text"], "hello");
        assert_eq!(json[0]["deviceId"], "cursor-cloud:k1");
        // Finished: all of it.
        let (mut m, mut copy) = model();
        let done = CursorCloudTranscript { runs: vec![run(false)], ..transcript };
        copy.hear(m.show_transcript(&done, 1_000));
        assert_eq!(copy.json().len(), 4);
    }

    #[test]
    fn a_stream_writes_one_reply_whose_words_grow_and_whose_tools_resolve() {
        let (mut m, mut copy) = model();
        copy.hear(m.user_echo("u1", "fix it", 10, "here", false));
        let mut take = |m: &mut Model, frame: CursorCloudStreamFrame| {
            let applied = m.apply_stream(frame, 20);
            copy.hear(applied.frames);
            applied.ended
        };
        assert!(take(&mut m, CursorCloudStreamFrame::Thinking { text: "hm".into(), cursor: None }).is_none());
        assert!(take(&mut m, CursorCloudStreamFrame::Thinking { text: "m".into(), cursor: None }).is_none());
        assert!(take(&mut m, assistant("Look")).is_none());
        assert!(take(&mut m, assistant("ing")).is_none());
        let tool = |status: &str, result: Option<Json>| CursorCloudStreamFrame::Tool {
            call_id: "t1".into(),
            name: "shell".into(),
            status: status.into(),
            target_agent_id: None,
            args: Some(json!({ "command": "ls" })),
            result,
            cursor: Some("c9".into()),
        };
        assert!(take(&mut m, tool("running", None)).is_none());
        // (A repeat of the same call, still running, changes nothing.)
        assert!(take(&mut m, tool("running", None)).is_none());
        assert!(take(&mut m, tool("completed", Some(json!("a.rs\nb.rs")))).is_none());
        assert!(take(&mut m, assistant("Done")).is_none());
        let ended = take(&mut m, CursorCloudStreamFrame::Done { cursor: None });
        assert!(matches!(ended, Some(Ended::Over("complete"))));
        copy.hear(m.end_turn(Ended::Over("complete"), 30));
        let json = copy.json();
        assert_eq!(json.len(), 2, "the prompt and one reply");
        let reply = &json[1];
        assert_eq!(reply["status"], "complete");
        let parts = reply["parts"].as_array().unwrap();
        assert_eq!(parts.iter().map(|p| p["kind"].as_str().unwrap()).collect::<Vec<_>>(), ["reasoning", "text", "tool", "text"]);
        assert_eq!(parts[0]["text"], "hmm");
        assert_eq!(parts[1]["text"], "Looking");
        assert_eq!(parts[2]["call"], json!({ "kind": "exec", "command": "ls" }));
        assert_eq!((parts[2]["resolved"].as_bool(), parts[2]["isError"].as_bool(), parts[2]["output"].as_str()), (Some(true), Some(false), Some("a.rs\nb.rs")));
        assert_eq!(m.cursor.as_deref(), Some("c"), "the resume cursor is the last frame's");
        assert_eq!(json, m.entries());
    }

    #[test]
    fn a_result_with_no_streamed_words_is_the_answer_and_a_failure_is_said() {
        let (mut m, mut copy) = model();
        let applied = m.apply_stream(
            CursorCloudStreamFrame::Result { run_id: None, status: "finished".into(), text: Some("42".into()), duration_ms: None, error: None, cursor: None },
            5,
        );
        copy.hear(applied.frames);
        assert!(matches!(applied.ended, Some(Ended::Over("complete"))));
        assert_eq!(copy.json()[0]["parts"][0]["text"], "42");
        // Said already: not said twice.
        let (mut m, mut copy) = model();
        copy.hear(m.apply_stream(assistant("42"), 5).frames);
        let applied = m.apply_stream(
            CursorCloudStreamFrame::Result { run_id: None, status: "finished".into(), text: Some("42".into()), duration_ms: None, error: None, cursor: None },
            6,
        );
        assert!(applied.frames.is_empty());
        // Failed: the reply stops short and an error follows it.
        let error = CursorCloudError { code: "x".into(), message: "Out of credits".into() };
        let applied = m.apply_stream(CursorCloudStreamFrame::Result { run_id: None, status: "error".into(), text: None, duration_ms: None, error: Some(error), cursor: None }, 7);
        let Some(Ended::Failed(why)) = applied.ended else { panic!("failed") };
        copy.hear(m.end_turn(Ended::Failed(why), 8));
        let json = copy.json();
        assert_eq!(json[0]["status"], "aborted");
        assert_eq!(json[1]["parts"][0], json!({ "id": "e0", "kind": "error", "message": "Out of credits" }));
    }

    #[test]
    fn a_steer_closes_the_reply_and_what_follows_is_below_it_and_a_failed_send_is_taken_out() {
        let (mut m, mut copy) = model();
        copy.hear(m.apply_stream(assistant("Working"), 5).frames);
        copy.hear(m.user_echo("u2", "also this", 6, "here", false));
        copy.hear(m.apply_stream(assistant("Ok"), 7).frames);
        let json = copy.json();
        assert_eq!(json.iter().map(|e| e["role"].as_str().unwrap()).collect::<Vec<_>>(), ["assistant", "user", "assistant"]);
        assert_eq!(json[0]["status"], "complete");
        assert_eq!(json[2]["status"], "streaming");
        copy.hear(m.remove_echo("u2"));
        assert_eq!(copy.json().len(), 2);
        assert!(m.remove_echo("u2").is_empty(), "already out");
        assert_eq!(copy.json(), m.entries());
    }

    fn bot_entry(seq: u64, role: &str, kind: &str, words: &str) -> CursorCloudBotEntry {
        CursorCloudBotEntry {
            seq: seq.to_string(),
            updated_seq: seq.to_string(),
            kind: kind.into(),
            role: Some(role.into()),
            text: Some(words.into()),
            created_at: Some(100 + seq as i64),
        }
    }

    fn bot_read(entries: Vec<CursorCloudBotEntry>, running: bool) -> CursorCloudBotEntries {
        CursorCloudBotEntries {
            entries,
            cursor: "9".into(),
            turn: CursorCloudBotTurn { idle: !running, in_flight: running, queued: 0, state: String::new() },
            ..Default::default()
        }
    }

    #[test]
    fn a_bot_is_read_whole_then_by_what_changed_and_its_own_sends_are_not_shown_twice() {
        let (mut m, mut copy) = model();
        let (frames, idle) = m.show_bot(bot_read(vec![bot_entry(1, "user", "message", "hi"), bot_entry(2, "assistant", "message", "hel")], true), 50, true);
        copy.hear(frames);
        assert!(!idle);
        assert_eq!(m.after.as_deref(), Some("9"));
        // The newest entry is being written: it grows in place.
        let (frames, _) = m.show_bot(bot_read(vec![bot_entry(2, "assistant", "message", "hello wor")], true), 51, false);
        assert!(frames[0].get("append").is_some(), "more words, not the entry again");
        copy.hear(frames);
        // Our own send: shown at once, and not again when it comes back.
        copy.hear(m.user_echo("u3", "and then?", 52, "here", true));
        let (frames, _) = m.show_bot(
            bot_read(vec![bot_entry(2, "assistant", "message", "hello world"), bot_entry(3, "user", "message", "and then?"), bot_entry(4, "assistant", "thinking", "hmm")], true),
            53,
            false,
        );
        copy.hear(frames);
        let json = copy.json();
        assert_eq!(json.iter().filter(|e| e["role"] == "user").count(), 2);
        assert_eq!(json[1]["parts"][0]["text"], "hello world");
        assert_eq!(json[1]["status"], "complete", "the next entry closes it");
        assert_eq!(json[3]["parts"][0]["kind"], "reasoning");
        assert_eq!(json[3]["status"], "streaming");
        // Idle: the last entry settles.
        let (frames, idle) = m.show_bot(bot_read(vec![bot_entry(4, "assistant", "thinking", "hmm")], false), 54, false);
        copy.hear(frames);
        assert!(idle);
        assert_eq!(copy.json()[3]["status"], "complete");
        assert_eq!(copy.json(), m.entries());
    }

    #[test]
    fn a_chat_that_cannot_be_read_says_why_until_it_can() {
        let (mut m, mut copy) = model();
        copy.hear(m.show_error("Couldn't load this chat from Cursor: Can't reach Zeron right now.", 5));
        assert_eq!(copy.json()[0]["parts"][0]["kind"], "error");
        copy.hear(m.show_transcript(&CursorCloudTranscript { messages: vec![message("1", "user", "hi")], ..Default::default() }, 6));
        assert_eq!(copy.json().len(), 1);
        assert_eq!(copy.json()[0]["id"], "cursor-m-1");
    }

    #[test]
    fn cursors_tool_names_become_the_chips_zeron_draws() {
        assert_eq!(tool_call("Read", Some(&json!({ "target_file": "a.rs" }))), json!({ "kind": "readFile", "path": "a.rs" }));
        assert_eq!(tool_call("grep", Some(&json!({ "pattern": "x", "path": "src" }))), json!({ "kind": "search", "pattern": "x", "path": "src" }));
        assert_eq!(tool_call("deploy", Some(&json!({ "env": "prod" }))), json!({ "kind": "unknown", "name": "deploy", "input": { "env": "prod" } }));
        assert_eq!(tool_output(Some(&json!({ "isError": true, "x": 1 }))).1, true);
        assert_eq!(tool_output(None), (None, false));
    }

    #[test]
    fn what_the_session_says_of_a_cursor_chat() {
        let field = |fields: &[(&'static str, Value)], key: &str| fields.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone());
        let row = json!({ "provider": "cursor-cloud", "cursorUrl": "https://cursor.com/agents/a9", "cursorAccountEmail": "a@b.co", "cursorRole": "worker" });
        let fields = session_fields("cursor-agent:k1:a9", &row);
        assert_eq!(field(&fields, "provider"), Some(Value::from("cursor-cloud")));
        assert_eq!(field(&fields, "remote_only"), Some(Value::Bool(true)));
        assert_eq!(field(&fields, "cursor_url"), Some(Value::from("https://cursor.com/agents/a9")));
        assert_eq!(field(&fields, "cursor_role"), Some(Value::from("worker")));
        // A bot has no page, and no row: its id says what it is.
        let bot = session_fields("cursor-bot:k1:77", &Json::Null);
        assert_eq!(field(&bot, "provider"), Some(Value::from("cursor-grokbot")));
        assert!(field(&bot, "cursor_url").is_none());
        assert!(session_fields("0a1b", &json!({ "title": "x" })).is_empty());
        let chat = bot_chat("cursor-bot:k1:77", &HashMap::new()).unwrap();
        assert_eq!((chat["title"].as_str(), chat["deviceId"].as_str()), (Some("Bot"), Some("cursor-cloud:k1")));
        let known = HashMap::from([("cursor-bot:k1:77".to_owned(), json!({ "name": "Triage", "accountEmail": "a@b.co", "updatedAt": "2026-12-01T00:00:00Z" }))]);
        let chat = bot_chat("cursor-bot:k1:77", &known).unwrap();
        assert_eq!((chat["title"].as_str(), chat["cursorAccountEmail"].as_str()), (Some("Triage"), Some("a@b.co")));
        assert!(bot_chat("cursor-agent:k1:a9", &known).is_none());
    }
}

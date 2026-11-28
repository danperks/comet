//! Agent sleep: a wake time on disk instead of a process on a stopwatch.
//!
//! An agent that wants to wait an hour otherwise has one way to do it: block
//! the turn, usually on a shell `sleep`. That holds the harness child alive for
//! the whole hour, keeps the chat `Working`, and loses the wait entirely if the
//! laptop lid closes. This is the same wait with nothing held: the record goes
//! to disk, the turn ends, and at the wake time the engine delivers a prompt
//! through the durable command ledger.
//!
//! Delivery reuses [`DocHost::queue_command`] (a `Steer` with no message id)
//! rather than dispatching straight into the sessions engine. That path already
//! answers every question a wake raises: steer a live turn, hold for a
//! turn-boundary agent, rebuild the run config from the chat row after a
//! restart, nudge a cold host.
//!
//! A user message supersedes the promise: the doc host's user-send hook
//! cancels the chat's pending sleep silently (no wake is owed). Archiving the
//! chat does the same through the archive hook.
//!
//! One sleep per chat. Stacked timers on one conversation produce an agent
//! woken three times by its own past selves; a second sleep replaces the first
//! and says so.
//!
//! The same scheduler holds waits on other chats ([`zeron_proto::chat_wait`]):
//! a sleep may also end when a chat it names ends a turn, and a pushed reply
//! (one per message an agent sends) delivers the recipient's last message to
//! the sender. Both follow the merged session rows, local and remote, so no
//! tool call stays open while the other chat works. Pushed replies are not
//! the chat's sleep: there can be many, and the user typing does not cancel
//! them (the reply is still owed); archiving either chat ends them.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use serde::Deserialize;
use tokio::sync::{Notify, watch};
use zeron_doc::{
    MessagePart, MessageRole, MessageStatus, SessionCommandEntry, SessionCommandPayload,
    SessionMessageEntry, join_continuation_entries,
};
use zeron_proto::{Session, SessionStatus};
use zeron_proto::chat_wait::{
    ChatWait, DEFAULT_CHAT_WAIT_BACKSTOP_MS, FinishedChat, REPLY_WATCH_TTL_MS, ReplyWatch, TurnEnd,
    TurnWatch, reply_expired_prompt, reply_prompt,
};
use zeron_proto::sleep::{
    MAX_REASON_CHARS, MAX_WAKE_PROMPT_CHARS, SleepRecord, SleepResult, resolve_wake_at_ms,
    sanitize_note, wake_prompt,
};
use zeron_rpc::RpcError;

use crate::doc_host::DocHost;
use crate::{EngineError, new_id, now_ms};

/// How long after boot the first overdue wake is allowed to fire.
///
/// Wakes stored before a restart are due the instant the engine comes up,
/// which is the instant it is least able to serve them: edge rooms are not
/// joined and the registry row that says who hosts the chat may still be
/// syncing. A few seconds costs a wake that is already late nothing.
const BOOT_GRACE_MS: i64 = 5_000;
/// Ceiling on the timer's own nap, so a deadline days out still re-reads the
/// wall clock periodically (a laptop suspend parks the monotonic timer).
const MAX_TIMER_STEP_MS: i64 = 60_000;
/// Re-check chat waits this often without a row change: a row only becomes
/// stale (and so stops counting) as time passes.
const RECHECK_INTERVAL: Duration = Duration::from_secs(30);
/// The session row can say a turn ended before the transcript doc carrying
/// its last message has synced here. Read for this long before delivering
/// without the text.
const REPLY_READ_WINDOW: Duration = Duration::from_secs(10);
const REPLY_READ_STEP: Duration = Duration::from_millis(200);

/// Something owed to a chat.
#[derive(Debug, Clone)]
pub enum Wake {
    /// A sleep came due: its timer, Wake now, or a chat it waited on ended a
    /// turn (`finished`).
    Sleep {
        record: SleepRecord,
        finished: Vec<FinishedChat>,
    },
    /// A pushed reply. `finished` is `None` when the watch expired first.
    Reply {
        watch: Box<ReplyWatch>,
        finished: Option<FinishedChat>,
    },
}

impl Wake {
    /// The chat the prompt is delivered into.
    pub fn chat_id(&self) -> &str {
        match self {
            Self::Sleep { record, .. } => &record.chat_id,
            Self::Reply { watch, .. } => &watch.chat_id,
        }
    }

    pub fn prompt(&self, now: i64) -> String {
        match self {
            Self::Sleep { record, finished } => wake_prompt(record, now, finished),
            Self::Reply {
                finished: Some(finished),
                ..
            } => reply_prompt(finished),
            Self::Reply {
                watch,
                finished: None,
            } => reply_expired_prompt(&watch.from),
        }
    }
}

/// Called when a wake is owed. The engine wires this to the command ledger;
/// tests wire it to a channel.
pub type WakeSink = Arc<dyn Fn(Wake, i64) + Send + Sync>;

/// A finished chat's last message, read from its transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplyRead {
    /// The turn's reply is in the transcript (`None`: it has no text).
    Ready(Option<String>),
    /// The child already sent a closing `send_message` to the watching parent
    /// in this turn, so no separate `[Reply from ...]` wake is owed.
    AlreadySent,
    /// The transcript has not caught up with the session row yet.
    NotYet,
}

/// Reads a chat's last reply. `watcher_chat_id` is `Some(parent)` for a
/// `ReplyWatch` so the reader can report [`ReplyRead::AlreadySent`] when the
/// child's closing action was already a `send_message` to that parent.
pub type ReplyReader = Arc<dyn Fn(&str, Option<&str>) -> ReplyRead + Send + Sync>;

/// Builds the merged session-row watch the chat waits follow. Called from
/// inside the scheduler's own task: the merge spawns a task of its own, which
/// needs the runtime the engine may not be on while it assembles.
pub type RowsSource = Box<dyn FnOnce() -> watch::Receiver<Vec<Session>> + Send>;

/// Pending wakes, on disk and on a timer. Cheap to clone.
#[derive(Clone)]
pub struct SleepScheduler {
    inner: Arc<Inner>,
}

struct Inner {
    path: PathBuf,
    /// Keyed by chat: one conversation, one timer.
    pending: Mutex<HashMap<String, SleepRecord>>,
    tx: watch::Sender<Vec<SleepRecord>>,
    /// Kicked whenever the earliest deadline may have moved.
    rearm: Notify,
    sink: OnceLock<WakeSink>,
    replies_path: PathBuf,
    /// Keyed by watch id: a chat may await several replies.
    replies: Mutex<HashMap<String, ReplyWatch>>,
    /// Per (wait, chat) progress through a turn; in memory only, since after
    /// a restart the baseline comparison alone still recognises a finished
    /// turn. `interrupt_since` holds reply watches that saw an interrupted
    /// turn and are waiting to see whether another turn starts.
    progress: Mutex<WatchProgress>,
    /// The latest merged session rows, for baselines and checks.
    rows: Mutex<Vec<Session>>,
    /// Kicked when a new chat wait may already be satisfied.
    recheck: Notify,
    reader: OnceLock<ReplyReader>,
    /// Chats whose next user-send should not cancel a sleep: the sleep was
    /// moved here by a coordinator refresh, and the refresh turn is a send.
    carried: Mutex<HashSet<String>>,
}

impl SleepScheduler {
    /// Open `{store_root}/sleeps.json` (and the pushed replies beside it),
    /// wake chats through `doc_host`'s command ledger, cancel on the user's
    /// next message or an archive, and start the timer — and, given `rows`,
    /// the chat-wait watcher — as doc host workers.
    pub fn attach(
        store_root: &Path,
        doc_host: &DocHost,
        rows: Option<RowsSource>,
    ) -> Result<Self, EngineError> {
        let sleeps = Self::open(store_root.join("sleeps.json"))?;
        let host = doc_host.clone();
        sleeps.set_sink(Arc::new(move |wake: Wake, now: i64| {
            let chat_id = wake.chat_id().to_owned();
            let payload = SessionCommandPayload::Steer {
                prompt: wake.prompt(now),
                message_id: None,
                interrupt: false,
            };
            match host.queue_command(&chat_id, payload) {
                Ok(_) => tracing::info!(chat = %chat_id, "wake delivered"),
                // Most likely the chat was deleted while its agent slept.
                Err(err) => {
                    tracing::warn!(chat = %chat_id, error = %err, "wake undeliverable")
                }
            }
        }));
        let host = doc_host.clone();
        sleeps.set_reader(Arc::new(move |chat_id: &str, watcher_chat_id: Option<&str>| {
            let Some(handle) = host.open(chat_id).ok() else {
                return ReplyRead::NotYet;
            };
            let Ok(entries) = handle.doc().read_entries() else {
                return ReplyRead::NotYet;
            };
            let joined = join_continuation_entries(entries);
            match last_turn_reply(&joined) {
                ReplyRead::NotYet => handle
                    .doc()
                    .read_commands()
                    .ok()
                    .and_then(|commands| rejected_reply(&commands, &joined))
                    .unwrap_or(ReplyRead::NotYet),
                ready => {
                    if watcher_chat_id.is_some_and(|parent| closing_sent_to(&joined, parent)) {
                        ReplyRead::AlreadySent
                    } else {
                        ready
                    }
                }
            }
        }));
        // Weak: the doc host must not keep the scheduler (and through its
        // sink, itself) alive after the engine drops it.
        let weak = Arc::downgrade(&sleeps.inner);
        doc_host.on_user_send(Arc::new(move |send: &crate::doc_host::UserSend<'_>| {
            if let Some(inner) = weak.upgrade() {
                SleepScheduler { inner }.cancel_on_send(send.chat_id);
            }
        }));
        let weak = Arc::downgrade(&sleeps.inner);
        doc_host.on_archive(Arc::new(move |chat_id: &str| {
            if let Some(inner) = weak.upgrade() {
                SleepScheduler { inner }.on_archive(chat_id);
            }
        }));
        let timer = sleeps.inner.clone();
        let floor = now_ms() + BOOT_GRACE_MS;
        if !doc_host.spawn_agent_worker(run_timer(timer, floor)) {
            tracing::warn!("no runtime for the sleep timer; wakes will not fire");
        }
        if let Some(rows) = rows {
            let watcher = sleeps.inner.clone();
            let started = doc_host.spawn_agent_worker(async move {
                run_watcher(watcher, rows()).await;
            });
            if !started {
                tracing::warn!("no runtime for the chat-wait watcher; replies will not arrive");
            }
        }
        Ok(sleeps)
    }

    /// Open (and create) the store at `path`, with pushed replies in
    /// `reply_watches.json` beside it. A corrupt file is logged and started
    /// over rather than failing boot: the cost is some forgotten timers, the
    /// alternative an engine that will not start.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, EngineError> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let loaded: Vec<SleepRecord> = load_store(&path, "sleep")?;
        let pending: HashMap<String, SleepRecord> = loaded
            .into_iter()
            .map(|record| (record.chat_id.clone(), record))
            .collect();
        let replies_path = path.with_file_name("reply_watches.json");
        let replies: HashMap<String, ReplyWatch> = load_store(&replies_path, "reply watch")?
            .into_iter()
            .map(|watch: ReplyWatch| (watch.id.clone(), watch))
            .collect();
        let (tx, _) = watch::channel(sorted(&pending));
        Ok(Self {
            inner: Arc::new(Inner {
                path,
                pending: Mutex::new(pending),
                tx,
                rearm: Notify::new(),
                sink: OnceLock::new(),
                replies_path,
                replies: Mutex::new(replies),
                progress: Mutex::new(WatchProgress::default()),
                rows: Mutex::new(Vec::new()),
                recheck: Notify::new(),
                reader: OnceLock::new(),
                carried: Mutex::new(HashSet::new()),
            }),
        })
    }

    /// Where woken chats are handed back. Set once.
    pub fn set_sink(&self, sink: WakeSink) {
        let _ = self.inner.sink.set(sink);
    }

    /// How a finished chat's last message is read. Set once.
    pub fn set_reader(&self, reader: ReplyReader) {
        let _ = self.inner.reader.set(reader);
    }

    /// Park `chat_id` until `wake_at_ms`, replacing any pending sleep on it.
    pub fn schedule(
        &self,
        chat_id: &str,
        wake_at_ms: i64,
        reason: Option<String>,
        wake_prompt: Option<String>,
        now_ms: i64,
    ) -> Result<SleepResult, EngineError> {
        self.schedule_until(chat_id, Vec::new(), wake_at_ms, reason, wake_prompt, now_ms)
    }

    /// [`Self::schedule`], also ending the sleep as soon as any chat in
    /// `until_chats` ends a turn; `wake_at_ms` is then the backstop. Waits
    /// without a baseline take the chat's current row.
    pub fn schedule_until(
        &self,
        chat_id: &str,
        mut until_chats: Vec<ChatWait>,
        wake_at_ms: i64,
        reason: Option<String>,
        wake_prompt: Option<String>,
        now_ms: i64,
    ) -> Result<SleepResult, EngineError> {
        for wait in &mut until_chats {
            self.fill_baseline(wait);
        }
        let record = SleepRecord {
            id: new_id(),
            chat_id: chat_id.to_owned(),
            wake_at_ms,
            slept_at_ms: now_ms,
            reason,
            wake_prompt,
            until_chats,
        };
        let waits_on_chats = !record.until_chats.is_empty();
        let replaced = self.lock().insert(chat_id.to_owned(), record.clone());
        if let Some(old) = &replaced {
            self.forget_progress(&sleep_key_prefix(&old.id));
        }
        self.persist_and_publish()?;
        self.inner.rearm.notify_one();
        if waits_on_chats {
            self.inner.recheck.notify_one();
        }
        tracing::info!(
            chat = %chat_id,
            wake_at = wake_at_ms,
            waits_on_chats,
            replaced = replaced.is_some(),
            "agent sleeping"
        );
        Ok(SleepResult {
            scheduled: Some(record),
            replaced,
            cancelled: false,
        })
    }

    /// Deliver `from`'s next finished turn into `chat_id`. Many may be
    /// pending per chat; each fires once.
    pub fn expect_reply(
        &self,
        chat_id: &str,
        mut from: ChatWait,
        now_ms: i64,
    ) -> Result<ReplyWatch, EngineError> {
        self.fill_baseline(&mut from);
        let watch = ReplyWatch {
            id: new_id(),
            chat_id: chat_id.to_owned(),
            from,
            created_at_ms: now_ms,
            expires_at_ms: now_ms.saturating_add(REPLY_WATCH_TTL_MS),
        };
        self.replies().insert(watch.id.clone(), watch.clone());
        persist_replies(&self.inner)?;
        self.inner.rearm.notify_one();
        self.inner.recheck.notify_one();
        tracing::info!(chat = %chat_id, from = %watch.from.chat_id, "awaiting pushed reply");
        Ok(watch)
    }

    /// Deliver replies that were owed to `from_chat` into `to_chat` instead.
    /// A coordinator refresh calls this before archiving the old chat:
    /// archive drops every watch whose delivery target is the archived id.
    /// Sleeps stay, so the archive cancels the old one and the new session
    /// is the refresh turn, not a second wake.
    pub fn retarget_replies(&self, from_chat: &str, to_chat: &str) -> Result<usize, EngineError> {
        if from_chat == to_chat {
            return Ok(0);
        }
        let changed = {
            let mut replies = self.replies();
            let mut n = 0usize;
            for watch in replies.values_mut() {
                if watch.chat_id == from_chat {
                    watch.chat_id = to_chat.to_owned();
                    n += 1;
                }
            }
            n
        };
        if changed == 0 {
            return Ok(0);
        }
        persist_replies(&self.inner)?;
        self.inner.rearm.notify_one();
        Ok(changed)
    }

    /// Move a sleep owed to `from_chat` onto `to_chat`. Archive cancels the
    /// old chat's sleep, so a coordinator refresh calls this first. When
    /// `to_chat` already has a sleep, the old one is dropped.
    pub fn retarget_sleep(&self, from_chat: &str, to_chat: &str) -> Result<bool, EngineError> {
        if from_chat == to_chat {
            return Ok(false);
        }
        let moved = {
            let mut pending = self.lock();
            let Some(mut record) = pending.remove(from_chat) else {
                return Ok(false);
            };
            if pending.contains_key(to_chat) {
                false
            } else {
                record.chat_id = to_chat.to_owned();
                pending.insert(to_chat.to_owned(), record);
                lock(&self.inner.carried).insert(to_chat.to_owned());
                true
            }
        };
        self.persist_and_publish()?;
        self.inner.rearm.notify_one();
        Ok(moved)
    }

    /// Pushed replies still owed, oldest first.
    pub fn pending_replies(&self) -> Vec<ReplyWatch> {
        let mut watches: Vec<ReplyWatch> = self.replies().values().cloned().collect();
        watches.sort_by_key(|w| (w.created_at_ms, w.id.clone()));
        watches
    }

    /// Drop `chat_id`'s pending sleep. Cancelling nothing is a success.
    pub fn cancel(&self, chat_id: &str) -> Result<SleepResult, EngineError> {
        let replaced = self.lock().remove(chat_id);
        if let Some(old) = &replaced {
            self.forget_progress(&sleep_key_prefix(&old.id));
            self.persist_and_publish()?;
            self.inner.rearm.notify_one();
        }
        Ok(SleepResult {
            scheduled: None,
            replaced,
            cancelled: true,
        })
    }

    /// The user-send hook: a silent cancel, not [`Self::wake_now`]. The user's
    /// message is the next thing the agent sees; no wake prompt is owed.
    /// Pushed replies stay: the user's message does not answer them.
    /// A sleep just carried onto this chat from a refreshed coordinator
    /// survives the refresh turn itself (that turn is already a send); the
    /// next send cancels it as usual.
    fn cancel_on_send(&self, chat_id: &str) {
        if lock(&self.inner.carried).remove(chat_id) {
            return;
        }
        if !self.lock().contains_key(chat_id) {
            return;
        }
        match self.cancel(chat_id) {
            Ok(_) => tracing::info!(chat = %chat_id, "sleep cancelled by user message"),
            Err(err) => tracing::warn!(
                chat = %chat_id,
                error = %err,
                "failed to persist sleep cancellation on user message"
            ),
        }
    }

    /// The archive hook. An archived chat's own sleep and awaited replies are
    /// dropped; chats waiting on it are told it was archived, since its turn
    /// will now never end.
    fn on_archive(&self, chat_id: &str) {
        if self.lock().contains_key(chat_id) {
            match self.cancel(chat_id) {
                Ok(_) => tracing::info!(chat = %chat_id, "sleep cancelled by archive"),
                Err(err) => tracing::warn!(
                    chat = %chat_id,
                    error = %err,
                    "failed to persist sleep cancellation on archive"
                ),
            }
        }
        let mut wakes = Vec::new();
        // Progress keys of the waits ended here, cleared once the other locks
        // are released (the watcher takes progress first).
        let mut forget: Vec<String> = Vec::new();
        {
            let mut replies = self.replies();
            replies.retain(|id, watch| {
                let keep = watch.chat_id != chat_id;
                if !keep {
                    forget.push(reply_key(id));
                }
                keep
            });
            let owed: Vec<String> = replies
                .values()
                .filter(|watch| watch.from.chat_id == chat_id)
                .map(|watch| watch.id.clone())
                .collect();
            let mut told = std::collections::HashSet::new();
            for id in owed {
                forget.push(reply_key(&id));
                if let Some(watch) = replies.remove(&id) {
                    if !told.insert(watch.chat_id.clone()) {
                        continue;
                    }
                    let finished = archived(&watch.from);
                    wakes.push(Wake::Reply {
                        watch: Box::new(watch),
                        finished: Some(finished),
                    });
                }
            }
        }
        {
            let mut pending = self.lock();
            let waiting: Vec<String> = pending
                .values()
                .filter(|record| record.until_chats.iter().any(|w| w.chat_id == chat_id))
                .map(|record| record.chat_id.clone())
                .collect();
            for sleeper in waiting {
                if let Some(record) = pending.remove(&sleeper) {
                    forget.push(sleep_key_prefix(&record.id));
                    let finished = record
                        .until_chats
                        .iter()
                        .filter(|w| w.chat_id == chat_id)
                        .map(archived)
                        .collect();
                    wakes.push(Wake::Sleep { record, finished });
                }
            }
        }
        lock(&self.inner.progress).turns.retain(|key, _| !forget.iter().any(|gone| key.starts_with(gone.as_str())));
        if let Err(err) = persist_replies(&self.inner) {
            tracing::warn!(error = %err, "failed to persist reply watches on archive");
        }
        if let Err(err) = self.persist_and_publish() {
            tracing::warn!(error = %err, "failed to persist sleeps on archive");
        }
        self.inner.rearm.notify_one();
        let now = now_ms();
        for wake in wakes {
            deliver_now(&self.inner, wake, now);
        }
    }

    /// Bring `chat_id`'s wake forward to now (the UI's Wake now). The same
    /// removal-then-sink path the timer takes: the agent is owed the wake it
    /// was promised (its reason, its note to itself). `None` when nothing was
    /// asleep, which is what a second press is.
    pub fn wake_now(&self, chat_id: &str) -> Result<Option<SleepRecord>, EngineError> {
        let Some(record) = self.lock().remove(chat_id) else {
            return Ok(None);
        };
        self.forget_progress(&sleep_key_prefix(&record.id));
        // Persisted before delivery, as in `fire_due`: a wake that takes the
        // engine down with it must not fire again on the next boot.
        self.persist_and_publish()?;
        self.inner.rearm.notify_one();
        let now = now_ms();
        tracing::info!(chat = %chat_id, early_ms = record.wake_at_ms - now, "wake brought forward");
        deliver_now(
            &self.inner,
            Wake::Sleep {
                record: record.clone(),
                finished: Vec::new(),
            },
            now,
        );
        Ok(Some(record))
    }

    /// Pending sleeps, soonest first.
    pub fn pending(&self) -> Vec<SleepRecord> {
        sorted(&self.lock())
    }

    pub fn subscribe(&self) -> watch::Receiver<Vec<SleepRecord>> {
        self.inner.tx.subscribe()
    }

    /// Take the waited-on chat's current row as the baseline when the caller
    /// sent none (a caller that sent a message first passes the row from
    /// before it, so a turn that already ended still counts).
    fn fill_baseline(&self, wait: &mut ChatWait) {
        if wait.baseline.is_none() && !wait.never_ran {
            wait.baseline = latest_row(&lock(&self.inner.rows), &wait.chat_id);
        }
    }

    fn forget_progress(&self, prefix: &str) {
        lock(&self.inner.progress)
            .turns
            .retain(|key, _| !key.starts_with(prefix));
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, SleepRecord>> {
        lock(&self.inner.pending)
    }

    fn replies(&self) -> MutexGuard<'_, HashMap<String, ReplyWatch>> {
        lock(&self.inner.replies)
    }

    fn persist_and_publish(&self) -> Result<(), EngineError> {
        persist_and_publish(&self.inner)
    }
}

/// `Sleep` params. `durationMs` wins over `untilMs` when both are sent.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SleepParams {
    chat_id: String,
    #[serde(default)]
    duration_ms: Option<i64>,
    #[serde(default)]
    until_ms: Option<i64>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    wake_prompt: Option<String>,
    #[serde(default)]
    cancel: bool,
    /// Also wake when any of these chats ends a turn.
    #[serde(default)]
    until_chats: Vec<ChatWait>,
}

/// The `Sleep` RPC. The engine resolves the wake time, not the caller: the
/// harness that asked may be on another device with another clock, and the
/// timer that has to honour it is this one. Notes are re-bounded here, not
/// just in `zeron mcp`: the app and CLI reach this method directly.
pub fn sleep(sleeps: &SleepScheduler, p: SleepParams) -> Result<SleepResult, RpcError> {
    if p.chat_id.trim().is_empty() {
        return Err(RpcError::BadParams("chatId is required".into()));
    }
    let result = if p.cancel {
        sleeps.cancel(&p.chat_id)
    } else {
        let until_chats = check_waits(&p.chat_id, p.until_chats)?;
        let now = now_ms();
        let duration_ms = match (p.duration_ms, p.until_ms) {
            (None, None) if !until_chats.is_empty() => Some(DEFAULT_CHAT_WAIT_BACKSTOP_MS),
            (duration, _) => duration,
        };
        let wake_at =
            resolve_wake_at_ms(duration_ms, p.until_ms, now).map_err(RpcError::BadParams)?;
        let note = |raw: Option<String>, field: &str, max: usize| {
            raw.map(|text| sanitize_note(&text, field, max))
                .transpose()
                .map_err(RpcError::BadParams)
        };
        let reason = note(p.reason, "reason", MAX_REASON_CHARS)?;
        let prompt = note(p.wake_prompt, "wakePrompt", MAX_WAKE_PROMPT_CHARS)?;
        sleeps.schedule_until(&p.chat_id, until_chats, wake_at, reason, prompt, now)
    };
    result.map_err(|e| RpcError::Failed(e.to_string()))
}

/// `ExpectReply` params: deliver `from`'s next finished turn into `chatId`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpectReplyParams {
    chat_id: String,
    from: ChatWait,
}

/// The `ExpectReply` RPC, answered by the receiving chat's host (where the
/// reply is delivered).
pub fn expect_reply(sleeps: &SleepScheduler, p: ExpectReplyParams) -> Result<ReplyWatch, RpcError> {
    if p.chat_id.trim().is_empty() {
        return Err(RpcError::BadParams("chatId is required".into()));
    }
    let mut from = check_waits(&p.chat_id, vec![p.from])?;
    let from = from.pop().expect("one wait in, one out");
    sleeps
        .expect_reply(&p.chat_id, from, now_ms())
        .map_err(|e| RpcError::Failed(e.to_string()))
}

/// Waits must name a chat, and not the waiting chat itself: its own turn is
/// the one that ends to let the wait begin.
fn check_waits(chat_id: &str, waits: Vec<ChatWait>) -> Result<Vec<ChatWait>, RpcError> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for wait in waits {
        let id = wait.chat_id.trim();
        if id.is_empty() {
            return Err(RpcError::BadParams(
                "every waited-on chat needs a chatId".into(),
            ));
        }
        if id == chat_id {
            return Err(RpcError::BadParams(
                "a chat cannot wait on its own turn".into(),
            ));
        }
        if seen.insert(id.to_owned()) {
            out.push(wait);
        }
    }
    Ok(out)
}

fn archived(wait: &ChatWait) -> FinishedChat {
    FinishedChat {
        wait: wait.clone(),
        end: TurnEnd::Archived,
        reply: None,
    }
}

fn sleep_key_prefix(sleep_id: &str) -> String {
    format!("sleep:{sleep_id}:")
}

fn reply_key(watch_id: &str) -> String {
    format!("reply:{watch_id}")
}

/// The freshest row for a chat: a chat re-homed mid-flight can briefly have
/// two, and the old host's stops changing.
fn latest_row(rows: &[Session], chat_id: &str) -> Option<Session> {
    rows.iter()
        .filter(|row| row.chat_id == chat_id)
        .max_by_key(|row| row.updated_at)
        .cloned()
}

/// The reply a turn left: the last assistant message after the last user
/// message, from its last tool call on (a final message follows the work it
/// reports). `NotYet` while that message is missing or still streaming.
pub(crate) fn last_turn_reply(entries: &[SessionMessageEntry]) -> ReplyRead {
    let start = entries
        .iter()
        .rposition(|e| e.role == MessageRole::User)
        .map_or(0, |i| i + 1);
    let Some(last) = entries[start..]
        .iter()
        .rev()
        .find(|e| e.role == MessageRole::Assistant)
    else {
        return ReplyRead::NotYet;
    };
    if last.status == Some(MessageStatus::Streaming) {
        return ReplyRead::NotYet;
    }
    let after_tools = last
        .parts
        .iter()
        .rposition(|part| {
            !matches!(
                part,
                MessagePart::Text { .. } | MessagePart::Reasoning { .. }
            )
        })
        .map_or(0, |i| i + 1);
    let text = |parts: &[MessagePart]| {
        parts
            .iter()
            .filter_map(|part| match part {
                MessagePart::Text { text, .. } => Some(text.trim()),
                _ => None,
            })
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    let mut reply = text(&last.parts[after_tools..]);
    if reply.is_empty() {
        reply = text(&last.parts);
    }
    // A turn that failed says so only in its error parts.
    if reply.is_empty() {
        reply = last
            .parts
            .iter()
            .filter_map(|part| match part {
                MessagePart::Error { message, .. } => Some(message.trim()),
                _ => None,
            })
            .filter(|message| !message.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
    }
    ReplyRead::Ready((!reply.is_empty()).then_some(reply))
}

/// True when the child's last turn ended with a non-error Zeron `send_message`
/// (or `send_messages`) targeting `target_chat_id`, with no non-`send_message`
/// tool calls after it. An interim `send_message` followed by more tool work
/// returns `false` so the final turn reply is still delivered.
pub(crate) fn closing_sent_to(entries: &[SessionMessageEntry], target_chat_id: &str) -> bool {
    let target = target_chat_id.trim();
    if target.is_empty() {
        return false;
    }
    let start = entries
        .iter()
        .rposition(|e| e.role == MessageRole::User)
        .map_or(0, |i| i + 1);
    let tools: Vec<(&zeron_proto::ToolCall, bool, Option<&str>)> = entries[start..]
        .iter()
        .filter(|e| e.role == MessageRole::Assistant)
        .flat_map(|e| e.parts.iter())
        .filter_map(|part| match part {
            MessagePart::Tool {
                call,
                is_error,
                output,
                ..
            } => Some((call, *is_error, output.as_deref())),
            _ => None,
        })
        .collect();
    for (call, is_error, output) in tools.into_iter().rev() {
        let Some(arg_targets) = send_message_targets(call) else {
            // Any non-send_message tool call after an earlier send_message
            // means that send_message was an interim update, not a closing report.
            break;
        };
        if is_error {
            continue;
        }
        if arg_targets.iter().any(|chat| matches_chat_target(chat, target)) {
            return true;
        }
        if let Some(output) = output
            && zeron_proto::delegation::result_chats(output)
                .iter()
                .any(|id| id == target)
        {
            return true;
        }
    }
    false
}

fn matches_chat_target(arg: &str, target_chat_id: &str) -> bool {
    let arg = arg.trim();
    arg == target_chat_id || (arg.len() >= 8 && target_chat_id.starts_with(arg))
}

/// Target `chat` strings from a Zeron `send_message` or `send_messages` tool
/// call (raw, sanitized via `delegation::badge`, or Grok `use_tool`-wrapped).
/// `None` for any other tool call.
fn send_message_targets(call: &zeron_proto::ToolCall) -> Option<Vec<String>> {
    let (tool, input) = match call {
        zeron_proto::ToolCall::Mcp {
            server,
            tool,
            input,
        } if server == "zeron" && tool != "use_tool" => (tool.as_str(), input.as_ref()),
        zeron_proto::ToolCall::Mcp { tool, input, .. } if tool == "use_tool" => {
            unwrap_use_tool(input.as_ref()?)?
        }
        zeron_proto::ToolCall::Unknown { name, input } if name == "use_tool" => {
            unwrap_use_tool(input.as_ref()?)?
        }
        zeron_proto::ToolCall::Unknown { name, input } => {
            let tool = ["mcp__zeron__", "zeron__", "zeron.", "zeron/"]
                .iter()
                .find_map(|prefix| name.strip_prefix(prefix))?;
            (tool, input.as_ref())
        }
        _ => return None,
    };
    if !matches!(tool, "send_message" | "send_messages") {
        return None;
    }
    let mut targets = Vec::new();
    if let Some(input) = input {
        let chat_of = |v: &serde_json::Value| {
            v.get("chat")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        match tool {
            "send_message" => {
                if let Some(chat) = chat_of(input) {
                    targets.push(chat);
                }
            }
            "send_messages" => {
                if let Some(requests) = input.get("requests").and_then(serde_json::Value::as_array)
                {
                    targets.extend(requests.iter().filter_map(chat_of));
                }
            }
            _ => {}
        }
    }
    Some(targets)
}

fn unwrap_use_tool(input: &serde_json::Value) -> Option<(&str, Option<&serde_json::Value>)> {
    let name = input.get("tool_name")?.as_str()?;
    let (server, tool) = name.split_once("__")?;
    if server != "zeron" || tool.is_empty() {
        return None;
    }
    Some((tool, input.get("tool_input")))
}

/// The reply of a turn that never started: the host refused the newest
/// prompt before its message reached the transcript, so the refusal is all
/// the sender will get.
pub(crate) fn rejected_reply(
    commands: &[SessionCommandEntry],
    entries: &[SessionMessageEntry],
) -> Option<ReplyRead> {
    zeron_doc::rejected_prompt(commands, |id| entries.iter().any(|e| e.id == id))
        .map(|cmd| ReplyRead::Ready(cmd.resolution.clone()))
}

fn load_store<T: serde::de::DeserializeOwned>(
    path: &Path,
    what: &str,
) -> Result<Vec<T>, EngineError> {
    match std::fs::read_to_string(path) {
        Ok(text) => match serde_json::from_str::<Vec<T>>(&text) {
            Ok(records) => Ok(records),
            Err(err) => {
                tracing::warn!(error = %err, "{what} store unreadable; starting empty");
                Ok(Vec::new())
            }
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(err.into()),
    }
}

/// Beside the target, then rename: a half-written store read on the next boot
/// loses every record in it.
fn write_store<T: serde::Serialize>(path: &Path, records: &T) -> Result<(), EngineError> {
    let tmp = path.with_extension("json.tmp");
    let body = serde_json::to_vec_pretty(records).map_err(|e| EngineError::Other(e.to_string()))?;
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn persist_and_publish(inner: &Inner) -> Result<(), EngineError> {
    let records = sorted(&lock(&inner.pending));
    write_store(&inner.path, &records)?;
    inner.tx.send_replace(records);
    Ok(())
}

fn persist_replies(inner: &Inner) -> Result<(), EngineError> {
    let mut watches: Vec<ReplyWatch> = lock(&inner.replies).values().cloned().collect();
    watches.sort_by_key(|w| (w.created_at_ms, w.id.clone()));
    write_store(&inner.replies_path, &watches)
}

/// How long an interrupted turn must stay idle before it consumes a reply
/// watch. A new turn inside the window keeps the watch for the final result.
const INTERRUPT_SETTLE_MS: i64 = 1_500;

#[derive(Default)]
struct WatchProgress {
    turns: HashMap<String, TurnWatch>,
    interrupt_since: HashMap<String, i64>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn sorted(pending: &HashMap<String, SleepRecord>) -> Vec<SleepRecord> {
    let mut records: Vec<SleepRecord> = pending.values().cloned().collect();
    records.sort_by_key(|record| (record.wake_at_ms, record.id.clone()));
    records
}

fn deliver_now(inner: &Inner, wake: Wake, now: i64) {
    match inner.sink.get() {
        Some(sink) => sink(wake, now),
        None => tracing::error!(chat = %wake.chat_id(), "no wake sink wired; wake dropped"),
    }
}

/// Wait for the earliest deadline, fire everything due, repeat.
///
/// Deadlines are wall-clock but the wait is monotonic, so the nap is capped:
/// a machine suspended for six hours resumes with its monotonic timer still
/// counting down a deadline the wall clock passed long ago.
async fn run_timer(inner: Arc<Inner>, boot_floor_ms: i64) {
    loop {
        let now = now_ms();
        let next = {
            let sleeps = lock(&inner.pending).values().map(|r| r.wake_at_ms).min();
            let replies = lock(&inner.replies).values().map(|w| w.expires_at_ms).min();
            sleeps.into_iter().chain(replies).min()
        };
        let wait_ms = match next {
            Some(at) => at.max(boot_floor_ms) - now,
            None => {
                inner.rearm.notified().await;
                continue;
            }
        };
        if wait_ms > 0 {
            let step = std::time::Duration::from_millis(wait_ms.min(MAX_TIMER_STEP_MS) as u64);
            tokio::select! {
                _ = inner.rearm.notified() => continue,
                _ = tokio::time::sleep(step) => {}
            }
            if wait_ms > MAX_TIMER_STEP_MS {
                continue;
            }
        }
        fire_due(&inner, now_ms().max(boot_floor_ms));
    }
}

fn fire_due(inner: &Arc<Inner>, now: i64) {
    let due: Vec<SleepRecord> = {
        let mut pending = lock(&inner.pending);
        let due: Vec<SleepRecord> = pending
            .values()
            .filter(|record| record.wake_at_ms <= now)
            .cloned()
            .collect();
        for record in &due {
            pending.remove(&record.chat_id);
        }
        due
    };
    let expired: Vec<ReplyWatch> = {
        let mut replies = lock(&inner.replies);
        let expired: Vec<ReplyWatch> = replies
            .values()
            .filter(|watch| watch.expires_at_ms <= now)
            .cloned()
            .collect();
        for watch in &expired {
            replies.remove(&watch.id);
        }
        expired
    };
    if due.is_empty() && expired.is_empty() {
        return;
    }
    {
        let mut progress = lock(&inner.progress);
        for record in &due {
            let prefix = sleep_key_prefix(&record.id);
            progress.turns.retain(|key, _| !key.starts_with(&prefix));
        }
        for watch in &expired {
            progress.turns.remove(&reply_key(&watch.id));
            progress.interrupt_since.remove(&watch.id);
        }
    }
    // Removed and persisted BEFORE delivery: a wake that crashes the engine
    // mid-delivery must not fire again on every later boot. One lost wake
    // beats an unstoppable one.
    if !due.is_empty()
        && let Err(err) = persist_and_publish(inner)
    {
        tracing::error!(error = %err, "sleep store write failed; wakes may repeat on restart");
    }
    if !expired.is_empty()
        && let Err(err) = persist_replies(inner)
    {
        tracing::error!(error = %err, "reply watch store write failed");
    }
    for record in due {
        tracing::info!(chat = %record.chat_id, late_ms = now - record.wake_at_ms, "waking agent");
        deliver_now(
            inner,
            Wake::Sleep {
                record,
                finished: Vec::new(),
            },
            now,
        );
    }
    for watch in expired {
        tracing::info!(chat = %watch.chat_id, from = %watch.from.chat_id, "pushed reply expired");
        deliver_now(
            inner,
            Wake::Reply {
                watch: Box::new(watch),
                finished: None,
            },
            now,
        );
    }
}

/// A chat wait that the rows say is over, before its reply text is read.
enum Settled {
    Sleep(SleepRecord, Vec<(ChatWait, TurnEnd)>),
    Reply(Box<ReplyWatch>, TurnEnd),
}

/// Follow the session rows and settle every chat wait whose turn ended.
async fn run_watcher(inner: Arc<Inner>, mut rows: watch::Receiver<Vec<Session>>) {
    loop {
        let current = rows.borrow_and_update().clone();
        *lock(&inner.rows) = current;
        for settled in check_waits_against_rows(&inner, chrono::Utc::now()) {
            tokio::spawn(deliver_settled(inner.clone(), settled));
        }
        tokio::select! {
            changed = rows.changed() => if changed.is_err() { return },
            _ = inner.recheck.notified() => {}
            _ = tokio::time::sleep(RECHECK_INTERVAL) => {}
        }
    }
}

/// Settle and remove every chat wait the latest rows have finished. Removal
/// is persisted before the replies are read and delivered, as in `fire_due`.
fn check_waits_against_rows(inner: &Inner, now: chrono::DateTime<chrono::Utc>) -> Vec<Settled> {
    let rows = lock(&inner.rows).clone();
    let mut progress = lock(&inner.progress);
    let mut settled = Vec::new();
    {
        let mut pending = lock(&inner.pending);
        let mut fired = Vec::new();
        for record in pending.values().filter(|r| !r.until_chats.is_empty()) {
            let ended: Vec<(ChatWait, TurnEnd)> = record
                .until_chats
                .iter()
                .filter_map(|wait| {
                    let key = format!("{}{}", sleep_key_prefix(&record.id), wait.chat_id);
                    let row = latest_row(&rows, &wait.chat_id);
                    progress
                        .turns
                        .entry(key)
                        .or_default()
                        .observe(wait.baseline.as_ref(), row.as_ref(), now)
                        .map(|end| (wait.clone(), end))
                })
                .collect();
            if !ended.is_empty() {
                fired.push((record.chat_id.clone(), ended));
            }
        }
        for (chat_id, ended) in fired {
            if let Some(record) = pending.remove(&chat_id) {
                let prefix = sleep_key_prefix(&record.id);
                progress.turns.retain(|key, _| !key.starts_with(&prefix));
                settled.push(Settled::Sleep(record, ended));
            }
        }
    }
    {
        let mut replies = lock(&inner.replies);
        let mut fired = Vec::new();
        let wall = now_ms();
        for watch in replies.values() {
            let row = latest_row(&rows, &watch.from.chat_id);
            let end = progress.turns.entry(reply_key(&watch.id)).or_default().observe(
                watch.from.baseline.as_ref(),
                row.as_ref(),
                now,
            );
            match end {
                // An abort that is followed by another turn must not consume
                // the watch. Deliver the interrupt only if the chat stays idle.
                Some(TurnEnd::Interrupted) => {
                    let since = progress
                        .interrupt_since
                        .entry(watch.id.clone())
                        .or_insert(wall);
                    if wall - *since >= INTERRUPT_SETTLE_MS {
                        fired.push((watch.id.clone(), TurnEnd::Interrupted));
                    }
                }
                Some(end) => {
                    progress.interrupt_since.remove(&watch.id);
                    fired.push((watch.id.clone(), end));
                }
                None => {
                    if row
                        .as_ref()
                        .is_some_and(|session| session.status == SessionStatus::Working)
                    {
                        progress.interrupt_since.remove(&watch.id);
                    }
                }
            }
        }
        // Several messages to a chat during one of its turns leave a watch
        // each, and that turn's end settles them all: deliver its reply once.
        let mut delivered = std::collections::HashSet::new();
        for (id, end) in fired {
            if let Some(watch) = replies.remove(&id) {
                progress.turns.remove(&reply_key(&id));
                progress.interrupt_since.remove(&id);
                if delivered.insert((watch.chat_id.clone(), watch.from.chat_id.clone())) {
                    settled.push(Settled::Reply(Box::new(watch), end));
                }
            }
        }
    }
    drop(progress);
    if settled.iter().any(|s| matches!(s, Settled::Sleep(..)))
        && let Err(err) = persist_and_publish(inner)
    {
        tracing::error!(error = %err, "sleep store write failed; wakes may repeat on restart");
    }
    if settled.iter().any(|s| matches!(s, Settled::Reply(..)))
        && let Err(err) = persist_replies(inner)
    {
        tracing::error!(error = %err, "reply watch store write failed");
    }
    settled
}

enum ReadOutcome {
    Reply(Option<String>),
    Suppressed,
}

/// Read the finished chats' last messages (giving the transcript a moment to
/// catch up with the row), then deliver.
async fn deliver_settled(inner: Arc<Inner>, settled: Settled) {
    let wake = match settled {
        Settled::Sleep(record, ended) => {
            let mut finished = Vec::new();
            for (wait, end) in ended {
                let reply = match read_reply(&inner, &wait.chat_id, None, end).await {
                    ReadOutcome::Reply(reply) => reply,
                    ReadOutcome::Suppressed => None,
                };
                finished.push(FinishedChat { wait, end, reply });
            }
            Wake::Sleep { record, finished }
        }
        Settled::Reply(watch, end) => {
            let watcher = (end == TurnEnd::Completed).then_some(watch.chat_id.as_str());
            let reply = match read_reply(&inner, &watch.from.chat_id, watcher, end).await {
                ReadOutcome::Reply(reply) => reply,
                ReadOutcome::Suppressed => {
                    tracing::info!(
                        chat = %watch.chat_id,
                        from = %watch.from.chat_id,
                        "pushed reply suppressed; child already sent closing message"
                    );
                    return;
                }
            };
            let finished = FinishedChat {
                wait: watch.from.clone(),
                end,
                reply,
            };
            Wake::Reply {
                watch,
                finished: Some(finished),
            }
        }
    };
    tracing::info!(chat = %wake.chat_id(), "chat wait settled");
    deliver_now(&inner, wake, now_ms());
}

async fn read_reply(
    inner: &Inner,
    chat_id: &str,
    watcher_chat_id: Option<&str>,
    end: TurnEnd,
) -> ReadOutcome {
    if end == TurnEnd::Archived {
        return ReadOutcome::Reply(None);
    }
    let Some(reader) = inner.reader.get().cloned() else {
        return ReadOutcome::Reply(None);
    };
    let deadline = tokio::time::Instant::now() + REPLY_READ_WINDOW;
    loop {
        let id = chat_id.to_owned();
        let watcher = watcher_chat_id.map(str::to_owned);
        let read = {
            let reader = reader.clone();
            tokio::task::spawn_blocking(move || reader(&id, watcher.as_deref()))
                .await
                .unwrap_or(ReplyRead::NotYet)
        };
        match read {
            ReplyRead::Ready(text) => return ReadOutcome::Reply(text),
            ReplyRead::AlreadySent => return ReadOutcome::Suppressed,
            ReplyRead::NotYet if tokio::time::Instant::now() >= deadline => {
                return ReadOutcome::Reply(None);
            }
            ReplyRead::NotYet => tokio::time::sleep(REPLY_READ_STEP).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use zeron_proto::SessionStatus;

    fn scheduler() -> (SleepScheduler, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let scheduler = SleepScheduler::open(dir.path().join("sleeps.json")).expect("open");
        (scheduler, dir)
    }

    /// Collect every wake the scheduler hands out.
    fn collect(scheduler: &SleepScheduler) -> Arc<Mutex<Vec<Wake>>> {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        scheduler.set_sink(Arc::new(move |wake: Wake, _now| {
            sink.lock().unwrap().push(wake);
        }));
        seen
    }

    fn row(chat_id: &str, status: SessionStatus, secs: i64, turn: Option<&str>) -> Session {
        Session {
            last_turn_outcome: None,
            terminal_activity: None,
            last_completed_turn: turn.map(str::to_owned),
            chat_id: chat_id.into(),
            device_id: "dev".into(),
            status,
            started_at: None,
            updated_at: chrono::Utc::now() - chrono::Duration::seconds(600)
                + chrono::Duration::seconds(secs),
            running_subagents: 0,
            background_tasks: Vec::new(),
            waiting: None,
            blocked_on_wait: false,
        }
    }

    fn wait_on(chat_id: &str, baseline: Option<Session>) -> ChatWait {
        ChatWait {
            chat_id: chat_id.into(),
            title: Some(format!("{chat_id} title")),
            baseline,
            never_ran: false,
        }
    }

    fn set_rows(scheduler: &SleepScheduler, rows: Vec<Session>) -> Vec<Settled> {
        *lock(&scheduler.inner.rows) = rows;
        check_waits_against_rows(&scheduler.inner, chrono::Utc::now())
    }

    #[test]
    fn one_chat_holds_one_timer() {
        let (scheduler, _dir) = scheduler();
        let now = now_ms();
        let first = scheduler
            .schedule("chat-1", now + 60_000, Some("CI".into()), None, now)
            .expect("schedule");
        assert!(first.replaced.is_none());

        let second = scheduler
            .schedule("chat-1", now + 120_000, None, None, now)
            .expect("reschedule");
        let replaced = second.replaced.expect("the first sleep is reported back");
        assert_eq!(replaced.wake_at_ms, now + 60_000);
        assert_eq!(scheduler.pending().len(), 1, "not stacked");

        scheduler
            .schedule("chat-2", now + 30_000, None, None, now)
            .expect("other chat");
        let pending = scheduler.pending();
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[0].chat_id, "chat-2", "soonest first");
    }

    #[test]
    fn cancelling_nothing_is_not_an_error() {
        let (scheduler, _dir) = scheduler();
        let empty = scheduler.cancel("chat-1").expect("cancel");
        assert!(empty.cancelled);
        assert!(empty.replaced.is_none());

        let now = now_ms();
        scheduler
            .schedule("chat-1", now + 60_000, None, None, now)
            .expect("schedule");
        let cancelled = scheduler.cancel("chat-1").expect("cancel");
        assert!(cancelled.replaced.is_some());
        assert!(scheduler.pending().is_empty());
    }

    #[test]
    fn a_corrupt_store_starts_empty_rather_than_failing_boot() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("sleeps.json");
        std::fs::write(&path, "{ not json").expect("write");
        std::fs::write(dir.path().join("reply_watches.json"), "[{").expect("write");
        let scheduler = SleepScheduler::open(&path).expect("open must not fail");
        assert!(scheduler.pending().is_empty());
        assert!(scheduler.pending_replies().is_empty());
    }

    #[tokio::test]
    async fn a_due_sleep_fires_once_and_leaves_the_store() {
        let (scheduler, _dir) = scheduler();
        let hits = Arc::new(AtomicUsize::new(0));
        let seen = hits.clone();
        scheduler.set_sink(Arc::new(move |wake: Wake, _now| {
            assert_eq!(wake.chat_id(), "chat-1");
            seen.fetch_add(1, Ordering::Relaxed);
        }));

        let now = now_ms();
        scheduler
            .schedule("chat-1", now - 1_000, None, None, now - 60_000)
            .expect("already due");
        scheduler
            .schedule("chat-2", now + 3_600_000, None, None, now)
            .expect("not due");

        fire_due(&scheduler.inner, now);
        assert_eq!(hits.load(Ordering::Relaxed), 1);
        fire_due(&scheduler.inner, now);
        assert_eq!(hits.load(Ordering::Relaxed), 1, "fired records are gone");
        let pending = scheduler.pending();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].chat_id, "chat-2");
    }

    /// Wake now has to deliver the real wake, not a cancel: a chat left
    /// cancelled would sit silent forever, having been told a prompt was coming.
    #[tokio::test]
    async fn waking_early_delivers_the_wake_it_was_promised() {
        let (scheduler, _dir) = scheduler();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        scheduler.set_sink(Arc::new(move |wake: Wake, now| {
            let _ = tx.send((wake, now));
        }));

        let now = now_ms();
        scheduler
            .schedule("chat-1", now + 3_600_000, Some("CI".into()), None, now)
            .expect("schedule");
        let woken = scheduler.wake_now("chat-1").expect("wake").expect("record");
        assert_eq!(woken.reason.as_deref(), Some("CI"));
        assert!(scheduler.pending().is_empty(), "the timer is disarmed");

        let (wake, fired_at) = rx.recv().await.expect("the wake is delivered");
        let Wake::Sleep { record, finished } = wake else {
            panic!("a sleep wake");
        };
        assert_eq!(record.chat_id, "chat-1");
        assert!(finished.is_empty());
        assert!(fired_at < record.wake_at_ms, "delivered early, as asked");
        assert!(scheduler.wake_now("chat-1").expect("again").is_none());
        assert!(rx.try_recv().is_err());
    }

    /// Real time, not tokio's paused clock: deadlines are wall-clock, which
    /// paused time does not move. Hence the tiny gaps.
    #[tokio::test]
    async fn the_timer_task_delivers_without_being_poked() {
        let (scheduler, _dir) = scheduler();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        scheduler.set_sink(Arc::new(move |wake: Wake, _now| {
            let _ = tx.send(wake);
        }));
        let inner = scheduler.inner.clone();
        tokio::spawn(async move { run_timer(inner, 0).await });

        let now = now_ms();
        scheduler
            .schedule("chat-1", now + 60, Some("CI".into()), None, now)
            .expect("schedule");

        let woken = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("the timer must fire on its own")
            .expect("wake");
        assert_eq!(woken.chat_id(), "chat-1");
        assert!(scheduler.pending().is_empty());
    }

    #[tokio::test]
    async fn cancelling_disarms_a_parked_timer() {
        let (scheduler, _dir) = scheduler();
        let hits = Arc::new(AtomicUsize::new(0));
        let seen = hits.clone();
        scheduler.set_sink(Arc::new(move |_wake: Wake, _now| {
            seen.fetch_add(1, Ordering::Relaxed);
        }));
        let inner = scheduler.inner.clone();
        tokio::spawn(async move { run_timer(inner, 0).await });

        let now = now_ms();
        scheduler
            .schedule("chat-1", now + 150, None, None, now)
            .expect("schedule");
        tokio::task::yield_now().await;
        scheduler.cancel("chat-1").expect("cancel");

        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        assert_eq!(hits.load(Ordering::Relaxed), 0, "a cancelled sleep fired");
    }

    /// The point of a chat wait: the sleep ends when the other chat's turn
    /// does, long before the backstop, and only once.
    #[test]
    fn a_sleep_on_a_chat_ends_when_its_turn_ends() {
        let (scheduler, _dir) = scheduler();
        let now = now_ms();
        let idle = row("worker", SessionStatus::Idle, 0, Some("t1"));
        scheduler
            .schedule_until(
                "lead",
                vec![wait_on("worker", Some(idle.clone()))],
                now + 7_200_000,
                Some("the worker".into()),
                None,
                now,
            )
            .expect("schedule");

        assert!(
            set_rows(&scheduler, vec![idle]).is_empty(),
            "not picked up yet"
        );
        let working = row("worker", SessionStatus::Working, 10, Some("t1"));
        assert!(
            set_rows(&scheduler, vec![working]).is_empty(),
            "still working"
        );
        let done = row("worker", SessionStatus::Idle, 20, Some("t2"));
        let settled = set_rows(&scheduler, vec![done.clone()]);
        let [Settled::Sleep(record, ended)] = settled.as_slice() else {
            panic!("one settled sleep");
        };
        assert_eq!(record.chat_id, "lead");
        assert_eq!(ended[0].1, TurnEnd::Completed);
        assert!(scheduler.pending().is_empty(), "fired and removed");
        assert!(set_rows(&scheduler, vec![done]).is_empty(), "fires once");
    }

    /// A sender that captured the row before sending still gets a reply that
    /// finished before the watch was registered.
    #[test]
    fn a_turn_that_ended_before_the_watch_still_counts() {
        let (scheduler, _dir) = scheduler();
        let before = row("worker", SessionStatus::Idle, 0, Some("t1"));
        let after = row("worker", SessionStatus::Idle, 30, Some("t2"));
        *lock(&scheduler.inner.rows) = vec![after.clone()];
        scheduler
            .expect_reply("lead", wait_on("worker", Some(before)), now_ms())
            .expect("watch");
        let settled = set_rows(&scheduler, vec![after]);
        assert!(matches!(
            settled.as_slice(),
            [Settled::Reply(_, TurnEnd::Completed)]
        ));
    }

    /// Without a baseline the engine takes the chat's current row, so an idle
    /// chat is waited on until its next turn rather than firing at once.
    #[test]
    fn a_missing_baseline_waits_for_the_next_turn() {
        let (scheduler, _dir) = scheduler();
        let idle = row("worker", SessionStatus::Idle, 0, Some("t1"));
        *lock(&scheduler.inner.rows) = vec![idle.clone()];
        let watch = scheduler
            .expect_reply("lead", wait_on("worker", None), now_ms())
            .expect("watch");
        assert_eq!(watch.from.baseline.as_ref(), Some(&idle));
        assert!(set_rows(&scheduler, vec![idle]).is_empty());
    }

    /// A chat the caller just created may finish before the watch lands; the
    /// caller says it never ran, so its finished turn is not mistaken for the
    /// baseline.
    #[test]
    fn a_new_chat_that_already_finished_still_replies() {
        let (scheduler, _dir) = scheduler();
        let done = row("worker", SessionStatus::Idle, 5, Some("t1"));
        *lock(&scheduler.inner.rows) = vec![done.clone()];
        let fresh = ChatWait {
            never_ran: true,
            ..wait_on("worker", None)
        };
        let watch = scheduler
            .expect_reply("lead", fresh, now_ms())
            .expect("watch");
        assert!(
            watch.from.baseline.is_none(),
            "not filled from the current row"
        );
        assert_eq!(set_rows(&scheduler, vec![done]).len(), 1);
    }

    /// Replies are per message, not the chat's one sleep slot, and the user
    /// typing does not cancel them: the reply is still owed.
    #[test]
    fn replies_stack_and_survive_the_users_message() {
        let (scheduler, _dir) = scheduler();
        let now = now_ms();
        let a = row("worker-a", SessionStatus::Idle, 0, None);
        let b = row("worker-b", SessionStatus::Idle, 0, None);
        scheduler
            .expect_reply("lead", wait_on("worker-a", Some(a)), now)
            .expect("a");
        scheduler
            .expect_reply("lead", wait_on("worker-b", Some(b)), now)
            .expect("b");
        scheduler
            .schedule("lead", now + 60_000, None, None, now)
            .expect("its own sleep");
        scheduler.cancel_on_send("lead");
        assert!(scheduler.pending().is_empty(), "the sleep is cancelled");
        assert_eq!(scheduler.pending_replies().len(), 2, "the replies are not");

        let done_a = row("worker-a", SessionStatus::Idle, 20, Some("t1"));
        let settled = set_rows(&scheduler, vec![done_a]);
        assert_eq!(settled.len(), 1);
        assert_eq!(scheduler.pending_replies().len(), 1, "only a's reply fired");
    }

    /// A second message during the same turn leaves a second watch; that
    /// turn's end delivers its reply once.
    #[test]
    fn two_messages_in_one_turn_get_one_reply() {
        let (scheduler, _dir) = scheduler();
        let now = now_ms();
        let working = row("worker", SessionStatus::Working, 0, None);
        for _ in 0..2 {
            scheduler
                .expect_reply("lead", wait_on("worker", Some(working.clone())), now)
                .expect("watch");
        }
        assert_eq!(scheduler.pending_replies().len(), 2);
        let done = row("worker", SessionStatus::Idle, 20, Some("t1"));
        let settled = set_rows(&scheduler, vec![done]);
        assert_eq!(settled.len(), 1, "one reply for the one turn");
        assert!(scheduler.pending_replies().is_empty());
    }

    fn interrupted(chat_id: &str, secs: i64, turn: &str) -> Session {
        let mut session = row(chat_id, SessionStatus::Idle, secs, Some(turn));
        session.last_turn_outcome = Some(zeron_proto::entities::NativeTurnOutcome {
            status: zeron_proto::agent::DoneStatus::Interrupted,
            finished_at: session.updated_at,
            resumes: false,
        });
        session
    }

    /// The parent's watch survives the child's aborted turn. The user's
    /// message starts a second turn; the parent hears that turn once.
    #[test]
    fn reply_watch_survives_an_interrupted_turn() {
        let (scheduler, _dir) = scheduler();
        let baseline = row("worker", SessionStatus::Idle, 0, None);
        scheduler
            .expect_reply("lead", wait_on("worker", Some(baseline)), now_ms())
            .expect("watch");
        assert!(
            set_rows(
                &scheduler,
                vec![row("worker", SessionStatus::Working, 5, None)]
            )
            .is_empty()
        );
        let aborted = set_rows(&scheduler, vec![interrupted("worker", 10, "t1")]);
        assert!(aborted.is_empty(), "an interrupt does not consume the watch");
        assert_eq!(scheduler.pending_replies().len(), 1);
        assert!(
            set_rows(
                &scheduler,
                vec![row("worker", SessionStatus::Working, 15, Some("t1"))]
            )
            .is_empty(),
            "the resumed turn keeps the same watch"
        );
        let settled = set_rows(
            &scheduler,
            vec![row("worker", SessionStatus::Idle, 40, Some("t2"))],
        );
        assert!(matches!(
            settled.as_slice(),
            [Settled::Reply(_, TurnEnd::Completed)]
        ));
        assert!(scheduler.pending_replies().is_empty());
        assert!(
            set_rows(
                &scheduler,
                vec![row("worker", SessionStatus::Idle, 40, Some("t2"))]
            )
            .is_empty(),
            "the final reply is delivered once"
        );
    }

    /// Two watches on one chat still collapse to a single delivery after an
    /// interrupt and a resumed turn.
    #[test]
    fn reply_watch_no_double_delivery_after_resume() {
        let (scheduler, _dir) = scheduler();
        let now = now_ms();
        let baseline = row("worker", SessionStatus::Idle, 0, None);
        for _ in 0..2 {
            scheduler
                .expect_reply("lead", wait_on("worker", Some(baseline.clone())), now)
                .expect("watch");
        }
        assert!(set_rows(&scheduler, vec![interrupted("worker", 10, "t1")]).is_empty());
        let settled = set_rows(
            &scheduler,
            vec![row("worker", SessionStatus::Idle, 40, Some("t2"))],
        );
        assert_eq!(settled.len(), 1);
        assert!(scheduler.pending_replies().is_empty());
    }

    /// An interrupt that is never followed by another turn still delivers,
    /// once the chat has stayed idle through the settle window.
    #[test]
    fn reply_watch_interrupt_delivers_after_settle() {
        let (scheduler, _dir) = scheduler();
        scheduler
            .expect_reply(
                "lead",
                wait_on("worker", Some(row("worker", SessionStatus::Idle, 0, None))),
                now_ms(),
            )
            .expect("watch");
        let stopped = interrupted("worker", 10, "t1");
        assert!(set_rows(&scheduler, vec![stopped.clone()]).is_empty());
        let id = scheduler.pending_replies()[0].id.clone();
        lock(&scheduler.inner.progress).interrupt_since.insert(
            id,
            now_ms() - INTERRUPT_SETTLE_MS - 1,
        );
        let settled = set_rows(&scheduler, vec![stopped]);
        assert!(matches!(
            settled.as_slice(),
            [Settled::Reply(_, TurnEnd::Interrupted)]
        ));
        assert!(scheduler.pending_replies().is_empty());
    }

    /// Archiving the child while its watch is held for an interrupt delivers
    /// the archive, not a later turn.
    #[test]
    fn reply_watch_archived_child_no_delivery() {
        let (scheduler, _dir) = scheduler();
        let seen = collect(&scheduler);
        scheduler
            .expect_reply(
                "lead",
                wait_on("worker", Some(row("worker", SessionStatus::Idle, 0, None))),
                now_ms(),
            )
            .expect("watch");
        assert!(set_rows(&scheduler, vec![interrupted("worker", 10, "t1")]).is_empty());
        scheduler.on_archive("worker");
        let wakes = seen.lock().unwrap();
        assert_eq!(wakes.len(), 1, "{wakes:?}");
        assert!(wakes[0].prompt(now_ms()).contains("was archived"));
        assert!(scheduler.pending_replies().is_empty());
        drop(wakes);
        assert!(
            set_rows(
                &scheduler,
                vec![row("worker", SessionStatus::Idle, 40, Some("t2"))]
            )
            .is_empty(),
            "an archived child does not deliver a reply"
        );
    }

    #[test]
    fn reply_watches_survive_a_restart() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("sleeps.json");
        {
            let scheduler = SleepScheduler::open(&path).expect("open");
            scheduler
                .expect_reply("lead", wait_on("worker", None), now_ms())
                .expect("watch");
        }
        let reopened = SleepScheduler::open(&path).expect("reopen");
        let watches = reopened.pending_replies();
        assert_eq!(watches.len(), 1);
        assert_eq!(watches[0].from.chat_id, "worker");
    }

    /// Archiving the chat being waited on ends every wait on it, with that
    /// reason; archiving the waiting chat drops what it was owed.
    #[test]
    fn archiving_ends_waits_on_both_sides() {
        let (scheduler, _dir) = scheduler();
        let seen = collect(&scheduler);
        let now = now_ms();
        scheduler
            .expect_reply("lead", wait_on("worker", None), now)
            .expect("reply");
        scheduler
            .schedule_until(
                "other-lead",
                vec![wait_on("worker", None)],
                now + 60_000,
                None,
                None,
                now,
            )
            .expect("sleep");
        scheduler
            .expect_reply("gone", wait_on("worker-2", None), now)
            .expect("reply to a chat about to be archived");

        scheduler.on_archive("worker");
        let wakes = std::mem::take(&mut *seen.lock().unwrap());
        assert_eq!(wakes.len(), 2, "{wakes:?}");
        for wake in &wakes {
            let text = wake.prompt(now);
            assert!(text.contains("was archived before it finished"), "{text}");
        }
        assert!(scheduler.pending().is_empty());

        scheduler.on_archive("gone");
        assert!(
            seen.lock().unwrap().is_empty(),
            "nothing owed to an archived chat"
        );
        assert!(scheduler.pending_replies().is_empty());
    }

    #[test]
    fn retarget_keeps_replies_when_the_old_chat_is_archived() {
        let (scheduler, _dir) = scheduler();
        let now = now_ms();
        scheduler
            .expect_reply("old", wait_on("worker", None), now)
            .expect("reply");
        scheduler
            .expect_reply("other", wait_on("worker-2", None), now)
            .expect("other reply");
        scheduler
            .schedule("old", now + 60_000, None, None, now)
            .expect("sleep");
        assert_eq!(scheduler.retarget_replies("old", "new").expect("retarget"), 1);
        assert_eq!(scheduler.pending()[0].chat_id, "old", "a sleep stays put");
        scheduler.on_archive("old");
        let pending = scheduler.pending_replies();
        let ids: Vec<&str> = pending
            .iter()
            .map(|watch| watch.chat_id.as_str())
            .collect();
        assert!(ids.contains(&"new"), "{ids:?}");
        assert!(ids.contains(&"other"), "{ids:?}");
        assert!(scheduler.pending().is_empty(), "the old sleep ends with the archive");
    }

    #[test]
    fn an_unanswered_reply_expires_with_a_note() {
        let (scheduler, _dir) = scheduler();
        let seen = collect(&scheduler);
        let created = now_ms() - REPLY_WATCH_TTL_MS - 1_000;
        scheduler
            .expect_reply("lead", wait_on("worker", None), created)
            .expect("watch");
        fire_due(&scheduler.inner, now_ms());
        let wakes = seen.lock().unwrap();
        let [wake] = wakes.as_slice() else {
            panic!("one expiry: {wakes:?}");
        };
        assert!(wake.prompt(now_ms()).contains("stopped waiting"));
        assert!(scheduler.pending_replies().is_empty());
    }

    #[tokio::test]
    async fn a_settled_wait_delivers_the_chats_last_message() {
        let (scheduler, _dir) = scheduler();
        let seen = collect(&scheduler);
        let reads = Arc::new(AtomicUsize::new(0));
        let count = reads.clone();
        // The transcript lags the row for one read, then has the reply.
        scheduler.set_reader(Arc::new(move |_chat: &str, _watcher: Option<&str>| {
            if count.fetch_add(1, Ordering::Relaxed) == 0 {
                ReplyRead::NotYet
            } else {
                ReplyRead::Ready(Some("## Report\nDone.".into()))
            }
        }));
        let watch = scheduler
            .expect_reply("lead", wait_on("worker", None), now_ms())
            .expect("watch");
        deliver_settled(
            scheduler.inner.clone(),
            Settled::Reply(Box::new(watch), TurnEnd::Completed),
        )
        .await;
        let wakes = seen.lock().unwrap();
        let text = wakes[0].prompt(now_ms());
        assert!(
            text.starts_with("[Reply from Zeron chat worker title"),
            "{text}"
        );
        assert!(text.ends_with("## Report\nDone."), "{text}");
        assert!(reads.load(Ordering::Relaxed) >= 2);
    }

    #[test]
    fn rpc_checks_waits_and_defaults_the_backstop() {
        let (scheduler, _dir) = scheduler();
        let params = |value: serde_json::Value| -> SleepParams {
            serde_json::from_value(value).expect("params")
        };
        let own = sleep(
            &scheduler,
            params(serde_json::json!({
                "chatId": "lead",
                "untilChats": [{ "chatId": "lead" }],
            })),
        );
        assert!(own.is_err(), "a chat cannot wait on itself");

        let result = sleep(
            &scheduler,
            params(serde_json::json!({
                "chatId": "lead",
                "untilChats": [{ "chatId": "worker" }, { "chatId": "worker" }],
            })),
        )
        .expect("a chat wait needs no duration");
        let record = result.scheduled.expect("scheduled");
        assert_eq!(record.until_chats.len(), 1, "duplicates collapse");
        assert_eq!(record.duration_ms(), DEFAULT_CHAT_WAIT_BACKSTOP_MS);
    }

    fn entry(role: &str, status: &str, parts: serde_json::Value) -> SessionMessageEntry {
        serde_json::from_value(serde_json::json!({
            "id": format!("{role}-{status}"),
            "role": role,
            "parts": parts,
            "createdAt": 1,
            "deviceId": "dev",
            "status": status,
        }))
        .expect("entry")
    }

    #[test]
    fn the_reply_is_the_text_after_the_last_tool_call() {
        let user = entry(
            "user",
            "complete",
            serde_json::json!([{ "kind": "text", "id": "u", "text": "do it" }]),
        );
        let reply = entry(
            "assistant",
            "complete",
            serde_json::json!([
                { "kind": "text", "id": "a", "text": "Looking at the code." },
                { "kind": "image", "id": "i", "path": "/x.png", "name": "x", "mimeType": "image/png" },
                { "kind": "text", "id": "b", "text": "## Report" },
                { "kind": "text", "id": "c", "text": "Fixed." },
            ]),
        );
        assert_eq!(
            last_turn_reply(&[user.clone(), reply]),
            ReplyRead::Ready(Some("## Report\n\nFixed.".into()))
        );
        let streaming = entry(
            "assistant",
            "streaming",
            serde_json::json!([{ "kind": "text", "id": "s", "text": "half" }]),
        );
        assert_eq!(
            last_turn_reply(&[user.clone(), streaming]),
            ReplyRead::NotYet
        );
        assert_eq!(
            last_turn_reply(&[user]),
            ReplyRead::NotYet,
            "not synced yet"
        );
    }

    #[test]
    fn a_failed_turn_replies_with_its_error() {
        let user = entry(
            "user",
            "complete",
            serde_json::json!([{ "kind": "text", "id": "u", "text": "do it" }]),
        );
        let failed = entry(
            "assistant",
            "complete",
            serde_json::json!([{ "kind": "error", "id": "e", "message": "provider exited" }]),
        );
        assert_eq!(
            last_turn_reply(&[user, failed]),
            ReplyRead::Ready(Some("provider exited".into()))
        );
    }

    fn command(id: &str, payload: serde_json::Value, status: &str) -> SessionCommandEntry {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "payload": payload,
            "issuedBy": "dev",
            "issuedAt": 1,
            "status": status,
            "resolution": format!("{id}: no such ref"),
        }))
        .expect("command")
    }

    #[test]
    fn a_prompt_rejected_before_it_landed_replies_with_the_rejection() {
        let prompt = |id: &str, message_id: &str, status: &str| {
            command(
                id,
                serde_json::json!({ "kind": "steer", "prompt": "go", "messageId": message_id }),
                status,
            )
        };
        let rejected = prompt("cmd-1", "m1", "rejected");
        assert_eq!(
            rejected_reply(std::slice::from_ref(&rejected), &[]),
            Some(ReplyRead::Ready(Some("cmd-1: no such ref".into())))
        );
        // Its message landed after all: the transcript answers, not this.
        let landed = entry(
            "user",
            "complete",
            serde_json::json!([{ "kind": "text", "id": "u", "text": "go" }]),
        );
        let landed = SessionMessageEntry {
            id: "m1".into(),
            ..landed
        };
        assert_eq!(
            rejected_reply(std::slice::from_ref(&rejected), &[landed]),
            None
        );
        // A newer prompt that was taken supersedes the old refusal.
        assert_eq!(
            rejected_reply(&[rejected.clone(), prompt("cmd-2", "m2", "applied")], &[]),
            None
        );
        // Controls and wakes don't count as the newest prompt.
        let interrupt = command(
            "cmd-3",
            serde_json::json!({ "kind": "interrupt" }),
            "rejected",
        );
        let wake = command(
            "cmd-4",
            serde_json::json!({ "kind": "steer", "prompt": "wake", "messageId": null }),
            "applied",
        );
        assert_eq!(
            rejected_reply(&[rejected, interrupt, wake], &[]),
            Some(ReplyRead::Ready(Some("cmd-1: no such ref".into())))
        );
    }

    fn send_tool_part(id: &str, chat: &str, is_error: bool, output: Option<&str>) -> serde_json::Value {
        let mut part = serde_json::json!({
            "kind": "tool",
            "id": id,
            "call": {
                "kind": "mcp",
                "server": "zeron",
                "tool": "send_message",
                "input": { "chat": chat }
            },
            "isError": is_error,
            "resolved": true,
        });
        if let Some(output) = output {
            part["output"] = serde_json::json!(output);
        }
        part
    }

    fn exec_tool_part(id: &str, cmd: &str) -> serde_json::Value {
        serde_json::json!({
            "kind": "tool",
            "id": id,
            "call": { "kind": "exec", "command": cmd },
            "isError": false,
            "resolved": true,
        })
    }

    #[test]
    fn closing_send_to_parent_is_detected_while_interim_and_other_targets_are_not() {
        let parent = "c221a803-1a71-4e1a-b8b7-f7882673c7c6";
        let user = entry(
            "user",
            "complete",
            serde_json::json!([{ "kind": "text", "id": "u", "text": "do task" }]),
        );

        // 1. Closing send_message to parent (after work + with trailing text).
        let closing = entry(
            "assistant",
            "complete",
            serde_json::json!([
                exec_tool_part("t1", "cargo test"),
                send_tool_part("t2", parent, false, None),
                { "kind": "text", "id": "txt", "text": "Reported to coordinator." },
            ]),
        );
        assert!(closing_sent_to(&[user.clone(), closing], parent));

        // 2. Short 8-char prefix or resolved chatId in output matches too.
        let by_prefix = entry(
            "assistant",
            "complete",
            serde_json::json!([send_tool_part("t1", "c221a803", false, None)]),
        );
        assert!(closing_sent_to(&[user.clone(), by_prefix], parent));
        let by_output = entry(
            "assistant",
            "complete",
            serde_json::json!([send_tool_part(
                "t1",
                "Zeron",
                false,
                Some(r#"{"chatId":"c221a803-1a71-4e1a-b8b7-f7882673c7c6","title":"Zeron"}"#),
            )]),
        );
        assert!(closing_sent_to(&[user.clone(), by_output], parent));

        // 3. Interim send_message to parent followed by another tool call is NOT closing.
        let interim = entry(
            "assistant",
            "complete",
            serde_json::json!([
                send_tool_part("t1", parent, false, None),
                exec_tool_part("t2", "cargo test"),
                { "kind": "text", "id": "txt", "text": "## Report\nAll green." },
            ]),
        );
        assert!(!closing_sent_to(&[user.clone(), interim], parent));

        // 4. Closing send_message to a different chat does NOT suppress parent's watch.
        let to_other = entry(
            "assistant",
            "complete",
            serde_json::json!([send_tool_part("t1", "other-chat-9999", false, None)]),
        );
        assert!(!closing_sent_to(&[user.clone(), to_other], parent));

        // 5. Failed send_message to parent does NOT suppress parent's watch.
        let failed_send = entry(
            "assistant",
            "complete",
            serde_json::json!([send_tool_part("t1", parent, true, None)]),
        );
        assert!(!closing_sent_to(&[user.clone(), failed_send], parent));

        // 6. Grok use_tool wrapper and send_messages batch are recognized.
        let wrapped = entry(
            "assistant",
            "complete",
            serde_json::json!([{
                "kind": "tool",
                "id": "t1",
                "call": {
                    "kind": "unknown",
                    "name": "use_tool",
                    "input": {
                        "tool_name": "zeron__send_messages",
                        "tool_input": { "requests": [{ "chat": "other" }, { "chat": parent }] }
                    }
                },
                "isError": false,
                "resolved": true,
            }]),
        );
        assert!(closing_sent_to(&[user, wrapped], parent));
    }

    #[tokio::test]
    async fn deliver_settled_suppresses_reply_when_reader_reports_already_sent() {
        let (scheduler, _dir) = scheduler();
        let seen = collect(&scheduler);
        scheduler.set_reader(Arc::new(|_chat: &str, watcher: Option<&str>| {
            if watcher == Some("lead") {
                ReplyRead::AlreadySent
            } else {
                ReplyRead::Ready(Some("## Report\nDone.".into()))
            }
        }));
        let watch = scheduler
            .expect_reply("lead", wait_on("worker", None), now_ms())
            .expect("watch");
        deliver_settled(
            scheduler.inner.clone(),
            Settled::Reply(Box::new(watch), TurnEnd::Completed),
        )
        .await;
        assert!(
            seen.lock().unwrap().is_empty(),
            "closing send_message to lead suppresses redundant [Reply from ...]"
        );

        // Non-completed turn ends still deliver even if reader would suppress Completed.
        let errored_watch = scheduler
            .expect_reply("lead", wait_on("worker", None), now_ms())
            .expect("watch");
        deliver_settled(
            scheduler.inner.clone(),
            Settled::Reply(Box::new(errored_watch), TurnEnd::Errored),
        )
        .await;
        assert_eq!(seen.lock().unwrap().len(), 1);
    }
}

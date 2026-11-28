//! Self-healing turns: a turn the provider connection killed resumes itself.
//!
//! A Cursor turn fifty tool calls in ends with `RetriableError: [canceled]
//! http/2 stream closed` and the user has to type "continue" (chat f697cb55,
//! 2026-11-06; three worker turns the same day). The harness session is
//! intact — only the stream died — so the engine does what the user did:
//! after a short backoff it dispatches a continuation prompt into the same
//! provider session. The transcript shows a status line in the error's
//! place, the chat stays `Working` throughout (a coordinator waiting on the
//! turn sees the eventual reply, not the blip), and the budget is three
//! consecutive resumes — a fourth failure stays an error, as before.
//!
//! Nothing resumes when the turn was interrupted, the chat is archived, the
//! user already has a message on its way (that message continues the work
//! instead), or the error is one a retry cannot fix
//! ([`zeron_harness::transient_provider_error`] decides).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use zeron_proto::{DoneStatus, HarnessId, SessionStatus};

use super::{Inner, SessionsEngine, lock};

/// Consecutive transient failures a chat may heal before the error stands.
pub(super) const MAX_AUTO_RESUMES: u32 = 3;

/// Default wait before each resume, by attempt (1-based; the last repeats).
const DEFAULT_BACKOFF: [Duration; 3] = [
    Duration::from_secs(5),
    Duration::from_secs(20),
    Duration::from_secs(60),
];

/// What the model is told. Short on purpose: it already has the context.
pub(crate) const CONTINUATION_PROMPT: &str = "Your previous turn was cut off by a transient provider error. Continue from where you left off.";

/// Per-chat auto-resume bookkeeping.
#[derive(Default)]
pub(super) struct AutoResumes {
    states: Mutex<HashMap<String, ChatState>>,
    /// Backoff schedule (tests shorten it).
    backoff: Mutex<Vec<Duration>>,
    tickets: std::sync::atomic::AtomicU64,
}

#[derive(Default)]
struct ChatState {
    /// Consecutive transient failures since the last turn that completed.
    attempts: u32,
    /// A resume waiting out its backoff; cancelling it drops the resume.
    pending: Option<PendingResume>,
}

#[derive(Clone)]
struct PendingResume {
    /// Distinguishes this slot from a later one on the same chat.
    ticket: u64,
    token: CancellationToken,
}

/// The transcript's word for the blip, in place of the raw error.
pub(crate) fn notice(attempt: u32) -> String {
    format!("Connection to the model dropped — resuming ({attempt}/{MAX_AUTO_RESUMES})…")
}

impl AutoResumes {
    fn delay(&self, attempt: u32) -> Duration {
        let schedule = lock(&self.backoff);
        let schedule: &[Duration] = if schedule.is_empty() {
            &DEFAULT_BACKOFF
        } else {
            &schedule
        };
        let index = (attempt.max(1) as usize - 1).min(schedule.len() - 1);
        schedule[index]
    }
}

impl Inner {
    /// Decide whether the turn that just failed with `error` (already
    /// classified transient as `kind`) resumes. `Some(attempt)` means yes:
    /// the attempt is counted and a pending slot is held for the backoff.
    pub(super) fn plan_auto_resume(
        &self,
        chat_id: &str,
        run_id: &str,
        harness: HarnessId,
        kind: &'static str,
        error: &str,
    ) -> Option<u32> {
        let host = self.doc_host()?;
        if host.is_archived(chat_id) {
            tracing::info!(chat = %chat_id, %kind, "transient provider error; chat archived, not resuming");
            return None;
        }
        // A message the user already sent continues the work instead: a
        // steer this run accepted (re-dispatched at its exit), one still on
        // its way through the command log, or a queued row the turn end
        // would drain.
        if self.has_pending_steers(chat_id, run_id)
            || self.continues_with_sent_message(chat_id)
            || host
                .open(chat_id)
                .is_ok_and(|handle| handle.has_deliverable_queue())
        {
            tracing::info!(chat = %chat_id, %kind, "transient provider error; a sent message continues instead");
            return None;
        }
        let mut states = lock(&self.auto_resumes.states);
        let state = states.entry(chat_id.to_owned()).or_default();
        if state.attempts >= MAX_AUTO_RESUMES {
            tracing::warn!(
                chat = %chat_id,
                harness = %harness.as_str(),
                attempts = state.attempts,
                %kind,
                %error,
                "transient provider error; auto-resume budget spent"
            );
            return None;
        }
        state.attempts += 1;
        state.pending = Some(PendingResume {
            ticket: self
                .auto_resumes
                .tickets
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            token: CancellationToken::new(),
        });
        tracing::warn!(
            chat = %chat_id,
            harness = %harness.as_str(),
            attempt = state.attempts,
            max = MAX_AUTO_RESUMES,
            %kind,
            %error,
            "transient provider error; auto-resuming the turn"
        );
        Some(state.attempts)
    }

    /// A turn completed normally: the next blip starts a fresh budget.
    pub(super) fn clear_auto_resumes(&self, chat_id: &str) {
        lock(&self.auto_resumes.states).remove(chat_id);
    }

    /// Drop a resume waiting out its backoff (an interrupt, a new prompt).
    /// Returns whether one was pending.
    pub(super) fn cancel_auto_resume(&self, chat_id: &str) -> bool {
        let pending = lock(&self.auto_resumes.states)
            .get_mut(chat_id)
            .and_then(|state| state.pending.take());
        match pending {
            Some(pending) => {
                pending.token.cancel();
                true
            }
            None => false,
        }
    }

    /// Whether a resume is waiting out its backoff.
    #[cfg(test)]
    pub(super) fn auto_resume_pending(&self, chat_id: &str) -> bool {
        lock(&self.auto_resumes.states)
            .get(chat_id)
            .is_some_and(|state| state.pending.is_some())
    }

    /// Backoff over, nothing cancelled it: the pending slot becomes this
    /// dispatch. `false` when the slot is gone or was replaced.
    fn claim_auto_resume(&self, chat_id: &str, ticket: u64) -> bool {
        let mut states = lock(&self.auto_resumes.states);
        let Some(state) = states.get_mut(chat_id) else {
            return false;
        };
        match &state.pending {
            Some(pending) if pending.ticket == ticket => {
                state.pending = None;
                true
            }
            _ => false,
        }
    }

    fn pending_auto_resume(&self, chat_id: &str) -> Option<PendingResume> {
        lock(&self.auto_resumes.states)
            .get(chat_id)
            .and_then(|state| state.pending.clone())
    }
}

impl SessionsEngine {
    /// Shorten (or lengthen) the wait before each resume. Tests.
    #[cfg(test)]
    pub(crate) fn set_auto_resume_backoff(&self, schedule: Vec<Duration>) {
        *lock(&self.inner.auto_resumes.backoff) = schedule;
    }
}

/// The resume itself, run as its own task once the failed run has settled:
/// wait out the backoff (keeping the `Working` row fresh), re-check the
/// gates, then dispatch the continuation into the chat's remembered harness
/// session.
pub(super) async fn run_auto_resume(
    inner: std::sync::Arc<Inner>,
    chat_id: String,
    harness: HarnessId,
    attempt: u32,
) {
    let Some(PendingResume { ticket, token }) = inner.pending_auto_resume(&chat_id) else {
        return; // cancelled before the run settled
    };
    let delay = inner.auto_resumes.delay(attempt);
    let deadline = tokio::time::Instant::now() + delay;
    let mut heartbeat = tokio::time::interval(Duration::from_secs(15));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    heartbeat.tick().await;
    loop {
        tokio::select! {
            _ = token.cancelled() => {
                tracing::info!(chat = %chat_id, attempt, "auto-resume cancelled during backoff");
                return;
            }
            _ = tokio::time::sleep_until(deadline) => break,
            _ = heartbeat.tick() => inner.touch_session(&chat_id),
        }
    }
    if inner
        .shutting_down
        .load(std::sync::atomic::Ordering::Acquire)
    {
        return;
    }
    let engine = SessionsEngine { inner };
    let Some(host) = engine.inner.doc_host() else {
        return;
    };
    if host.is_archived(&chat_id) {
        if engine.inner.claim_auto_resume(&chat_id, ticket) {
            tracing::info!(chat = %chat_id, attempt, "auto-resume dropped: chat archived during backoff");
            engine.inner.set_status_with_completion(
                &chat_id,
                SessionStatus::Idle,
                false,
                None,
                Some(DoneStatus::Interrupted),
            );
        }
        return;
    }
    if !engine.inner.claim_auto_resume(&chat_id, ticket) {
        return; // a prompt or an interrupt took over meanwhile
    }
    let request = engine
        .last_request(&chat_id)
        .or_else(|| host.request_from_chat_row(&chat_id, ""));
    let Some(mut request) = request else {
        tracing::warn!(chat = %chat_id, attempt, "auto-resume skipped: no run config");
        engine
            .inner
            .set_status(&chat_id, SessionStatus::Errored, false);
        return;
    };
    request.prompt = CONTINUATION_PROMPT.to_owned();
    request.resume = None; // dispatch re-injects the remembered harness session
    request.attachments = Vec::new();
    let harness = request.harness.unwrap_or(harness);
    match host
        .dispatch_with_source_context(&engine, &chat_id, harness, request, None)
        .await
    {
        Ok(_) => tracing::info!(
            chat = %chat_id,
            harness = %harness.as_str(),
            attempt,
            "auto-resumed turn after transient provider error"
        ),
        Err(err) => {
            tracing::warn!(chat = %chat_id, attempt, error = %err, "auto-resume dispatch failed");
            engine
                .inner
                .set_status(&chat_id, SessionStatus::Errored, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use zeron_doc::{MessagePart, MessageRole, MessageStatus};
    use zeron_proto::{AgentEvent, DoneStatus, HarnessId, RunRequest, SessionStatus};

    use super::*;

    const CURSOR_ERROR: &str =
        "RetriableError: [canceled] http/2 stream closed with error code CANCEL (0x8)";

    /// One `run()` per scripted turn: each hands back its events, then
    /// stays open like a live child would.
    struct ScriptedHarness {
        turns: Mutex<std::collections::VecDeque<Vec<AgentEvent>>>,
        runs: Arc<AtomicUsize>,
        requests: Arc<Mutex<Vec<RunRequest>>>,
    }

    #[async_trait::async_trait]
    impl zeron_harness::Harness for ScriptedHarness {
        fn id(&self) -> HarnessId {
            HarnessId::Cursor
        }
        fn display_name(&self) -> &str {
            "Scripted cursor"
        }
        fn supports_steering(&self) -> bool {
            false
        }
        fn steering_mode(&self) -> zeron_proto::SteeringMode {
            zeron_proto::SteeringMode::TurnBoundary
        }
        fn reasoning_levels(&self) -> &[zeron_proto::ReasoningLevel] {
            &[]
        }
        fn deterministic_turn_end(&self) -> bool {
            true
        }
        async fn models(&self) -> Result<Vec<zeron_proto::Model>, zeron_harness::HarnessError> {
            Ok(vec![])
        }
        async fn run(
            &self,
            request: RunRequest,
            _controls: zeron_harness::RunControls,
        ) -> Result<
            futures::stream::BoxStream<'static, Result<AgentEvent, zeron_harness::HarnessError>>,
            zeron_harness::HarnessError,
        > {
            use futures::StreamExt;
            self.runs.fetch_add(1, Ordering::SeqCst);
            lock(&self.requests).push(request);
            let events = lock(&self.turns)
                .pop_front()
                .unwrap_or_else(|| vec![done(DoneStatus::Errored, Some("script exhausted"))]);
            Ok(futures::stream::iter(events.into_iter().map(Ok))
                .chain(futures::stream::pending())
                .boxed())
        }
    }

    fn started(session_id: &str) -> AgentEvent {
        AgentEvent::SessionStarted {
            harness: HarnessId::Cursor,
            model: "scripted".into(),
            tools: vec![],
            cwd: "/tmp".into(),
            session_id: session_id.into(),
            assistant_message_id: "a".into(),
        }
    }

    fn done(status: DoneStatus, error: Option<&str>) -> AgentEvent {
        AgentEvent::Done {
            status,
            result: None,
            error: error.map(str::to_owned),
            session_id: Some("sess-1".into()),
        }
    }

    fn failing_turn(error: &str) -> Vec<AgentEvent> {
        vec![
            started("sess-1"),
            AgentEvent::TextDelta {
                text: "partial work ".into(),
            },
            done(DoneStatus::Errored, Some(error)),
        ]
    }

    fn completing_turn(text: &str) -> Vec<AgentEvent> {
        vec![
            started("sess-1"),
            AgentEvent::TextDelta { text: text.into() },
            done(DoneStatus::Completed, None),
        ]
    }

    struct Fixture {
        core: crate::EngineCore,
        runs: Arc<AtomicUsize>,
        requests: Arc<Mutex<Vec<RunRequest>>>,
        _temp: tempfile::TempDir,
    }

    async fn fixture(turns: Vec<Vec<AgentEvent>>, backoff: Duration) -> Fixture {
        let runs = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        fixture_with(
            Arc::new(ScriptedHarness {
                turns: Mutex::new(turns.into()),
                runs: runs.clone(),
                requests: requests.clone(),
            }),
            runs,
            requests,
            backoff,
        )
        .await
    }

    async fn fixture_with(
        harness: Arc<dyn zeron_harness::Harness>,
        runs: Arc<AtomicUsize>,
        requests: Arc<Mutex<Vec<RunRequest>>>,
        backoff: Duration,
    ) -> Fixture {
        let temp = tempfile::tempdir().unwrap();
        let registry = crate::HarnessRegistry::new();
        registry.register(harness);
        let core = crate::EngineCore::assemble_with_profile(
            crate::EngineProfile::local(temp.path()).unwrap(),
            Arc::new(registry),
            HarnessId::Cursor,
            None,
        )
        .unwrap();
        core.sessions.set_auto_resume_backoff(vec![backoff]);
        core.workspace
            .create_chat("chat", None, Some(&core.device_id), None, None)
            .unwrap();
        Fixture {
            core,
            runs,
            requests,
            _temp: temp,
        }
    }

    fn request() -> RunRequest {
        RunRequest {
            mcp: None,
            prompt: "do the thing".into(),
            harness: None,
            model: Some("composer".into()),
            reasoning: None,
            model_options: serde_json::Map::new(),
            cwd: "/tmp".into(),
            sandbox: zeron_proto::SandboxLevel::WorkspaceWrite,
            auto_approve: true,
            resume: None,
            attachments: Vec::new(),
            worktree: None,
            env: Default::default(),
            access: Default::default(),
            extra_mcp: Vec::new(),
            zeron_mcp_only: false,
            plan: false,
            code_mode: false,
        }
    }

    async fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while !cond() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
    }

    fn error_parts(entries: &[zeron_doc::SessionMessageEntry]) -> Vec<String> {
        entries
            .iter()
            .flat_map(|entry| entry.parts.iter())
            .filter_map(|part| match part {
                MessagePart::Error { message, .. } => Some(message.clone()),
                _ => None,
            })
            .collect()
    }

    /// Every status the session row went through, from dispatch on.
    fn record_statuses(core: &crate::EngineCore) -> Arc<Mutex<Vec<SessionStatus>>> {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut rx = core.sessions.watch_sessions();
        let sink = seen.clone();
        tokio::spawn(async move {
            while rx.changed().await.is_ok() {
                if let Some(row) = rx.borrow().iter().find(|s| s.chat_id == "chat") {
                    lock(&sink).push(row.status);
                }
            }
        });
        seen
    }

    #[tokio::test]
    async fn auto_resume_continues_the_same_session_after_a_transient_error() {
        let fx = fixture(
            vec![failing_turn(CURSOR_ERROR), completing_turn("all done")],
            Duration::from_millis(50),
        )
        .await;
        let statuses = record_statuses(&fx.core);
        fx.core
            .sessions
            .dispatch("chat", HarnessId::Cursor, request(), None)
            .await
            .unwrap();
        wait_until("the resumed turn to complete", || {
            fx.core.sessions.session_status("chat").is_some_and(|s| {
                s.status == SessionStatus::Idle
                    && s.last_turn_outcome
                        .is_some_and(|o| o.status == DoneStatus::Completed)
            })
        })
        .await;

        assert_eq!(fx.runs.load(Ordering::SeqCst), 2, "exactly one auto-resume");
        let requests = lock(&fx.requests);
        assert_eq!(requests[1].prompt, CONTINUATION_PROMPT);
        assert_eq!(
            requests[1].resume.as_deref(),
            Some("sess-1"),
            "the resume continues the same harness session"
        );
        // The blip never surfaced as an errored turn: a coordinator waiting
        // on this chat sees Working until the real reply lands.
        assert!(
            !lock(&statuses).contains(&SessionStatus::Errored),
            "statuses: {:?}",
            lock(&statuses)
        );
        let row = fx.core.sessions.session_status("chat").unwrap();
        assert!(row.last_completed_turn.is_some(), "one completed reply");

        let entries = fx
            .core
            .doc_host
            .open("chat")
            .unwrap()
            .doc()
            .read_entries()
            .unwrap();
        let errors = error_parts(&entries);
        assert_eq!(
            errors,
            vec![notice(1)],
            "status line replaces the raw error"
        );
        let assistant: Vec<_> = entries
            .iter()
            .filter(|e| e.role == MessageRole::Assistant)
            .collect();
        assert_eq!(assistant.len(), 2);
        assert_eq!(assistant[0].status, Some(MessageStatus::Complete));
        assert!(matches!(
            assistant[1].parts.last(),
            Some(MessagePart::Text { text, .. }) if text == "all done"
        ));
        fx.core.sessions.shutdown().await;
    }

    /// The real Cursor adapter over the harness crate's fake shim: the SDK
    /// settles the run `finished` with the provider error as the reply's
    /// last text (chats b1b440a9, 2e8aee9a), and the turn still heals.
    #[cfg(unix)]
    #[tokio::test]
    async fn auto_resume_heals_a_cursor_turn_that_finished_on_a_provider_error() {
        let shim = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../harness/tests/fixtures/fake-cursor-shim.sh");
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755));
        }
        let fx = fixture_with(
            Arc::new(zeron_harness::CursorHarness::new().with_executable(shim)),
            Arc::new(AtomicUsize::new(0)),
            Arc::new(Mutex::new(Vec::new())),
            Duration::from_millis(50),
        )
        .await;
        let statuses = record_statuses(&fx.core);
        let mut request = request();
        request.prompt = "scenario:provider-error".into();
        request.model = None;
        fx.core
            .sessions
            .dispatch("chat", HarnessId::Cursor, request, None)
            .await
            .unwrap();
        wait_until("the resumed turn to complete", || {
            fx.core.sessions.session_status("chat").is_some_and(|s| {
                s.status == SessionStatus::Idle
                    && s.last_turn_outcome
                        .is_some_and(|o| o.status == DoneStatus::Completed)
            })
        })
        .await;

        assert!(
            !lock(&statuses).contains(&SessionStatus::Errored),
            "statuses: {:?}",
            lock(&statuses)
        );
        let entries = fx
            .core
            .doc_host
            .open("chat")
            .unwrap()
            .doc()
            .read_entries()
            .unwrap();
        assert_eq!(
            error_parts(&entries),
            vec![notice(1)],
            "the error text is replaced by the resume notice"
        );
        let assistant: Vec<_> = entries
            .iter()
            .filter(|e| e.role == MessageRole::Assistant)
            .collect();
        assert_eq!(assistant.len(), 2, "{assistant:?}");
        // What streamed before the drop stays in the transcript…
        assert!(
            assistant[0].parts.iter().any(|part| matches!(
                part,
                MessagePart::Text { text, .. } if text.contains("RetriableError")
            )),
            "{:?}",
            assistant[0].parts
        );
        // …and the continuation ran in the same SDK agent (the fake shim
        // answers the resume of `agent-dropped` with this line).
        assert!(
            matches!(
                assistant[1].parts.last(),
                Some(MessagePart::Text { text, .. }) if text == "Resumed after the drop."
            ),
            "{:?}",
            assistant[1].parts
        );
        // The reply a waiting coordinator reads is the resumed turn's, not
        // the error (the row never rested before it, see the statuses above).
        assert_eq!(
            crate::agent_rpc::sleep::last_turn_reply(&zeron_doc::join_continuation_entries(
                entries
            )),
            crate::agent_rpc::sleep::ReplyRead::Ready(Some("Resumed after the drop.".into()))
        );
        fx.core.sessions.shutdown().await;
    }

    /// `cursor-agent acp` over the harness crate's fake agent, dispatched
    /// into a turn whose auth token expires after a tool call (chat
    /// 995144ab). `retry` is the fake's scenario for the resumed turn.
    #[cfg(unix)]
    async fn auth_expired_mid_turn(retry: &str) -> AuthExpired {
        let agent = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../harness/tests/fixtures/fake-acp.sh");
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755));
        }
        let fx = fixture_with(
            Arc::new(zeron_harness::AcpHarness::cursor_agent().with_executable(agent)),
            Arc::new(AtomicUsize::new(0)),
            Arc::new(Mutex::new(Vec::new())),
            Duration::from_millis(50),
        )
        .await;
        let statuses = record_statuses(&fx.core);
        let launches = tempfile::NamedTempFile::new().unwrap();
        let mut request = request();
        request.prompt = "scenario:auth-expired".into();
        request.model = None;
        request.env.insert("FAKE_RESUMED_TURN".into(), retry.into());
        request.env.insert(
            "FAKE_LAUNCH_LOG".into(),
            launches.path().to_string_lossy().into_owned(),
        );
        fx.core
            .sessions
            .dispatch("chat", HarnessId::Cursor, request, None)
            .await
            .unwrap();
        AuthExpired {
            fx,
            statuses,
            launches,
        }
    }

    #[cfg(unix)]
    struct AuthExpired {
        fx: Fixture,
        statuses: Arc<Mutex<Vec<SessionStatus>>>,
        /// A line per agent launched.
        launches: tempfile::NamedTempFile,
    }

    #[cfg(unix)]
    impl AuthExpired {
        fn launches(&self) -> usize {
            std::fs::read_to_string(self.launches.path())
                .unwrap()
                .lines()
                .count()
        }
    }

    /// `cursor-agent` settles the prompt `end_turn` after `Please sign in to
    /// continue` when its token expires under a working turn; the retry, in
    /// the same session with the token renewed, finishes the turn.
    #[cfg(unix)]
    #[tokio::test]
    async fn auto_resume_heals_a_cursor_turn_whose_auth_expired_mid_turn() {
        let run = auth_expired_mid_turn("resumed").await;
        let (fx, statuses) = (&run.fx, &run.statuses);
        wait_until("the resumed turn to complete", || {
            fx.core.sessions.session_status("chat").is_some_and(|s| {
                s.status == SessionStatus::Idle
                    && s.last_turn_outcome
                        .is_some_and(|o| o.status == DoneStatus::Completed)
            })
        })
        .await;

        assert!(
            !lock(statuses).contains(&SessionStatus::Errored),
            "statuses: {:?}",
            lock(statuses)
        );
        let entries = fx
            .core
            .doc_host
            .open("chat")
            .unwrap()
            .doc()
            .read_entries()
            .unwrap();
        assert_eq!(error_parts(&entries), vec![notice(1)]);
        let assistant: Vec<_> = entries
            .iter()
            .filter(|e| e.role == MessageRole::Assistant)
            .collect();
        assert_eq!(assistant.len(), 2, "{assistant:?}");
        // The continuation ran in the session the failed run minted (the
        // fake answers the load of it with this line).
        assert!(
            matches!(
                assistant[1].parts.last(),
                Some(MessagePart::Text { text, .. }) if text == "back again"
            ),
            "{:?}",
            assistant[1].parts
        );
        assert_eq!(run.launches(), 2, "the run and one resume");
        fx.core.sessions.shutdown().await;
    }

    /// The account really is signed out: the retry is answered with the same
    /// line as its only output, and that error stands. One resume, no more.
    #[cfg(unix)]
    #[tokio::test]
    async fn auto_resume_stops_at_a_cursor_retry_that_is_signed_out() {
        let run = auth_expired_mid_turn("signed-out").await;
        let fx = &run.fx;
        wait_until("the chat to error out", || {
            fx.core
                .sessions
                .session_status("chat")
                .is_some_and(|s| s.status == SessionStatus::Errored)
        })
        .await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!fx.core.sessions.inner.auto_resume_pending("chat"));
        assert_eq!(
            fx.core.sessions.session_status("chat").unwrap().status,
            SessionStatus::Errored
        );
        let entries = fx
            .core
            .doc_host
            .open("chat")
            .unwrap()
            .doc()
            .read_entries()
            .unwrap();
        assert_eq!(
            error_parts(&entries),
            vec![notice(1), "Please sign in to continue".to_owned()],
            "the retry's error is the one the user reads"
        );
        assert_eq!(run.launches(), 2, "the run and one resume");
        fx.core.sessions.shutdown().await;
    }

    #[tokio::test]
    async fn auto_resume_interrupt_during_backoff_cancels_the_resume() {
        let fx = fixture(
            vec![failing_turn(CURSOR_ERROR), completing_turn("never")],
            Duration::from_millis(400),
        )
        .await;
        fx.core
            .sessions
            .dispatch("chat", HarnessId::Cursor, request(), None)
            .await
            .unwrap();
        wait_until("the backoff to start", || {
            fx.core.sessions.inner.auto_resume_pending("chat") && !fx.core.sessions.has_run("chat")
        })
        .await;
        assert_eq!(
            fx.core.sessions.session_status("chat").unwrap().status,
            SessionStatus::Working,
            "the row stays Working through the backoff"
        );

        assert!(fx.core.sessions.interrupt("chat").await.unwrap());
        let row = fx.core.sessions.session_status("chat").unwrap();
        assert_eq!(row.status, SessionStatus::Idle);
        assert_eq!(
            row.last_turn_outcome.map(|o| o.status),
            Some(DoneStatus::Interrupted)
        );
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert_eq!(
            fx.runs.load(Ordering::SeqCst),
            1,
            "no resume after the interrupt"
        );
        assert!(!fx.core.sessions.inner.auto_resume_pending("chat"));
        fx.core.sessions.shutdown().await;
    }

    #[tokio::test]
    async fn auto_resume_gives_up_after_three_consecutive_failures() {
        let fx = fixture(
            vec![
                failing_turn(CURSOR_ERROR),
                failing_turn("RetriableError: [unavailable] PING timed out"),
                failing_turn(CURSOR_ERROR),
                failing_turn(CURSOR_ERROR),
                completing_turn("unreachable"),
            ],
            Duration::from_millis(20),
        )
        .await;
        fx.core
            .sessions
            .dispatch("chat", HarnessId::Cursor, request(), None)
            .await
            .unwrap();
        wait_until("the chat to error out", || {
            fx.core
                .sessions
                .session_status("chat")
                .is_some_and(|s| s.status == SessionStatus::Errored)
        })
        .await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            fx.runs.load(Ordering::SeqCst),
            4,
            "first run + three resumes"
        );
        let entries = fx
            .core
            .doc_host
            .open("chat")
            .unwrap()
            .doc()
            .read_entries()
            .unwrap();
        assert_eq!(
            error_parts(&entries),
            vec![notice(1), notice(2), notice(3), CURSOR_ERROR.to_owned()],
            "the fourth failure keeps the raw error visible"
        );
        fx.core.sessions.shutdown().await;
    }

    #[tokio::test]
    async fn auto_resume_leaves_non_transient_errors_alone() {
        let fx = fixture(
            vec![
                failing_turn("Authentication failed — sign in to Claude again."),
                completing_turn("unreachable"),
            ],
            Duration::from_millis(20),
        )
        .await;
        fx.core
            .sessions
            .dispatch("chat", HarnessId::Cursor, request(), None)
            .await
            .unwrap();
        wait_until("the chat to error out", || {
            fx.core
                .sessions
                .session_status("chat")
                .is_some_and(|s| s.status == SessionStatus::Errored)
        })
        .await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(fx.runs.load(Ordering::SeqCst), 1);
        assert!(!fx.core.sessions.inner.auto_resume_pending("chat"));
        fx.core.sessions.shutdown().await;
    }

    #[tokio::test]
    async fn auto_resume_budget_resets_after_a_completed_turn() {
        let fx = fixture(
            vec![
                failing_turn(CURSOR_ERROR),
                failing_turn(CURSOR_ERROR),
                failing_turn(CURSOR_ERROR),
                completing_turn("first reply"),
                // A fresh budget for the user's next message.
                failing_turn(CURSOR_ERROR),
                completing_turn("second reply"),
            ],
            Duration::from_millis(20),
        )
        .await;
        fx.core
            .sessions
            .dispatch("chat", HarnessId::Cursor, request(), None)
            .await
            .unwrap();
        wait_until("the first reply", || {
            fx.runs.load(Ordering::SeqCst) == 4
                && fx
                    .core
                    .sessions
                    .session_status("chat")
                    .is_some_and(|s| s.status == SessionStatus::Idle)
        })
        .await;
        fx.core
            .sessions
            .dispatch("chat", HarnessId::Cursor, request(), None)
            .await
            .unwrap();
        wait_until("the second reply", || {
            fx.runs.load(Ordering::SeqCst) == 6
                && fx
                    .core
                    .sessions
                    .session_status("chat")
                    .is_some_and(|s| s.status == SessionStatus::Idle)
        })
        .await;
        let row = fx.core.sessions.session_status("chat").unwrap();
        assert_eq!(
            row.last_turn_outcome.map(|o| o.status),
            Some(DoneStatus::Completed)
        );
        fx.core.sessions.shutdown().await;
    }
}

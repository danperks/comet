//! An agent session that came up without Zeron's tools is restarted.
//!
//! A coordinator ran for twenty minutes with every Zeron tool call failing
//! "namespace not found" (chat 26c4d1a7, 2026-11-17). Its agent had opened
//! the session without Zeron's MCP server: cursor-agent gives a stdio server
//! 60s to answer `initialize`, the sandboxed launch of `zeron mcp` took
//! longer on a loaded machine (52s measured from the sandbox starting to the
//! server's first instruction, at load 30), and the agent dropped the server
//! for the life of the session while `session/new` still succeeded. Turns
//! completed, so nothing on the engine's side of the agent showed it.
//!
//! So the server says when its agent has connected, and the engine waits to
//! hear it. Each run's server carries the run's id
//! ([`McpServer::RUN_ENV`]; on the run's grant when the engine serves the
//! tools itself, [`zeron_mcp::http::Grant::expect_connected`]) and sends it
//! back once the agent finishes the MCP handshake (`McpConnected`). A
//! session not heard from within the window after it opened is replaced
//! before its next turn, resuming the same provider session. If the
//! replacement is not heard from either, the transcript says so and the
//! session is left alone: one restart, never a loop.
//!
//! A turn already running is not cut to restart: the agent is working, only
//! without these tools, and a restore under the load that causes this can
//! itself time out. The restart waits for the turn's end, like every other
//! replacement of a parked session.
//!
//! Only harnesses that start a run's servers with the session are checked
//! ([`Harness::connects_mcp_at_start`]).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use zeron_harness::Harness;
use zeron_proto::{HarnessId, McpServer};

use super::{Inner, SessionsEngine, lock};

/// How long after its session opens an agent has to connect to the server.
/// cursor-agent connects before `session/new` answers and gives up at 60s,
/// so this is slack for the report to arrive and for agents that connect
/// just after.
const DEFAULT_WINDOW: Duration = Duration::from_secs(90);

/// Overrides the window, in milliseconds; 0 turns the check off.
const WINDOW_ENV: &str = "ZERON_MCP_HEALTH_MS";

/// What the transcript says once a restart has not helped.
pub(crate) const NOTICE: &str = "This agent session started without Zeron's tools, and restarting it did not bring them back. Until a new session connects, the agent can't reach other chats or anything else Zeron provides.";

/// Per-chat record of the session expected to connect.
#[derive(Default)]
pub(super) struct McpHealth {
    sessions: Mutex<HashMap<String, Expected>>,
    /// The window tests set in place of the default (`Some(None)`: off).
    window: Mutex<Option<Option<Duration>>>,
}

struct Expected {
    run_id: String,
    link: Link,
    /// This run replaced one that never connected: it is the one restart.
    retry: bool,
    /// The next message replaces this run for never connecting.
    replacing: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Link {
    /// Not heard from yet, inside the window.
    Pending,
    Connected,
    /// The window passed without a word.
    Missing,
}

/// What a run does once its window has passed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Overdue {
    /// The server reported in (or the check moved on to a later run).
    Connected,
    /// Never connected: the session is replaced before its next turn.
    Restart,
    /// The replacement never connected either: say so, restart no more.
    GaveUp,
}

impl McpHealth {
    fn window(&self) -> Option<Duration> {
        if let Some(set) = *lock(&self.window) {
            return set;
        }
        match std::env::var(WINDOW_ENV)
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
        {
            Some(0) => None,
            Some(ms) => Some(Duration::from_millis(ms)),
            None => Some(DEFAULT_WINDOW),
        }
    }

    /// A run's session is about to open with Zeron's server on it.
    fn expect(&self, chat_id: &str, run_id: &str) {
        let mut sessions = lock(&self.sessions);
        let retry = sessions.get(chat_id).is_some_and(|prior| prior.replacing);
        sessions.insert(
            chat_id.to_owned(),
            Expected {
                run_id: run_id.to_owned(),
                link: Link::Pending,
                retry,
                replacing: false,
            },
        );
    }

    /// The chat's run carries no server to hear from.
    fn forget(&self, chat_id: &str) {
        lock(&self.sessions).remove(chat_id);
    }

    /// The server launched for `run_id` reported in. `None`: not the chat's
    /// current run. Otherwise what the run was taken for until now.
    fn connected(&self, chat_id: &str, run_id: &str) -> Option<Link> {
        let mut sessions = lock(&self.sessions);
        let expected = sessions
            .get_mut(chat_id)
            .filter(|expected| expected.run_id == run_id)?;
        expected.replacing = false;
        Some(std::mem::replace(&mut expected.link, Link::Connected))
    }

    /// The window after `run_id`'s session opened has passed.
    fn overdue(&self, chat_id: &str, run_id: &str) -> Overdue {
        let mut sessions = lock(&self.sessions);
        let Some(expected) = sessions
            .get_mut(chat_id)
            .filter(|expected| expected.run_id == run_id)
        else {
            return Overdue::Connected;
        };
        if expected.link == Link::Connected {
            return Overdue::Connected;
        }
        expected.link = Link::Missing;
        if expected.retry {
            Overdue::GaveUp
        } else {
            Overdue::Restart
        }
    }

    /// Whether `run_id`, parked, is to be replaced for never connecting.
    /// Claimed once: the run that replaces it is the retry.
    fn claim_restart(&self, chat_id: &str, run_id: &str) -> bool {
        let mut sessions = lock(&self.sessions);
        let Some(expected) = sessions.get_mut(chat_id).filter(|expected| {
            expected.run_id == run_id && expected.link == Link::Missing && !expected.retry
        }) else {
            return false;
        };
        expected.replacing = true;
        true
    }
}

impl Inner {
    /// Before a run's session opens: put the run's id on Zeron's server
    /// (`mcp`, as the engine built it; and on `grant`, the run's token for
    /// the tools the engine serves itself, where no process reads `mcp`'s
    /// environment) and expect to hear it back. `Some` is how long the
    /// session has once it opens; `None`, nothing is expected of this run.
    pub(super) fn expect_zeron_mcp(
        &self,
        chat_id: &str,
        run_id: &str,
        harness: &dyn Harness,
        mcp: Option<&mut McpServer>,
        grant: Option<&zeron_mcp::http::Grant>,
    ) -> Option<Duration> {
        let expected = mcp
            .filter(|_| harness.connects_mcp_at_start())
            .zip(self.mcp_health.window());
        let Some((mcp, window)) = expected else {
            self.mcp_health.forget(chat_id);
            return None;
        };
        mcp.env
            .insert(McpServer::RUN_ENV.to_owned(), run_id.to_owned());
        self.mcp_health.expect(chat_id, run_id);
        // After `expect`: an agent already on the grant (a runtime started
        // ahead of its run) is reported at once.
        if let Some(grant) = grant {
            grant.expect_connected(run_id);
        }
        Some(window)
    }

    /// The window after the run's session opened has passed. Logs what it
    /// found; `Some` is the notice the transcript gets once a restart has
    /// not helped.
    pub(super) fn zeron_mcp_overdue(
        &self,
        chat_id: &str,
        run_id: &str,
        harness: HarnessId,
        window: Duration,
    ) -> Option<&'static str> {
        match self.mcp_health.overdue(chat_id, run_id) {
            Overdue::Connected => None,
            Overdue::Restart => {
                tracing::warn!(
                    chat = %chat_id,
                    harness = %harness.as_str(),
                    waited_ms = window.as_millis() as u64,
                    "agent session came up without Zeron's MCP server; restarting it before its next turn"
                );
                None
            }
            Overdue::GaveUp => {
                tracing::error!(
                    chat = %chat_id,
                    harness = %harness.as_str(),
                    waited_ms = window.as_millis() as u64,
                    "agent session came up without Zeron's MCP server again after a restart; its turns run without Zeron's tools"
                );
                Some(NOTICE)
            }
        }
    }
}

impl SessionsEngine {
    /// Zeron's server for `run` (the id from [`McpServer::RUN_ENV`]) says its
    /// agent connected to it: the session has Zeron's tools.
    pub fn note_mcp_connected(&self, chat_id: &str, run: &str) {
        match self.inner.mcp_health.connected(chat_id, run) {
            Some(Link::Missing) => tracing::info!(
                chat = %chat_id,
                "agent session connected Zeron's MCP server late; no restart needed"
            ),
            Some(_) => tracing::debug!(chat = %chat_id, "agent session connected Zeron's MCP server"),
            None => tracing::debug!(chat = %chat_id, "MCP server of an earlier run reported in"),
        }
    }

    /// Whether a session parked between turns never connected Zeron's MCP
    /// server and is to be replaced for it, once. Same guards as
    /// [`Self::credential_changed`]: never mid-turn, never with background
    /// work on it.
    pub(super) fn zeron_mcp_missing(
        &self,
        chat_id: &str,
        harness_id: HarnessId,
        run_id: &str,
    ) -> bool {
        if self.turn_in_flight(chat_id)
            || self.holds_background_work(chat_id)
            || !self.inner.mcp_health.claim_restart(chat_id, run_id)
        {
            return false;
        }
        tracing::warn!(chat = %chat_id, harness = ?harness_id,
            "replacing the parked session that came up without Zeron's MCP server");
        true
    }

    /// Set how long a session has to connect (`None`: no check). Tests.
    #[doc(hidden)]
    pub fn set_mcp_health_window(&self, window: Option<Duration>) {
        *lock(&self.inner.mcp_health.window) = Some(window);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use futures::StreamExt;
    use zeron_doc::{MessagePart, MessageRole};
    use zeron_proto::{AgentEvent, DoneStatus, RunRequest, SessionStatus};

    use super::*;

    #[test]
    fn a_session_that_never_connects_is_restarted_once_then_given_up_on() {
        let health = McpHealth::default();
        health.expect("chat", "run-1");
        assert!(!health.claim_restart("chat", "run-1"), "still in its window");
        assert_eq!(health.overdue("chat", "run-1"), Overdue::Restart);
        assert!(health.claim_restart("chat", "run-1"));

        health.expect("chat", "run-2");
        assert_eq!(health.overdue("chat", "run-2"), Overdue::GaveUp);
        assert!(
            !health.claim_restart("chat", "run-2"),
            "the retry is not restarted again"
        );

        // A session that starts later, on its own, gets its own restart.
        health.expect("chat", "run-3");
        assert_eq!(health.overdue("chat", "run-3"), Overdue::Restart);
    }

    #[test]
    fn a_report_settles_the_run_it_names() {
        let health = McpHealth::default();
        health.expect("chat", "run-1");
        assert_eq!(health.connected("chat", "run-1"), Some(Link::Pending));
        assert_eq!(health.overdue("chat", "run-1"), Overdue::Connected);
        assert!(!health.claim_restart("chat", "run-1"));

        // An earlier run's server, or another chat's, settles nothing.
        health.expect("chat", "run-2");
        assert_eq!(health.connected("chat", "run-1"), None);
        assert_eq!(health.connected("elsewhere", "run-2"), None);
        assert_eq!(health.overdue("chat", "run-2"), Overdue::Restart);
        // Nor does a window that outlived its run.
        assert_eq!(health.overdue("chat", "run-1"), Overdue::Connected);
    }

    #[test]
    fn a_late_report_calls_the_restart_off() {
        let health = McpHealth::default();
        health.expect("chat", "run-1");
        assert_eq!(health.overdue("chat", "run-1"), Overdue::Restart);
        assert_eq!(health.connected("chat", "run-1"), Some(Link::Missing));
        assert!(!health.claim_restart("chat", "run-1"));

        // Even one that lands after the restart was claimed: the run that
        // follows is not a spent retry.
        health.expect("chat", "run-2");
        assert_eq!(health.overdue("chat", "run-2"), Overdue::Restart);
        assert!(health.claim_restart("chat", "run-2"));
        assert_eq!(health.connected("chat", "run-2"), Some(Link::Missing));
        health.expect("chat", "run-3");
        assert_eq!(health.overdue("chat", "run-3"), Overdue::Restart);
    }

    /// A persistent agent: every `run()` opens a session and answers its
    /// prompt, then each steered message in turn, until it is interrupted.
    /// It never launches the MCP server it is handed, so the test plays the
    /// server's part ([`SessionsEngine::note_mcp_connected`]) or leaves it
    /// silent.
    struct SessionHarness {
        runs: Arc<AtomicUsize>,
        requests: Arc<Mutex<Vec<RunRequest>>>,
        connects_mcp: bool,
        /// How long each turn works before it ends.
        turn_time: Duration,
    }

    fn done(status: DoneStatus) -> AgentEvent {
        AgentEvent::Done {
            status,
            result: None,
            error: None,
            session_id: Some("sess-1".into()),
        }
    }

    #[async_trait::async_trait]
    impl Harness for SessionHarness {
        fn id(&self) -> HarnessId {
            HarnessId::Cursor
        }
        fn display_name(&self) -> &str {
            "Scripted cursor"
        }
        fn supports_steering(&self) -> bool {
            true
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
        fn connects_mcp_at_start(&self) -> bool {
            self.connects_mcp
        }
        async fn models(&self) -> Result<Vec<zeron_proto::Model>, zeron_harness::HarnessError> {
            Ok(vec![])
        }
        async fn run(
            &self,
            request: RunRequest,
            controls: zeron_harness::RunControls,
        ) -> Result<
            futures::stream::BoxStream<'static, Result<AgentEvent, zeron_harness::HarnessError>>,
            zeron_harness::HarnessError,
        > {
            let run = self.runs.fetch_add(1, Ordering::SeqCst) + 1;
            lock(&self.requests).push(request);
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let turn_time = self.turn_time;
            let zeron_harness::RunControls {
                mut steering,
                interrupt,
                ..
            } = controls;
            tokio::spawn(async move {
                let reply = async |turn: usize| {
                    let _ = tx.send(AgentEvent::TextDelta {
                        text: format!("run {run} turn {turn}"),
                    });
                    tokio::time::sleep(turn_time).await;
                    let _ = tx.send(done(DoneStatus::Completed));
                };
                let _ = tx.send(AgentEvent::SessionStarted {
                    harness: HarnessId::Cursor,
                    model: "scripted".into(),
                    tools: vec![],
                    cwd: "/tmp".into(),
                    session_id: "sess-1".into(),
                    assistant_message_id: "a".into(),
                });
                reply(1).await;
                let mut turn = 1;
                loop {
                    tokio::select! {
                        // Stopped between turns: the agent just goes.
                        _ = interrupt.cancelled() => return,
                        steer = steering.recv() => {
                            if steer.is_none() {
                                return;
                            }
                            turn += 1;
                            let _ = tx.send(AgentEvent::Steered {
                                assistant_message_id: None,
                                next_assistant_message_id: None,
                            });
                            reply(turn).await;
                        }
                    }
                }
            });
            Ok(futures::stream::poll_fn(move |cx| rx.poll_recv(cx).map(|e| e.map(Ok))).boxed())
        }
    }

    struct Fixture {
        core: crate::EngineCore,
        runs: Arc<AtomicUsize>,
        requests: Arc<Mutex<Vec<RunRequest>>>,
        _temp: tempfile::TempDir,
    }

    const WINDOW: Duration = Duration::from_millis(150);

    fn fixture(connects_mcp: bool) -> Fixture {
        fixture_with(connects_mcp, Duration::ZERO)
    }

    fn fixture_with(connects_mcp: bool, turn_time: Duration) -> Fixture {
        let runs = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let temp = tempfile::tempdir().unwrap();
        let registry = crate::HarnessRegistry::new();
        registry.register(Arc::new(SessionHarness {
            runs: runs.clone(),
            requests: requests.clone(),
            connects_mcp,
            turn_time,
        }));
        let core = crate::EngineCore::assemble_with_profile(
            crate::EngineProfile::local(temp.path()).unwrap(),
            Arc::new(registry),
            HarnessId::Cursor,
            None,
        )
        .unwrap();
        // A served IPC port is what puts Zeron's server on a run.
        core.sessions.set_ipc_port(4242);
        core.sessions.set_mcp_health_window(Some(WINDOW));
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

    impl Fixture {
        /// Send a message and wait for the turn it starts to complete.
        async fn turn(&self) {
            let before = self.replies().len();
            self.core
                .sessions
                .dispatch("chat", HarnessId::Cursor, request(), None)
                .await
                .unwrap();
            wait_until("the turn to complete", || {
                self.replies().len() > before
                    && self
                        .core
                        .sessions
                        .session_status("chat")
                        .is_some_and(|s| s.status == SessionStatus::Idle)
            })
            .await;
        }

        /// What the agent's side of the transcript holds, in order.
        fn parts(&self) -> Vec<MessagePart> {
            self.core
                .doc_host
                .open("chat")
                .unwrap()
                .doc()
                .read_entries()
                .unwrap()
                .into_iter()
                .filter(|entry| entry.role == MessageRole::Assistant)
                .flat_map(|entry| entry.parts)
                .collect()
        }

        /// The agent's replies so far: which run answered which turn.
        fn replies(&self) -> Vec<String> {
            self.parts()
                .into_iter()
                .filter_map(|part| match part {
                    MessagePart::Text { text, .. } => Some(text),
                    _ => None,
                })
                .collect()
        }

        fn notices(&self) -> Vec<String> {
            self.parts()
                .into_iter()
                .filter_map(|part| match part {
                    MessagePart::Error { message, .. } => Some(message),
                    _ => None,
                })
                .collect()
        }

        /// The run id the engine put on the server of the `n`th run.
        fn run_token(&self, n: usize) -> String {
            let requests = lock(&self.requests);
            let mcp = requests[n].mcp.as_ref().expect("Zeron's server is on the run");
            mcp.env
                .get(McpServer::RUN_ENV)
                .expect("the server carries its run")
                .clone()
        }

        /// The server of the `n`th run reports in, as `zeron mcp` does.
        fn connect(&self, n: usize) {
            self.core
                .sessions
                .note_mcp_connected("chat", &self.run_token(n));
        }

        async fn past_the_window(&self) {
            tokio::time::sleep(WINDOW * 3).await;
        }
    }

    #[tokio::test]
    async fn a_session_that_connects_keeps_running() {
        let fx = fixture(true);
        fx.turn().await;
        fx.connect(0);
        fx.past_the_window().await;
        fx.turn().await;

        assert_eq!(fx.runs.load(Ordering::SeqCst), 1, "the session stays");
        assert_eq!(fx.replies(), ["run 1 turn 1", "run 1 turn 2"]);
        assert!(fx.notices().is_empty(), "{:?}", fx.notices());
        fx.core.sessions.shutdown().await;
    }

    /// The incident: the session opens, turns complete, and Zeron's server
    /// never connected. The next message goes to a new agent on the same
    /// provider session, and that one has the tools.
    #[tokio::test]
    async fn a_session_without_the_server_is_replaced_before_its_next_turn() {
        let fx = fixture(true);
        fx.turn().await;
        fx.past_the_window().await;
        assert_eq!(fx.runs.load(Ordering::SeqCst), 1, "no restart with no turn to run");

        fx.turn().await;
        assert_eq!(fx.runs.load(Ordering::SeqCst), 2, "the session was replaced");
        assert_eq!(fx.replies(), ["run 1 turn 1", "run 2 turn 1"]);
        assert_eq!(
            lock(&fx.requests)[1].resume.as_deref(),
            Some("sess-1"),
            "the replacement restores the same provider session"
        );
        assert_ne!(fx.run_token(0), fx.run_token(1), "each run has its own token");

        fx.connect(1);
        fx.past_the_window().await;
        fx.turn().await;
        assert_eq!(fx.runs.load(Ordering::SeqCst), 2, "the replacement stays");
        assert_eq!(fx.replies().last().unwrap(), "run 2 turn 2");
        assert!(fx.notices().is_empty(), "{:?}", fx.notices());
        fx.core.sessions.shutdown().await;
    }

    #[tokio::test]
    async fn a_replacement_without_the_server_either_says_so_and_is_kept() {
        let fx = fixture(true);
        fx.turn().await;
        fx.past_the_window().await;
        fx.turn().await;
        assert_eq!(fx.runs.load(Ordering::SeqCst), 2);
        assert!(fx.notices().is_empty(), "one restart comes before any notice");

        wait_until("the notice", || !fx.notices().is_empty()).await;
        assert_eq!(fx.notices(), [NOTICE]);

        fx.turn().await;
        assert_eq!(fx.runs.load(Ordering::SeqCst), 2, "one restart, not a loop");
        assert_eq!(fx.replies().last().unwrap(), "run 2 turn 2");
        assert_eq!(fx.notices(), [NOTICE], "said once per session");
        fx.core.sessions.shutdown().await;
    }

    /// A turn still running when the window passes is not cut: the restart
    /// waits for its end, and the notice lands in the reply being written.
    #[tokio::test]
    async fn a_running_turn_is_never_cut_to_restart() {
        let fx = fixture_with(true, WINDOW * 3);
        fx.turn().await;
        assert_eq!(fx.runs.load(Ordering::SeqCst), 1);
        assert_eq!(fx.replies(), ["run 1 turn 1"], "the turn ran to its end");

        fx.turn().await;
        assert_eq!(fx.runs.load(Ordering::SeqCst), 2, "replaced at the turn's end");
        let parts = fx.parts();
        let reply = parts
            .iter()
            .position(|part| matches!(part, MessagePart::Text { text, .. } if text == "run 2 turn 1"))
            .expect("the replacement's reply");
        assert!(
            matches!(parts.get(reply + 1), Some(MessagePart::Error { message, .. }) if message == NOTICE),
            "{parts:?}"
        );
        assert_eq!(fx.notices(), [NOTICE]);
        fx.core.sessions.shutdown().await;
    }

    /// A report that lands after the window still counts: the session has
    /// the tools, so there is nothing to restart.
    #[tokio::test]
    async fn a_session_that_connects_late_is_not_replaced() {
        let fx = fixture(true);
        fx.turn().await;
        fx.past_the_window().await;
        fx.connect(0);
        fx.turn().await;

        assert_eq!(fx.runs.load(Ordering::SeqCst), 1);
        assert_eq!(fx.replies(), ["run 1 turn 1", "run 1 turn 2"]);
        fx.core.sessions.shutdown().await;
    }

    /// A harness whose agent connects its servers some other time carries
    /// no token and is never restarted for staying quiet.
    #[tokio::test]
    async fn a_harness_that_does_not_connect_at_start_is_left_alone() {
        let fx = fixture(false);
        fx.turn().await;
        fx.past_the_window().await;
        fx.turn().await;

        assert_eq!(fx.runs.load(Ordering::SeqCst), 1);
        let requests = lock(&fx.requests);
        let mcp = requests[0].mcp.as_ref().expect("Zeron's server is on the run");
        assert!(!mcp.env.contains_key(McpServer::RUN_ENV));
        drop(requests);
        assert!(fx.notices().is_empty());
        fx.core.sessions.shutdown().await;
    }

    #[tokio::test]
    async fn the_check_can_be_turned_off() {
        let fx = fixture(true);
        fx.core.sessions.set_mcp_health_window(None);
        fx.turn().await;
        fx.past_the_window().await;
        fx.turn().await;

        assert_eq!(fx.runs.load(Ordering::SeqCst), 1);
        assert!(fx.notices().is_empty());
        fx.core.sessions.shutdown().await;
    }
}

//! A provider or model picked while a turn is running takes effect on the
//! next turn.
//!
//! The pick waits on the chat's registry row as `nextConfig`; `config`, and
//! with it the live run, stay what they were. The one place the pick applies
//! is here, as a user's fresh turn is about to dispatch: the row's config
//! becomes the pick and the dispatch runs it, so the usual provider-switch
//! seam and history handoff follow. Steers into the live turn never pass
//! this way, and a pick made between turns is written straight to `config`
//! by the client.

use zeron_proto::{HarnessId, RunRequest};

use super::DocHost;
use crate::sessions::SessionsEngine;

impl DocHost {
    /// The harness a user's fresh turn for `chat_id` runs on, after applying
    /// a pick parked for it. With no turn in flight and a `nextConfig` on the
    /// row, the row's config becomes that pick and `request` is rewritten to
    /// run it. While a turn is still in flight the pick stays pending: this
    /// request is about to be held for the turn's end or steered into it, on
    /// the live provider. Otherwise [`Self::harness_for_request`].
    pub(crate) fn next_turn_harness(
        &self,
        sessions: &SessionsEngine,
        chat_id: &str,
        request: &mut RunRequest,
    ) -> HarnessId {
        if !sessions.turn_in_flight(chat_id)
            && let Some(workspace) = self.workspace()
        {
            match workspace.apply_chat_next_config(chat_id) {
                Ok(Some(next)) => {
                    tracing::info!(
                        chat = %chat_id,
                        harness = next.harness.as_str(),
                        model = next.model.as_deref().unwrap_or("default"),
                        "next-turn config applied"
                    );
                    request.harness = Some(next.harness);
                    request.model = next.model;
                    request.reasoning = next.reasoning;
                    request.model_options = next.model_options;
                    request.sandbox = next.sandbox;
                    return next.harness;
                }
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!(chat = %chat_id, error = %err, "next-turn config apply failed");
                }
            }
        }
        self.harness_for_request(chat_id, request)
    }
}

#[cfg(test)]
mod tests {
    //! Run with `cargo test -p zeron-engine --lib provider`.

    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use async_trait::async_trait;
    use futures::{StreamExt, stream::BoxStream};
    use zeron_doc::{MessagePart, SessionCommandPayload};
    use zeron_harness::{Harness, HarnessError, RunControls};
    use zeron_proto::{
        AgentEvent, ChatConfig, DoneStatus, HarnessId, Model, ReasoningLevel, RunRequest,
        SandboxLevel, SteeringMode,
    };

    const CHAT: &str = "main";
    const CLAUDE: HarnessId = HarnessId::ClaudeCode;
    const CODEX: HarnessId = HarnessId::Codex;

    type Seen = Arc<Mutex<Vec<(HarnessId, RunRequest)>>>;

    /// A turn-boundary provider (reads prompts only between turns, so a send
    /// mid-turn is held for the turn's end) whose turn runs until the test
    /// ends it.
    struct Held {
        id: HarnessId,
        name: &'static str,
        seen: Seen,
        finish: tokio::sync::broadcast::Sender<()>,
    }

    #[async_trait]
    impl Harness for Held {
        fn id(&self) -> HarnessId {
            self.id
        }
        fn display_name(&self) -> &str {
            self.name
        }
        fn supports_steering(&self) -> bool {
            true
        }
        fn steering_mode(&self) -> SteeringMode {
            SteeringMode::TurnBoundary
        }
        fn reasoning_levels(&self) -> &[ReasoningLevel] {
            &[]
        }
        async fn models(&self) -> Result<Vec<Model>, HarnessError> {
            Ok(vec![])
        }
        async fn run(
            &self,
            request: RunRequest,
            _: RunControls,
        ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
            self.seen.lock().unwrap().push((self.id, request));
            let mut finish = self.finish.subscribe();
            let session = format!("{}-session", self.name.to_lowercase());
            let started = futures::stream::iter(vec![
                Ok(AgentEvent::SessionStarted {
                    harness: self.id,
                    model: "m".into(),
                    tools: vec![],
                    cwd: "/tmp".into(),
                    session_id: session.clone(),
                    assistant_message_id: format!("{}-a-{}", self.name, self.seen.lock().unwrap().len()),
                }),
                Ok(AgentEvent::TextDelta {
                    text: format!("{} answer", self.name),
                }),
            ]);
            let done = futures::stream::once(async move {
                let _ = finish.recv().await;
                Ok(AgentEvent::Done {
                    status: DoneStatus::Completed,
                    result: None,
                    error: None,
                    session_id: Some(session),
                })
            });
            Ok(started.chain(done).boxed())
        }
    }

    struct Rig {
        core: crate::EngineCore,
        seen: Seen,
        finish: tokio::sync::broadcast::Sender<()>,
        _dir: tempfile::TempDir,
    }

    fn config(harness: HarnessId, model: Option<&str>) -> ChatConfig {
        ChatConfig {
            harness,
            model: model.map(str::to_owned),
            reasoning: None,
            model_options: Default::default(),
            sandbox: SandboxLevel::WorkspaceWrite,
            access: Default::default(),
            plan: false,
        }
    }

    /// The request a client builds from the chat's current config.
    fn run_request(config: &ChatConfig, prompt: &str) -> RunRequest {
        RunRequest {
            mcp: None,
            prompt: prompt.into(),
            harness: Some(config.harness),
            model: config.model.clone(),
            reasoning: config.reasoning,
            model_options: config.model_options.clone(),
            cwd: "/tmp".into(),
            sandbox: config.sandbox,
            auto_approve: true,
            resume: None,
            attachments: vec![],
            worktree: None,
            env: Default::default(),
            access: Default::default(),
            extra_mcp: Vec::new(),
            zeron_mcp_only: false,
            plan: false,
            code_mode: false,
        }
    }

    async fn rig() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let seen: Seen = Arc::default();
        let (finish, _) = tokio::sync::broadcast::channel(16);
        let registry = crate::HarnessRegistry::new();
        for (id, name) in [(CLAUDE, "Claude"), (CODEX, "Codex")] {
            registry.register(Arc::new(Held {
                id,
                name,
                seen: seen.clone(),
                finish: finish.clone(),
            }));
        }
        let core =
            crate::EngineCore::assemble(dir.path(), Arc::new(registry), CLAUDE, None).unwrap();
        core.workspace
            .create_chat(
                CHAT,
                None,
                Some(&core.device_id),
                Some(config(CLAUDE, Some("sonnet"))),
                Some("/tmp".into()),
            )
            .unwrap();
        // Pre-titled: the auto-titler never runs a request of its own.
        core.workspace.rename_chat(CHAT, "Pre-titled").unwrap();
        Rig {
            core,
            seen,
            finish,
            _dir: dir,
        }
    }

    async fn wait_for(mut predicate: impl FnMut() -> bool, what: &str) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !predicate() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for {what}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    impl Rig {
        fn row(&self) -> zeron_proto::Chat {
            self.core.workspace.chat(CHAT).unwrap().unwrap()
        }

        fn current(&self) -> ChatConfig {
            self.row().config.unwrap()
        }

        fn runs(&self) -> Vec<(HarnessId, RunRequest)> {
            self.seen.lock().unwrap().clone()
        }

        /// Send `prompt` the way a client does: a Run command built from the
        /// chat's config as the client sees it.
        fn send(&self, prompt: &str, message_id: &str) {
            let request = run_request(&self.current(), prompt);
            self.core
                .doc_host
                .queue_command(
                    CHAT,
                    SessionCommandPayload::Run {
                        request,
                        message_id: message_id.into(),
                    },
                )
                .unwrap();
        }

        /// Start a turn and wait until it is running.
        async fn start_turn(&self, prompt: &str, message_id: &str) {
            let before = self.runs().len();
            self.send(prompt, message_id);
            wait_for(
                || self.runs().len() > before && self.core.sessions.turn_in_flight(CHAT),
                "the turn to start",
            )
            .await;
        }

        /// End the running turn and wait for the chat to settle (or for the
        /// next turn to start, when one is waiting).
        async fn finish_turn(&self) {
            let before = self.runs().len();
            let _ = self.finish.send(());
            wait_for(
                || !self.core.sessions.turn_in_flight(CHAT) || self.runs().len() > before,
                "the turn to end",
            )
            .await;
        }

        async fn wait_idle(&self) {
            wait_for(
                || !self.core.sessions.turn_in_flight(CHAT),
                "the chat to go idle",
            )
            .await;
        }

        /// What the phone writes for a mid-turn pick.
        fn pick_for_next_turn(&self, config: Option<ChatConfig>) {
            self.core
                .workspace
                .set_chat_next_config(CHAT, config.as_ref())
                .unwrap();
        }

        fn seams(&self) -> Vec<(String, String)> {
            self.core
                .doc_host
                .open(CHAT)
                .unwrap()
                .doc()
                .read_entries()
                .unwrap()
                .iter()
                .flat_map(|entry| entry.parts.clone())
                .filter_map(|part| match part {
                    MessagePart::Switch { from, to, .. } => Some((from, to)),
                    _ => None,
                })
                .collect()
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_provider_picked_mid_turn_waits_and_starts_the_queued_message_on_it() {
        let rig = rig().await;
        rig.start_turn("Remember PINEAPPLE", "u1").await;

        // The phone picks Codex while Claude is still working.
        rig.pick_for_next_turn(Some(config(CODEX, Some("gpt-5"))));
        assert_eq!(rig.current().harness, CLAUDE, "the live turn's config stands");
        assert_eq!(rig.row().next_config.unwrap().harness, CODEX);
        assert_eq!(rig.core.sessions.live_harness(CHAT), Some(CLAUDE));

        // A message typed meanwhile waits in the queue for the turn's end.
        rig.core
            .doc_host
            .queue_message(CHAT, "What fruit did I mention?", Vec::new())
            .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(rig.runs().len(), 1, "the running turn is left alone");
        assert_eq!(rig.core.sessions.live_harness(CHAT), Some(CLAUDE));

        // The turn ends on Claude; the queued message starts on Codex, with
        // the handoff, and the pick becomes the chat's config.
        rig.finish_turn().await;
        wait_for(|| rig.runs().len() == 2, "the queued message to dispatch").await;
        let (harness, request) = rig.runs()[1].clone();
        assert_eq!(harness, CODEX);
        assert_eq!(request.model.as_deref(), Some("gpt-5"));
        assert_eq!(request.resume, None, "Claude's session never reaches Codex");
        for needle in ["PINEAPPLE", "Claude answer", "taking over", "What fruit did I mention?"] {
            assert!(request.prompt.contains(needle), "missing {needle:?}: {}", request.prompt);
        }
        assert_eq!(rig.seams(), vec![("Claude".to_string(), "Codex".to_string())]);
        assert_eq!(rig.current(), config(CODEX, Some("gpt-5")));
        assert_eq!(rig.row().next_config, None);

        let _ = rig.finish.send(());
        rig.core.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn re_picking_the_running_provider_cancels_the_pending_switch() {
        let rig = rig().await;
        rig.start_turn("hello", "u1").await;
        rig.pick_for_next_turn(Some(config(CODEX, None)));
        assert!(rig.row().next_config.is_some());
        // Back to Claude as it is: nothing pending any more.
        rig.pick_for_next_turn(None);
        assert_eq!(rig.row().next_config, None);

        rig.finish_turn().await;
        rig.wait_idle().await;
        rig.send("and again", "u2");
        wait_for(|| rig.runs().len() == 2, "the next turn to start").await;
        assert_eq!(rig.runs()[1].0, CLAUDE);
        assert_eq!(rig.runs()[1].1.resume.as_deref(), Some("claude-session"));
        assert!(rig.seams().is_empty());
        assert_eq!(rig.current(), config(CLAUDE, Some("sonnet")));

        let _ = rig.finish.send(());
        rig.core.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_send_after_the_turn_runs_on_the_provider_picked_during_it() {
        let rig = rig().await;
        rig.start_turn("Remember PINEAPPLE", "u1").await;
        rig.pick_for_next_turn(Some(config(CODEX, None)));
        rig.finish_turn().await;
        rig.wait_idle().await;
        assert_eq!(rig.current().harness, CLAUDE, "nothing applies until a turn starts");

        // The client still builds its request from the chat's config (Claude):
        // the host switches it as the turn starts.
        rig.send("What fruit?", "u2");
        wait_for(|| rig.runs().len() == 2, "the next turn to start").await;
        let (harness, request) = rig.runs()[1].clone();
        assert_eq!(harness, CODEX);
        assert_eq!(request.harness, Some(CODEX));
        assert!(request.prompt.contains("PINEAPPLE"), "{}", request.prompt);
        assert_eq!(rig.current(), config(CODEX, None));
        assert_eq!(rig.row().next_config, None);
        assert_eq!(rig.seams().len(), 1);

        let _ = rig.finish.send(());
        rig.core.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_send_held_for_the_turn_end_starts_on_the_provider_picked_meanwhile() {
        let rig = rig().await;
        rig.start_turn("Remember PINEAPPLE", "u1").await;
        // A Run from a client that missed the turn starting: held, not steered
        // (a turn-boundary agent reads nothing mid-turn).
        rig.send("What fruit?", "u2");
        wait_for(
            || {
                rig.core
                    .doc_host
                    .open(CHAT)
                    .unwrap()
                    .doc()
                    .read_queue()
                    .unwrap()
                    .len()
                    == 1
            },
            "the send to be held",
        )
        .await;
        rig.pick_for_next_turn(Some(config(CODEX, None)));
        assert_eq!(rig.runs().len(), 1);

        rig.finish_turn().await;
        wait_for(|| rig.runs().len() == 2, "the held send to dispatch").await;
        assert_eq!(rig.runs()[1].0, CODEX);
        assert!(rig.runs()[1].1.prompt.ends_with("What fruit?"), "{}", rig.runs()[1].1.prompt);
        assert_eq!(rig.current().harness, CODEX);

        let _ = rig.finish.send(());
        rig.core.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_model_picked_mid_turn_on_the_same_provider_applies_next_turn_too() {
        let rig = rig().await;
        rig.start_turn("hello", "u1").await;
        rig.pick_for_next_turn(Some(config(CLAUDE, Some("opus"))));
        assert_eq!(rig.current().model.as_deref(), Some("sonnet"));

        rig.finish_turn().await;
        rig.wait_idle().await;
        rig.send("more", "u2");
        wait_for(|| rig.runs().len() == 2, "the next turn to start").await;
        assert_eq!(rig.runs()[1].0, CLAUDE);
        assert_eq!(rig.runs()[1].1.model.as_deref(), Some("opus"));
        assert_eq!(rig.runs()[1].1.resume.as_deref(), Some("claude-session"));
        assert!(rig.seams().is_empty(), "same provider: no seam");
        assert_eq!(rig.current(), config(CLAUDE, Some("opus")));

        let _ = rig.finish.send(());
        rig.core.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_pick_between_turns_replaces_the_pending_provider() {
        let rig = rig().await;
        rig.start_turn("hello", "u1").await;
        rig.pick_for_next_turn(Some(config(CODEX, None)));
        rig.finish_turn().await;
        rig.wait_idle().await;

        // The desktop picks a model between turns: the newest pick is the one
        // that counts, so the parked one goes.
        let client = zeron_rpc::memory_client(rig.core.rpc_service());
        client
            .call(
                zeron_rpc::methods::MUTATE,
                serde_json::json!({
                    "op": "setChatConfig",
                    "chatId": CHAT,
                    "config": config(CLAUDE, Some("haiku")),
                }),
            )
            .await
            .unwrap();
        assert_eq!(rig.current(), config(CLAUDE, Some("haiku")));
        assert_eq!(rig.row().next_config, None);

        rig.send("more", "u2");
        wait_for(|| rig.runs().len() == 2, "the next turn to start").await;
        assert_eq!(rig.runs()[1].0, CLAUDE);
        assert_eq!(rig.runs()[1].1.model.as_deref(), Some("haiku"));

        let _ = rig.finish.send(());
        rig.core.shutdown().await;
    }
}

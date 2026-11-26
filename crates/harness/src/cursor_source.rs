//! Where Cursor chats run: upstream's pinned `@cursor/sdk` shim, or the
//! `cursor-agent` CLI over ACP. The device's choice applies to new chats; a
//! resumed chat goes back to the source that holds its conversation, told
//! apart by the session id (the SDK's are `agent-<uuid>`, the CLI's bare
//! uuids), so switching never strands a chat.
//!
//! The choice is a per-device engine preference; `ZERON_CURSOR_SOURCE=sdk|cli`
//! overrides it.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures::stream::BoxStream;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use zeron_proto::{
    AccessMode, AgentEvent, HarnessId, Model, ReasoningLevel, RunRequest, SlashCommand,
    SteeringMode,
};

use crate::{
    AcpHarness, CursorHarness, Harness, HarnessError, ModelCatalog, ModelContext, RunControls,
    SteerMessage,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CursorSource {
    Sdk,
    #[default]
    Cli,
}

impl CursorSource {
    pub const ALL: [Self; 2] = [Self::Sdk, Self::Cli];

    pub fn label(self) -> &'static str {
        match self {
            Self::Sdk => "Cursor SDK",
            Self::Cli => "cursor-agent CLI",
        }
    }

    fn from_env() -> Option<Self> {
        match std::env::var("ZERON_CURSOR_SOURCE").ok()?.trim() {
            "sdk" => Some(Self::Sdk),
            "cli" => Some(Self::Cli),
            _ => None,
        }
    }

    /// The source holding a resumed conversation.
    fn of_session(id: &str) -> Self {
        if id.starts_with("agent-") {
            Self::Sdk
        } else {
            Self::Cli
        }
    }
}

static SOURCE: AtomicU8 = AtomicU8::new(CursorSource::Cli as u8);

/// The source new Cursor chats start on.
pub fn source() -> CursorSource {
    effective(match SOURCE.load(Ordering::Relaxed) {
        x if x == CursorSource::Sdk as u8 => CursorSource::Sdk,
        _ => CursorSource::Cli,
    })
}

/// A saved preference after the environment override.
pub fn effective(saved: CursorSource) -> CursorSource {
    forced().unwrap_or(saved)
}

/// The source `ZERON_CURSOR_SOURCE` holds this device to, when it names one:
/// the saved preference then changes nothing until it is unset.
pub fn forced() -> Option<CursorSource> {
    CursorSource::from_env()
}

pub fn set_source(source: CursorSource) {
    SOURCE.store(source as u8, Ordering::Relaxed);
}

/// A model id without Cursor's bracketed variant suffix.
fn base_id(id: &str) -> &str {
    id.split_once('[').map_or(id, |(base, _)| base)
}

/// The CLI's advertised id for a saved model: SDK ids are bare, the CLI
/// selects by its full variant id.
fn cli_model_id(requested: &str, advertised: &[Model]) -> String {
    if advertised.iter().any(|m| m.id == requested) {
        return requested.to_owned();
    }
    let base = base_id(requested);
    advertised
        .iter()
        .find(|m| base_id(&m.id) == base)
        .map_or_else(|| requested.to_owned(), |m| m.id.clone())
}

/// A run's model and parameters as the CLI selects them. Its parameterized
/// picker lists bare ids: a saved variant id runs as its base model with the
/// parameters it names, unless the run chose its own
/// ([`crate::acp::cursor_agent::fold_variant_id`]), and every parameter
/// still unset takes the catalog default, the value the picker shows — not
/// whatever the CLI last saved for that model. Unset reasoning is the
/// CLI's own. A CLI listing variant ids selects by its full variant id.
fn cli_request(request: &mut RunRequest, advertised: &[Model]) {
    let Some(requested) = request.model.clone() else {
        return;
    };
    let listed = |id: &str| advertised.iter().any(|m| m.id == id);
    if !listed(&requested) {
        crate::acp::cursor_agent::fold_variant_id(request, listed);
        if request.model.as_deref() == Some(requested.as_str()) {
            request.model = Some(cli_model_id(&requested, advertised));
        }
    }
    let Some(model) = advertised
        .iter()
        .find(|m| Some(m.id.as_str()) == request.model.as_deref())
    else {
        return;
    };
    for option in &model.options {
        request
            .model_options
            .entry(option.id.clone())
            .or_insert_with(|| serde_json::Value::String(option.default_choice.clone()));
    }
}

/// A request as `target` takes it: the SDK's model ids are bare; the CLI's
/// are its picker's, with the picker's defaults ([`cli_request`]).
async fn translate(target: CursorSource, cli: &AcpHarness, request: &mut RunRequest) {
    match target {
        CursorSource::Sdk => {
            if let Some(model) = request.model.as_mut() {
                *model = base_id(model).to_owned();
            }
        }
        CursorSource::Cli if request.model.is_some() => {
            if let Ok(models) = cli.models_for_run().await {
                cli_request(request, &models);
            }
        }
        CursorSource::Cli => {}
    }
}

/// A run's steering mailbox as `target` reads it. A message that brings a
/// new configuration ([`SteerMessage::config`], for a runtime that
/// [`Harness::reconfigures_in_place`]) is the engine's own request, which
/// never went through [`translate`] as a run's does: it does here, in order,
/// one message at a time. Closed from either end, the other end closes.
fn steers(
    target: CursorSource,
    cli: Arc<AcpHarness>,
    mut steering: mpsc::Receiver<SteerMessage>,
) -> mpsc::Receiver<SteerMessage> {
    let (tx, rx) = mpsc::channel(1);
    tokio::spawn(async move {
        loop {
            let message = tokio::select! {
                _ = tx.closed() => break,
                message = steering.recv() => message,
            };
            let Some(mut message) = message else {
                break;
            };
            if let Some(config) = message.config.as_deref_mut() {
                translate(target, &cli, config).await;
            }
            if tx.send(message).await.is_err() {
                break;
            }
        }
    });
    rx
}

pub struct CursorSourceHarness {
    sdk: CursorHarness,
    cli: Arc<AcpHarness>,
    /// The source new chats start on, when it is not the device's
    /// ([`Self::on`]).
    held: Option<CursorSource>,
}

impl Default for CursorSourceHarness {
    fn default() -> Self {
        Self::new()
    }
}

impl CursorSourceHarness {
    pub fn new() -> Self {
        Self {
            sdk: CursorHarness::new(),
            cli: Arc::new(AcpHarness::cursor_agent()),
            held: None,
        }
    }

    /// A harness whose new chats start on `source` whatever the device
    /// chose: what each source answers, without the process-wide choice.
    pub fn on(source: CursorSource) -> Self {
        Self {
            held: Some(source),
            ..Self::new()
        }
    }

    /// The source new chats start on.
    fn chosen(&self) -> CursorSource {
        self.held.unwrap_or_else(source)
    }

    fn configured(&self) -> &dyn Harness {
        self.of(self.chosen())
    }

    fn of(&self, source: CursorSource) -> &dyn Harness {
        match source {
            CursorSource::Sdk => &self.sdk,
            CursorSource::Cli => self.cli.as_ref(),
        }
    }

    /// The source a run of `request` lands on.
    fn target(&self, request: &RunRequest) -> CursorSource {
        request
            .resume
            .as_deref()
            .map_or_else(|| self.chosen(), CursorSource::of_session)
    }

    /// The source a live runtime is on, by the session it resumed (`live`)
    /// or the one `next` would; `None` for a chat that started fresh, whose
    /// requests name no session (the engine keeps it) and whose source may
    /// not be the one chosen now.
    fn live_source(live: &RunRequest, next: &RunRequest) -> Option<CursorSource> {
        live.resume
            .as_deref()
            .or(next.resume.as_deref())
            .map(CursorSource::of_session)
    }

    /// Route a run, its request and its steers translated for the source.
    async fn route(
        &self,
        request: RunRequest,
        controls: RunControls,
    ) -> (&dyn Harness, RunRequest, RunControls) {
        let target = self.target(&request);
        self.route_to(target, request, controls).await
    }

    async fn route_to(
        &self,
        target: CursorSource,
        mut request: RunRequest,
        mut controls: RunControls,
    ) -> (&dyn Harness, RunRequest, RunControls) {
        translate(target, &self.cli, &mut request).await;
        controls.steering = steers(target, self.cli.clone(), controls.steering);
        (self.of(target), request, controls)
    }
}

/// Every method is a source's own answer, never the trait's default: what a
/// run of a request does goes to the source that run lands on
/// ([`CursorSourceHarness::target`]), and what is asked with no request
/// (the catalog's capabilities, the pickers' lists) to the source new chats
/// start on. Only the identity, `installed` (either source will do) and
/// `run_title` (the SDK's) are the pair's own. A method the trait gains is
/// forwarded here before it lints clean.
#[deny(clippy::missing_trait_methods)]
#[async_trait]
impl Harness for CursorSourceHarness {
    fn id(&self) -> HarnessId {
        HarnessId::Cursor
    }
    fn display_name(&self) -> &str {
        "Cursor"
    }
    fn supports_steering(&self) -> bool {
        self.configured().supports_steering()
    }
    /// The SDK takes a steer at its next step; the CLI holds it to the end
    /// of the turn.
    fn steering_mode(&self) -> SteeringMode {
        self.configured().steering_mode()
    }
    fn reasoning_levels(&self) -> &[ReasoningLevel] {
        self.configured().reasoning_levels()
    }
    fn installed(&self) -> bool {
        self.sdk.installed() || self.cli.installed()
    }
    fn executable_path(&self) -> Option<std::path::PathBuf> {
        self.configured().executable_path()
    }
    fn deterministic_turn_end(&self) -> bool {
        self.configured().deterministic_turn_end()
    }
    fn authoritative_prompt_end(&self) -> bool {
        self.configured().authoritative_prompt_end()
    }
    fn wakes_on_background(&self) -> bool {
        self.configured().wakes_on_background()
    }
    /// The SDK's MCP client cuts a call short; the CLI's does not.
    fn mcp_call_limit(&self) -> Option<Duration> {
        self.configured().mcp_call_limit()
    }
    /// The CLI starts a run's servers with its session, and can come up
    /// without one; the SDK does not.
    fn connects_mcp_at_start(&self) -> bool {
        self.configured().connects_mcp_at_start()
    }
    fn stops_when_idle(&self) -> bool {
        self.configured().stops_when_idle()
    }
    fn configured_mcp_servers(&self, request: &RunRequest) -> Vec<crate::process::KnownServer> {
        self.of(self.target(request)).configured_mcp_servers(request)
    }
    fn stops_turn_in_place(&self) -> bool {
        self.configured().stops_turn_in_place()
    }
    fn steer_stops_tool(&self) -> bool {
        self.configured().steer_stops_tool()
    }
    /// The live runtime's own source when a session names it
    /// ([`Self::live_source`]); else both must agree, so a runtime is
    /// replaced rather than left with a change its source can't take.
    fn reconfigures_in_place(&self, live: &RunRequest, next: &RunRequest) -> bool {
        match Self::live_source(live, next) {
            Some(source) => self.of(source).reconfigures_in_place(live, next),
            None => {
                self.sdk.reconfigures_in_place(live, next)
                    && self.cli.reconfigures_in_place(live, next)
            }
        }
    }
    fn same_runtime(&self, live: &RunRequest, next: &RunRequest) -> bool {
        match Self::live_source(live, next) {
            Some(source) => self.of(source).same_runtime(live, next),
            None => self.sdk.same_runtime(live, next) && self.cli.same_runtime(live, next),
        }
    }
    /// The SDK runs in full access alone; the CLI asks before commands.
    fn access_modes(&self) -> &[AccessMode] {
        self.configured().access_modes()
    }
    /// The CLI has a plan mode; the SDK has none.
    fn supports_plan(&self) -> bool {
        self.configured().supports_plan()
    }
    async fn models(&self) -> Result<Vec<Model>, HarnessError> {
        self.configured().models().await
    }
    fn model_context(&self) -> Result<Option<ModelContext>, HarnessError> {
        self.configured().model_context()
    }
    fn fallback_models(&self) -> Vec<Model> {
        self.configured().fallback_models()
    }
    async fn model_catalog(&self, force: bool) -> Result<ModelCatalog, HarnessError> {
        self.configured().model_catalog(force).await
    }
    async fn commands(&self) -> Result<Vec<SlashCommand>, HarnessError> {
        self.configured().commands().await
    }
    async fn commands_for(&self, cwd: &Path) -> Result<Vec<SlashCommand>, HarnessError> {
        self.configured().commands_for(cwd).await
    }
    async fn skills(
        &self,
        cwd: &Path,
    ) -> Result<Option<Vec<zeron_proto::invocation::Skill>>, HarnessError> {
        self.configured().skills(cwd).await
    }
    /// `cursor-agent acp` names its own sessions; the SDK path does not.
    fn emits_titles(&self, request: &RunRequest) -> bool {
        self.of(self.target(request)).emits_titles(request)
    }
    /// Always the SDK: it is the only Cursor driver with a tool-free title
    /// mode, and a title run never resumes a conversation.
    async fn run_title(
        &self,
        mut request: RunRequest,
        controls: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        translate(CursorSource::Sdk, &self.cli, &mut request).await;
        self.sdk.run_title(request, controls).await
    }
    /// The CLI's process starts before a new chat's first message; the SDK
    /// has no warm start.
    fn prewarms(&self) -> bool {
        self.configured().prewarms()
    }
    async fn prewarm(&self, key: &str, request: RunRequest) -> Result<(), HarnessError> {
        self.of(self.target(&request)).prewarm(key, request).await
    }
    /// A runtime parked under `key` is its own source's: a run that lands
    /// on the other (the choice changed since) ends it.
    async fn run_warm(
        &self,
        key: &str,
        request: RunRequest,
        controls: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        let target = self.target(&request);
        for source in CursorSource::ALL {
            if source != target {
                self.of(source).discard_warm(key).await;
            }
        }
        let (harness, request, controls) = self.route_to(target, request, controls).await;
        harness.run_warm(key, request, controls).await
    }
    async fn discard_warm(&self, key: &str) {
        for source in CursorSource::ALL {
            self.of(source).discard_warm(key).await;
        }
    }
    async fn start_idle(
        &self,
        request: RunRequest,
        controls: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        let (harness, request, controls) = self.route(request, controls).await;
        harness.start_idle(request, controls).await
    }
    async fn run(
        &self,
        request: RunRequest,
        controls: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        let (harness, request, controls) = self.route(request, controls).await;
        harness.run(request, controls).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_chats_default_to_the_cli() {
        assert_eq!(CursorSource::default(), CursorSource::Cli);
        assert_eq!(
            serde_json::from_str::<CursorSource>("\"cli\"").unwrap(),
            CursorSource::Cli
        );
        assert_eq!(
            serde_json::from_str::<CursorSource>("\"sdk\"").unwrap(),
            CursorSource::Sdk
        );
    }

    #[test]
    fn sessions_resume_on_the_source_that_made_them() {
        assert_eq!(
            CursorSource::of_session("agent-18990d21-31ee-4e10-8280-69b0371e1e48"),
            CursorSource::Sdk
        );
        assert_eq!(
            CursorSource::of_session("6112710f-3399-42c0-a355-3170f93805db"),
            CursorSource::Cli
        );
    }

    #[test]
    fn bare_ids_select_the_cli_variant() {
        let advertised = vec![
            Model {
                id: "claude-opus-5[thinking=true,context=300k]".into(),
                label: "Opus 5".into(),
                description: None,
                provider: None,
                reasoning_levels: Vec::new(),
                options: Vec::new(),
                default: false,
            },
            Model {
                id: "claude-opus-5-5[context=300k,effort=medium]".into(),
                label: "Opus 5.5".into(),
                description: None,
                provider: None,
                reasoning_levels: Vec::new(),
                options: Vec::new(),
                default: false,
            },
        ];
        assert_eq!(
            cli_model_id("claude-opus-5-5", &advertised),
            "claude-opus-5-5[context=300k,effort=medium]"
        );
        assert_eq!(
            cli_model_id("claude-opus-5[thinking=false]", &advertised),
            "claude-opus-5[thinking=true,context=300k]"
        );
        assert_eq!(cli_model_id("gpt-5.6-sol", &advertised), "gpt-5.6-sol");
        assert_eq!(base_id("claude-opus-5-5[context=300k]"), "claude-opus-5-5");
    }

    fn run_of(model: &str) -> RunRequest {
        serde_json::from_value(serde_json::json!({
            "prompt": "p", "model": model, "reasoning": null, "cwd": ".",
            "sandbox": "workspace-write", "resume": null,
        }))
        .unwrap()
    }

    const SDK_SESSION: &str = "agent-18990d21-31ee-4e10-8280-69b0371e1e48";
    const CLI_SESSION: &str = "6112710f-3399-42c0-a355-3170f93805db";

    /// Asked with no request, the pair answers as the source new chats start
    /// on does, whichever that is: nothing is the trait's default or a
    /// constant of the pair's own.
    #[test]
    fn cursor_capabilities_are_the_chosen_sources_own() {
        for source in CursorSource::ALL {
            let pair = CursorSourceHarness::on(source);
            let own = pair.of(source);
            assert_eq!(pair.id(), HarnessId::Cursor);
            assert_eq!(pair.display_name(), "Cursor");
            assert_eq!(pair.supports_steering(), own.supports_steering());
            assert_eq!(pair.steering_mode(), own.steering_mode(), "{source:?}");
            assert_eq!(pair.reasoning_levels(), own.reasoning_levels());
            assert_eq!(
                pair.deterministic_turn_end(),
                own.deterministic_turn_end(),
                "{source:?}"
            );
            assert_eq!(
                pair.authoritative_prompt_end(),
                own.authoritative_prompt_end()
            );
            assert_eq!(pair.wakes_on_background(), own.wakes_on_background());
            assert_eq!(pair.mcp_call_limit(), own.mcp_call_limit(), "{source:?}");
            assert_eq!(
                pair.connects_mcp_at_start(),
                own.connects_mcp_at_start(),
                "{source:?}"
            );
            assert_eq!(pair.stops_when_idle(), own.stops_when_idle());
            assert_eq!(pair.stops_turn_in_place(), own.stops_turn_in_place());
            assert_eq!(pair.steer_stops_tool(), own.steer_stops_tool());
            assert_eq!(pair.access_modes(), own.access_modes(), "{source:?}");
            assert_eq!(pair.supports_plan(), own.supports_plan(), "{source:?}");
            assert_eq!(pair.prewarms(), own.prewarms(), "{source:?}");
            assert_eq!(pair.fallback_models(), own.fallback_models(), "{source:?}");
        }

        // Where the two differ, each is its own.
        let sdk = CursorSourceHarness::on(CursorSource::Sdk);
        assert_eq!(sdk.steering_mode(), SteeringMode::StepBoundary);
        assert!(sdk.deterministic_turn_end() && sdk.authoritative_prompt_end());
        assert!(sdk.mcp_call_limit().is_some());
        assert!(!sdk.connects_mcp_at_start());
        assert!(sdk.stops_turn_in_place());
        assert_eq!(sdk.access_modes(), [AccessMode::FullAccess]);
        assert!(!sdk.supports_plan());
        assert!(!sdk.prewarms());

        let cli = CursorSourceHarness::on(CursorSource::Cli);
        assert_eq!(cli.steering_mode(), SteeringMode::TurnBoundary);
        assert!(!cli.deterministic_turn_end() && cli.authoritative_prompt_end());
        assert_eq!(cli.mcp_call_limit(), None);
        assert!(cli.connects_mcp_at_start());
        assert!(cli.stops_turn_in_place());
        assert_eq!(
            cli.access_modes(),
            [AccessMode::AutoAcceptEdits, AccessMode::FullAccess]
        );
        assert!(cli.supports_plan());
        assert!(cli.prewarms());
    }

    /// Asked about a run, the pair answers as the source that run lands on:
    /// the chosen one for a new chat, a resumed session's own whatever is
    /// chosen.
    #[test]
    fn cursor_runs_are_answered_by_the_source_they_land_on() {
        for chosen in CursorSource::ALL {
            let pair = CursorSourceHarness::on(chosen);
            let mut run = run_of("composer-2.5");
            for (session, source) in [
                (None, chosen),
                (Some(SDK_SESSION), CursorSource::Sdk),
                (Some(CLI_SESSION), CursorSource::Cli),
            ] {
                run.resume = session.map(str::to_owned);
                assert_eq!(pair.target(&run), source, "{chosen:?} {session:?}");
                assert_eq!(
                    pair.emits_titles(&run),
                    source == CursorSource::Cli,
                    "{chosen:?} {session:?}"
                );
                assert_eq!(
                    pair.configured_mcp_servers(&run).len(),
                    pair.of(source).configured_mcp_servers(&run).len()
                );
            }
        }
    }

    /// Whether a live runtime takes the next message, as is or reconfigured,
    /// is its own source's rule; where no session names the source, both
    /// sources' rules.
    #[test]
    fn cursor_live_runtimes_follow_their_own_sources_rules() {
        // The chosen source is not the live runtime's: either may be chosen.
        for chosen in CursorSource::ALL {
            let pair = CursorSourceHarness::on(chosen);
            let on = |session: Option<&str>| {
                let mut live = run_of("composer-2.5");
                live.resume = session.map(str::to_owned);
                live
            };

            // The SDK adopts any change in the same folder; the CLI can't
            // clear a model back to its default.
            let cleared = |live: &RunRequest| RunRequest {
                model: None,
                ..live.clone()
            };
            let live = on(Some(SDK_SESSION));
            assert!(pair.reconfigures_in_place(&live, &cleared(&live)));
            let live = on(Some(CLI_SESSION));
            assert!(!pair.reconfigures_in_place(&live, &cleared(&live)));
            let live = on(None);
            assert!(!pair.reconfigures_in_place(&live, &cleared(&live)));
            // A follow-up names the session its chat is on.
            let mut next = cleared(&live);
            next.resume = Some(SDK_SESSION.into());
            assert!(pair.reconfigures_in_place(&live, &next));
            // What both adopt (another model), a fresh chat's runtime does.
            let switched = RunRequest {
                model: Some("gpt-5.5".into()),
                ..live.clone()
            };
            assert!(pair.reconfigures_in_place(&live, &switched));

            // Auto-approve is full access to the CLI, a new agent when the
            // mode asked; the SDK runs one way whatever it says.
            let approving = |live: &RunRequest| RunRequest {
                auto_approve: true,
                ..live.clone()
            };
            let asking = |session| RunRequest {
                access: AccessMode::AutoAcceptEdits,
                auto_approve: false,
                ..on(session)
            };
            let live = asking(Some(SDK_SESSION));
            assert!(pair.same_runtime(&live, &approving(&live)));
            let live = asking(Some(CLI_SESSION));
            assert!(!pair.same_runtime(&live, &approving(&live)));
            let live = asking(None);
            assert!(!pair.same_runtime(&live, &approving(&live)));
            assert!(pair.same_runtime(&live, &live.clone()));
        }
    }

    /// A message that reconfigures the live runtime reaches it translated
    /// as a run's request is, in order, and the mailbox closes from either
    /// end.
    #[tokio::test]
    async fn cursor_steers_carry_their_configuration_as_the_source_takes_it() {
        let cli = Arc::new(AcpHarness::cursor_agent());
        let (tx, rx) = mpsc::channel(4);
        let mut mailbox = steers(CursorSource::Sdk, cli.clone(), rx);
        tx.send(SteerMessage::text("plain")).await.unwrap();
        tx.send(SteerMessage {
            config: Some(Box::new(run_of("gpt-5.5[reasoning=high]"))),
            ..SteerMessage::text("switch")
        })
        .await
        .unwrap();
        let plain = mailbox.recv().await.unwrap();
        assert_eq!(plain.prompt, "plain");
        assert!(plain.config.is_none());
        let switch = mailbox.recv().await.unwrap();
        assert_eq!(switch.prompt, "switch");
        assert_eq!(switch.config.unwrap().model.as_deref(), Some("gpt-5.5"));

        // The run ends: the engine's end sees the mailbox closed.
        drop(mailbox);
        tokio::time::timeout(Duration::from_secs(5), tx.closed())
            .await
            .expect("the engine's end closes with the run's");
        // The engine ends it: the run's end sees it closed.
        let (tx, rx) = mpsc::channel(4);
        let mut mailbox = steers(CursorSource::Sdk, cli, rx);
        drop(tx);
        assert!(mailbox.recv().await.is_none());
    }

    #[test]
    fn a_cursor_cli_run_gets_the_picker_defaults_and_a_saved_variants_parameters() {
        use zeron_proto::{ModelOption, ModelOptionChoice};
        let option = |id: &str, default: &str| ModelOption {
            id: id.into(),
            label: id.into(),
            choices: ["false", "true", "300k", "1m"]
                .map(|c| ModelOptionChoice {
                    id: c.into(),
                    label: c.into(),
                })
                .to_vec(),
            default_choice: default.into(),
        };
        let advertised = vec![Model {
            id: "claude-opus-5-5".into(),
            label: "Opus 5.5".into(),
            description: None,
            provider: None,
            reasoning_levels: vec![ReasoningLevel::Medium, ReasoningLevel::High],
            options: vec![option("context", "300k"), option("fast", "false")],
            default: false,
        }];
        let mut run = run_of("claude-opus-5-5");
        cli_request(&mut run, &advertised);
        assert_eq!(run.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(run.model_options["context"], "300k");
        assert_eq!(run.model_options["fast"], "false");
        assert_eq!(run.reasoning, None, "unset effort is the CLI's own");

        let mut run = run_of("claude-opus-5-5[context=1m,effort=high,fast=true]");
        cli_request(&mut run, &advertised);
        assert_eq!(run.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(run.model_options["context"], "1m");
        assert_eq!(run.model_options["fast"], "true");
        assert_eq!(run.reasoning, Some(ReasoningLevel::High));

        // A CLI listing variant ids still selects by them.
        let variants = vec![Model {
            id: "claude-opus-5-5[context=300k,effort=medium]".into(),
            options: Vec::new(),
            ..advertised[0].clone()
        }];
        let mut run = run_of("claude-opus-5-5");
        cli_request(&mut run, &variants);
        assert_eq!(
            run.model.as_deref(),
            Some("claude-opus-5-5[context=300k,effort=medium]")
        );
        assert!(run.model_options.is_empty());
    }
}

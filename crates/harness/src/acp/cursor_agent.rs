//! The Cursor Agent CLI over ACP (`cursor-agent acp`): the CLI source behind
//! [`crate::cursor_source::CursorSourceHarness`]. Sessions live with the CLI
//! (`session/load` replays them), so chats Forge ran through `cursor-agent`
//! resume here with their context.
//!
//! Cursor's own ACP extensions (`cursor/ask_question`, `cursor/create_plan`,
//! `cursor/update_todos`, `cursor/task`, `cursor/generate_image`) are
//! answered by [`super::cursor_ext`]. Any other `cursor/*` method gets
//! method-not-found from the generic request handler, which the CLI treats
//! as an unsupported client rather than a stalled turn.
//!
//! Modes: a session is in one of the CLI's `agent`, `plan` (read-only, it
//! proposes a plan) and `ask` (read-only answers), its `mode` config option.
//! A plan run is `plan`, any other `agent` ([`session_mode`]).
//!
//! Permissions (2026.11.22, read from its bundle): launched without
//! `--force`, the CLI sends `session/request_permission` for a shell command,
//! an MCP tool, a web fetch or search, and a write outside the workspace or
//! to a protected config file, each unless its own allowlist
//! (`permissions.allow` in `cli-config.json`) already covers it. Its options
//! are `allow-once`, `allow-always` and `reject-once`, and an `allow-always`
//! is written into that allowlist for good, so Zeron never answers with it.
//! A write inside the workspace is never asked about, whatever the mode:
//! that is Auto-accept edits and not Supervised, which the CLI has no way to
//! honor ([`ACCESS_MODES`]). And in any approval mode of its own but
//! `allowlist` the CLI asks about nothing ([`unasked_approval_mode`]).
//!
//! Models: Zeron declares `clientCapabilities._meta.parameterizedModelPicker`,
//! so the CLI lists bare model ids and selects each model's parameters
//! (effort, context, fast, thinking, …) as config options of their own; without
//! it, every model × parameter combination is a bracketed variant id
//! (`claude-opus-5-5[context=300k,effort=medium,fast=false]`) and nothing else
//! is selectable. `cursor/list_available_models` returns every model's
//! parameters in one call. The effort ladder (`effort`, `reasoning`,
//! `reasoning_effort`) is the model's Reasoning levels; every other parameter
//! is a model option. The CLI tags `thinking` (on/off) `thought_level` as
//! well, and here it is an option, not an effort.
//!
//! The CLI keeps one current model with its parameters, saved to its config
//! on every `session/set_config_option`, and a model switch restores that
//! model's last saved parameters: a run sets the model first, then each
//! parameter it chose.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use zeron_proto::{
    AccessMode, HarnessId, Model, ModelOption, ReasoningLevel, RunRequest, SteeringMode,
};

use super::{AcpAgentSpec, AcpHarness, default_effort_values, identity_transform};
use crate::HarnessError;

/// The extension request listing every model with its parameters.
pub(super) const LIST_MODELS: &str = "cursor/list_available_models";

/// The parameter ids a saved variant id names its effort by.
const EFFORT_IDS: [&str; 4] = ["effort", "reasoning", "reasoning_effort", "thought_level"];

/// The access modes the CLI honors. Not Supervised: it writes inside the
/// workspace without asking, and nothing Zeron can send changes that.
const ACCESS_MODES: &[AccessMode] = &[AccessMode::AutoAcceptEdits, AccessMode::FullAccess];

/// The session mode config option, and the modes a run picks between.
pub(super) const MODE: &str = "mode";
const AGENT_MODE: &str = "agent";
const PLAN_MODE: &str = "plan";

/// Environment variable `cursor-agent` accepts in place of its Keychain login.
pub(super) const API_KEY_ENV: &str = "CURSOR_API_KEY";

/// Resolve the Cursor SDK `apiKey` to inject into a `cursor-agent` child when
/// `CURSOR_API_KEY` is not already set in the child's explicit or inherited
/// environment. Respects any non-empty `HOME` override on `cmd`.
fn sdk_api_key_for_command(cmd: &std::process::Command) -> Option<String> {
    let mut explicit_key: Option<Option<&std::ffi::OsStr>> = None;
    let mut explicit_home: Option<Option<&std::ffi::OsStr>> = None;
    for (key, value) in cmd.get_envs() {
        if key == API_KEY_ENV {
            explicit_key = Some(value);
        } else if key == "HOME" {
            explicit_home = Some(value);
        }
    }
    let has_api_key = match explicit_key {
        Some(Some(val)) => !val.is_empty(),
        Some(None) => false,
        None => std::env::var_os(API_KEY_ENV).is_some_and(|val| !val.is_empty()),
    };
    if has_api_key {
        return None;
    }
    let home = explicit_home
        .flatten()
        .filter(|val| !val.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(crate::executable::home_or_current_dir);
    crate::cursor::catalog::read_sdk_api_key_in(&home)
}

/// Inject `CURSOR_API_KEY` from `$HOME/.cursor/sdk/auth.json` into a
/// `cursor-agent` child command unless `CURSOR_API_KEY` is already set in the
/// child's explicit or inherited environment. Never logs the key.
pub(super) fn inject_sdk_api_key(cmd: &mut crate::process::Command) {
    if let Some(key) = sdk_api_key_for_command(cmd.as_std()) {
        cmd.env(API_KEY_ENV, key);
    }
}

/// SHA-256 fingerprint of the Cursor SDK key that would be injected for
/// `run_env`, used to invalidate prewarmed `cursor-agent` processes when
/// `~/.cursor/sdk/auth.json` changes (sign-in or account switch).
pub(super) fn sdk_auth_fingerprint(
    run_env: &std::collections::BTreeMap<String, String>,
) -> Option<[u8; 32]> {
    use sha2::{Digest, Sha256};

    if run_env.get(API_KEY_ENV).is_some_and(|v| !v.is_empty())
        || std::env::var_os(API_KEY_ENV).is_some_and(|v| !v.is_empty())
    {
        return None;
    }
    let home = run_env
        .get("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(crate::executable::home_or_current_dir);
    let key = crate::cursor::catalog::read_sdk_api_key_in(&home)?;
    Some(Sha256::digest(key.as_bytes()).into())
}

/// The session mode `request` runs in when the session (its normalized
/// `session/new` or `session/load` answer) is in another: `plan` for a plan
/// run, else `agent`. A mode the chat carries (`model_options["mode"]`, the
/// engine's mirror of the mode last reported) stands when the CLI offers it,
/// except a `plan` left over from a plan run since turned off. A plan run on
/// a CLI with no plan mode is refused: in `agent` it would make the changes
/// it was only asked to plan.
pub(super) fn session_mode(
    session: &Value,
    request: &RunRequest,
) -> Result<Option<String>, HarnessError> {
    let option = session
        .get("configOptions")
        .and_then(Value::as_array)
        .and_then(|options| {
            options
                .iter()
                .find(|o| o.get("id").and_then(Value::as_str) == Some(MODE))
        });
    let offered = option.map(choice_values).unwrap_or_default();
    let wanted = if request.plan {
        PLAN_MODE
    } else {
        request
            .model_options
            .get(MODE)
            .and_then(Value::as_str)
            .filter(|mode| *mode != PLAN_MODE && offered.contains(mode))
            .unwrap_or(AGENT_MODE)
    };
    if !offered.contains(&wanted) {
        return if request.plan {
            Err(HarnessError::Protocol(
                "This Cursor CLI offers no plan mode. Update the CLI, or turn Plan off.".into(),
            ))
        } else {
            Ok(None)
        };
    }
    let current = option.and_then(|o| o.get("currentValue").and_then(Value::as_str));
    Ok((current != Some(wanted)).then(|| wanted.to_owned()))
}

/// The CLI's own approval mode (`approvalMode` in `config_dir`'s
/// `cli-config.json`) when it is not `allowlist`, the one that asks:
/// `unrestricted` (its Run Everything) runs every command, write and MCP
/// tool unasked, and `auto-review` only asks what Cursor's reviewer flags.
/// `None` for a config that names none or can't be read: the CLI's default
/// is `allowlist`.
pub(super) fn unasked_approval_mode(config_dir: &Path) -> Option<String> {
    let config = std::fs::read(config_dir.join("cli-config.json")).ok()?;
    let config: Value = serde_json::from_slice(&config).ok()?;
    let mode = config.get("approvalMode")?.as_str()?;
    (mode != "allowlist").then(|| mode.to_owned())
}

/// Why a run that is not in full access can't start on a CLI that would
/// never ask it anything ([`unasked_approval_mode`]).
pub(super) fn never_asks(approval_mode: &str, access: AccessMode) -> HarnessError {
    HarnessError::Protocol(format!(
        "Cursor's CLI decides approvals on its own (approvalMode \"{approval_mode}\" in its \
         cli-config.json), so it would not ask before each command as {} needs. Choose Full \
         access, or set the CLI's approval mode to \"allowlist\".",
        access.label()
    ))
}

/// `initialize`'s `clientCapabilities._meta` for the CLI.
pub(super) fn client_meta() -> Value {
    json!({ "parameterizedModelPicker": true })
}

fn choice_values(option: &Value) -> Vec<&str> {
    option
        .get("options")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|c| c.get("value").and_then(Value::as_str))
        .collect()
}

/// Re-tag an on/off `thought_level` parameter (`thinking`) as the model
/// option it is, leaving the effort ladder the only `thought_level`.
pub(super) fn normalize_config_options(response: &mut Value) {
    let Some(options) = response
        .get_mut("configOptions")
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    for option in options {
        let on_off = {
            let values = choice_values(option);
            !values.is_empty() && values.iter().all(|v| matches!(*v, "true" | "false"))
        };
        if on_off && option.get("category").and_then(Value::as_str) == Some("thought_level") {
            option["category"] = json!("model_config");
        }
    }
}

/// A Cursor effort value on Zeron's ladder. GPT models' `none` (no
/// reasoning) is the lowest step when the model has no `minimal`.
fn reasoning_from_value(value: &str, values: &[&str]) -> Option<ReasoningLevel> {
    match value {
        "none" if !values.contains(&"minimal") => Some(ReasoningLevel::Minimal),
        _ => super::reasoning_from_value(value),
    }
}

/// The values Cursor spells a level in, preferred first (`extra-high` is
/// GPT's xhigh).
pub(super) fn effort_values(
    reasoning: Option<ReasoningLevel>,
    model: Option<&str>,
) -> Vec<&'static str> {
    match reasoning {
        Some(ReasoningLevel::Minimal) => vec!["minimal", "none", "low"],
        Some(ReasoningLevel::XHigh) => vec!["xhigh", "extra-high", "high"],
        Some(ReasoningLevel::Max) => vec!["max", "xhigh", "extra-high", "high"],
        _ => default_effort_values(reasoning, model),
    }
}

/// The model ids a session's `model` config option lists.
pub(super) fn listed_models(session: &Value) -> Vec<&str> {
    session
        .get("configOptions")
        .and_then(Value::as_array)
        .and_then(|options| {
            options
                .iter()
                .find(|o| o.get("category").and_then(Value::as_str) == Some("model"))
        })
        .map(choice_values)
        .unwrap_or_default()
}

/// A model from its id, name and parameter config options (normalized).
fn parameterized_model(id: &str, name: Option<&str>, options: &[Value]) -> Model {
    let mut reasoning_levels: Vec<ReasoningLevel> = options
        .iter()
        .find(|o| o.get("category").and_then(Value::as_str) == Some("thought_level"))
        .map(|o| {
            let values = choice_values(o);
            values
                .iter()
                .filter_map(|v| reasoning_from_value(v, &values))
                .collect()
        })
        .unwrap_or_default();
    reasoning_levels.sort_unstable();
    reasoning_levels.dedup();
    let options: Vec<ModelOption> = options
        .iter()
        .filter_map(super::trait_from_config_option)
        .collect();
    Model {
        id: id.to_owned(),
        label: name.unwrap_or(id).to_owned(),
        description: None,
        provider: None,
        reasoning_levels,
        options,
        default: false,
    }
}

/// The models a `cursor/list_available_models` answer lists
/// (`{models: [{value, name, configOptions}]}`); `None` when it lists none.
pub(super) fn models_from_list(response: &Value) -> Option<Vec<Model>> {
    let models: Vec<Model> = response
        .get("models")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(|entry| {
            let id = entry.get("value").and_then(Value::as_str)?;
            let mut options = json!({ "configOptions": entry.get("configOptions").cloned().unwrap_or(json!([])) });
            normalize_config_options(&mut options);
            Some(parameterized_model(
                id,
                entry.get("name").and_then(Value::as_str),
                options["configOptions"].as_array().map(Vec::as_slice).unwrap_or_default(),
            ))
        })
        .collect();
    (!models.is_empty()).then_some(models)
}

/// Every model with its parameters, from the CLI's extension request; `None`
/// when the CLI does not answer it (versions before it).
pub(super) async fn list_models(client: &crate::jsonrpc::RpcClient) -> Option<Vec<Model>> {
    match client.request(LIST_MODELS, json!({})).await {
        Ok(response) => models_from_list(&response),
        Err(error) => {
            tracing::debug!(target: "zeron_harness::acp", "{LIST_MODELS} unavailable: {error}");
            None
        }
    }
}

/// The models a `session/new` answer advertises, for a CLI without
/// [`LIST_MODELS`]. Parameterized, its `configOptions` carry only the
/// current model's parameters, so only that model gets them. A CLI that
/// lists variant ids gets the generic reading.
pub(super) fn models_from_session(session: &Value, catalog: &[Model]) -> Vec<Model> {
    let mut session = session.clone();
    normalize_config_options(&mut session);
    let options = session
        .get("configOptions")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let Some(model) = options
        .iter()
        .find(|o| o.get("category").and_then(Value::as_str) == Some("model"))
        .filter(|o| !choice_values(o).iter().any(|v| v.contains('[')))
    else {
        return super::models_from_session(&session, catalog);
    };
    let current = model.get("currentValue").and_then(Value::as_str);
    let parameters: Vec<Value> = options
        .iter()
        .filter(|o| {
            !matches!(
                o.get("category").and_then(Value::as_str),
                Some("mode" | "model")
            )
        })
        .cloned()
        .collect();
    model
        .get("options")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|choice| {
            let id = choice.get("value").and_then(Value::as_str)?;
            let own = if Some(id) == current {
                parameters.as_slice()
            } else {
                &[]
            };
            Some(parameterized_model(
                id,
                choice.get("name").and_then(Value::as_str),
                own,
            ))
        })
        .collect()
}

/// A run naming a saved variant id (`claude-opus-5-5[effort=high,fast=false]`)
/// whose base model the CLI lists bare: it runs the base model, and the
/// parameters the id names apply where the run chose none of its own (the
/// effort as its reasoning, the rest as model options). Anything else is
/// left as it is.
pub(crate) fn fold_variant_id(request: &mut RunRequest, listed: impl Fn(&str) -> bool) {
    let Some(requested) = request.model.clone() else {
        return;
    };
    let Some((base, rest)) = requested.split_once('[') else {
        return;
    };
    if listed(&requested) || !listed(base) {
        return;
    }
    request.model = Some(base.to_owned());
    let params = rest.trim_end_matches(']');
    for (id, value) in params.split(',').filter_map(|p| p.split_once('=')) {
        let (id, value) = (id.trim(), value.trim());
        if EFFORT_IDS.contains(&id) {
            if request.reasoning.is_none() {
                request.reasoning = reasoning_from_value(value, &[]);
            }
        } else if !id.is_empty() && !request.model_options.contains_key(id) {
            request
                .model_options
                .insert(id.to_owned(), Value::String(value.to_owned()));
        }
    }
}

pub(crate) fn install_paths() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = crate::executable::home_dir() {
        dirs.push(home.join(".local").join("bin").join("cursor-agent"));
        dirs.push(home.join(".cursor").join("bin").join("cursor-agent"));
    }
    dirs.push(PathBuf::from("/opt/homebrew/bin/cursor-agent"));
    dirs.push(PathBuf::from("/usr/local/bin/cursor-agent"));
    dirs
}

/// One attempt at the model probe. `cursor-agent`'s start plus `session/new`
/// (which starts its MCP servers) took ~5s idle and well over the generic 10s
/// on a loaded machine. An attempt cut off there starts over from cold, and
/// the session it had opened by then has no id to remove it by
/// ([`super::cursor_sessions`]).
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(30);

fn model(id: &str, label: &str, description: &str) -> Model {
    Model {
        id: id.into(),
        label: label.into(),
        description: Some(description.into()),
        provider: None,
        reasoning_levels: Vec::new(),
        options: Vec::new(),
        default: false,
    }
}

fn spec() -> AcpAgentSpec {
    AcpAgentSpec {
        id: HarnessId::Cursor,
        display_name: "Cursor",
        executable: "cursor-agent",
        env_override: "CURSOR_EXECUTABLE",
        args: &["acp"],
        npm_package: None,
        archive: None,
        extra_paths: install_paths,
        cli_executable: "cursor-agent",
        cli_extra_paths: install_paths,
        install_hint: "cursor-agent (searched PATH, the login shell's PATH, ~/.local/bin, \
             ~/.cursor/bin, /opt/homebrew/bin, and /usr/local/bin; install with \
             `curl https://cursor.com/install -fsS | bash`, then `cursor-agent login`; \
             set CURSOR_EXECUTABLE to override)",
        // Fallback only: `cursor/list_available_models` lists the account's
        // models.
        models: || {
            vec![
                model("auto-smart", "Auto", "Cursor picks the model per request"),
                model(
                    "composer-2.5",
                    "Composer 2.5",
                    "Cursor's own fast coding model",
                ),
                model("claude-opus-5-5", "Opus 5.5", "Anthropic's flagship"),
            ]
        },
        steering_mode: SteeringMode::TurnBoundary,
        // Each model's own ladder comes with its parameters.
        reasoning_levels: &[],
        prompt_transform: identity_transform,
        effort_values,
        ladder_extras: &[],
        prompt_complete_extension: false,
        prompt_stall: None,
        stall_hint: "The agent process is likely wedged.",
        effort_in_model_id: false,
        auth_method: None,
        skill_dirs: Vec::new,
        hidden_commands: &[],
        drops_unstarted_cancelled_prompt: false,
        emits_titles: true,
        access_modes: ACCESS_MODES,
    }
}

impl AcpHarness {
    /// Cursor Agent (`cursor-agent acp`), Cursor's native ACP server.
    pub fn cursor_agent() -> Self {
        Self::with_spec(spec()).with_model_discovery_timeout(DISCOVERY_TIMEOUT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_targets_the_native_acp_server() {
        let spec = spec();
        assert_eq!(spec.id, HarnessId::Cursor);
        assert_eq!(spec.executable, "cursor-agent");
        assert_eq!(spec.args, &["acp"]);
        assert!(spec.npm_package.is_none());
    }

    #[test]
    fn initialize_asks_for_the_parameterized_model_picker() {
        let params = super::super::initialize_params(HarnessId::Cursor);
        assert_eq!(
            params["clientCapabilities"]["_meta"]["parameterizedModelPicker"],
            json!(true)
        );
        assert_eq!(params["clientCapabilities"]["terminal"], json!(false));
        // Beside what else Cursor's `_meta` asks for (subagent transcripts,
        // see `cursor_subagents`): neither replaces the other.
        assert_eq!(
            params["clientCapabilities"]["_meta"],
            json!({ "parameterizedModelPicker": true, "subagents": {} })
        );
    }

    #[test]
    fn efforts_take_cursors_spellings() {
        use ReasoningLevel::*;
        assert_eq!(
            effort_values(Some(XHigh), None)[..2],
            ["xhigh", "extra-high"]
        );
        assert_eq!(effort_values(Some(Minimal), None)[..2], ["minimal", "none"]);
        assert_eq!(effort_values(Some(Max), None)[0], "max");
        assert!(effort_values(None, None).is_empty());
        assert_eq!(
            reasoning_from_value("none", &["none", "low"]),
            Some(Minimal)
        );
        assert_eq!(reasoning_from_value("none", &["minimal", "none"]), None);
        assert_eq!(reasoning_from_value("extra-high", &[]), Some(XHigh));
    }

    /// A session as the CLI opens it, `current` with its parameters.
    fn session(model_values: &[&str], current: &str) -> Value {
        let choices: Vec<Value> = model_values
            .iter()
            .map(|v| json!({ "value": v, "name": v }))
            .collect();
        json!({ "configOptions": [
            { "id": "mode", "category": "mode", "type": "select", "currentValue": "agent",
              "options": [{ "value": "agent" }, { "value": "plan" }] },
            { "id": "model", "category": "model", "type": "select", "currentValue": current,
              "options": choices },
            { "id": "thinking", "name": "Thinking", "category": "thought_level", "type": "select",
              "currentValue": "true", "options": [{ "value": "false" }, { "value": "true" }] },
            { "id": "effort", "name": "Effort", "category": "thought_level", "type": "select",
              "currentValue": "high", "options": [{ "value": "low" }, { "value": "high" }] },
        ]})
    }

    #[test]
    fn thinking_is_an_option_and_effort_the_ladder() {
        let mut response = session(&["claude-opus-5"], "claude-opus-5");
        normalize_config_options(&mut response);
        let categories: Vec<&str> = response["configOptions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["category"].as_str().unwrap())
            .collect();
        assert_eq!(
            categories,
            ["mode", "model", "model_config", "thought_level"]
        );
        // A run's effort and thinking each reach their own config id.
        let mut options = serde_json::Map::new();
        options.insert("thinking".into(), json!("false"));
        let sets = super::super::config_option_sets(
            &response,
            None,
            &effort_values(Some(ReasoningLevel::Low), None),
            &options,
            zeron_proto::AccessMode::FullAccess,
        );
        assert_eq!(
            sets,
            [
                ("thinking".to_owned(), json!({ "value": "false" })),
                ("effort".to_owned(), json!({ "value": "low" })),
            ]
        );
    }

    #[test]
    fn a_list_answer_without_models_is_no_list() {
        assert!(models_from_list(&json!({})).is_none());
        assert!(models_from_list(&json!({ "models": [] })).is_none());
        let models = models_from_list(&json!({ "models": [
            { "value": "gemini-3-flash", "name": "Gemini 3 Flash", "configOptions": [] },
        ]}))
        .unwrap();
        assert_eq!(models[0].label, "Gemini 3 Flash");
        assert!(models[0].reasoning_levels.is_empty() && models[0].options.is_empty());
    }

    #[test]
    fn a_session_listing_variant_ids_reads_as_before() {
        let response = json!({ "models": { "availableModels": [
            { "modelId": "composer-2.5[fast=true]", "name": "Composer 2.5" },
        ]}});
        let models = models_from_session(&response, &[]);
        assert_eq!(models[0].id, "composer-2.5[fast=true]");
        let variants = session(
            &["claude-opus-5[effort=high]", "gpt-5.5[reasoning=high]"],
            "gpt-5.5[reasoning=high]",
        );
        let ids: Vec<String> = models_from_session(&variants, &[])
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(
            ids,
            ["claude-opus-5[effort=high]", "gpt-5.5[reasoning=high]"]
        );
    }

    fn run_of(model: &str) -> RunRequest {
        serde_json::from_value(json!({
            "prompt": "p", "model": model, "reasoning": null, "cwd": ".",
            "sandbox": "workspace-write", "resume": null,
        }))
        .unwrap()
    }

    #[test]
    fn a_saved_variant_id_folds_into_the_runs_choices() {
        let listed = |id: &str| matches!(id, "claude-opus-5-5" | "gpt-5.5");
        let mut run = run_of("claude-opus-5-5[context=300k,effort=medium,fast=false]");
        fold_variant_id(&mut run, listed);
        assert_eq!(run.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(run.reasoning, Some(ReasoningLevel::Medium));
        assert_eq!(run.model_options["context"], json!("300k"));
        assert_eq!(run.model_options["fast"], json!("false"));

        // The run's own choices win.
        let mut run = run_of("gpt-5.5[reasoning=high,fast=true]");
        run.reasoning = Some(ReasoningLevel::Low);
        run.model_options.insert("fast".into(), json!("false"));
        fold_variant_id(&mut run, listed);
        assert_eq!(run.model.as_deref(), Some("gpt-5.5"));
        assert_eq!(run.reasoning, Some(ReasoningLevel::Low));
        assert_eq!(run.model_options["fast"], json!("false"));

        // Bare, listed as is, or an unlisted base: untouched.
        for id in ["gpt-5.5", "composer-2[fast=true]"] {
            let mut run = run_of(id);
            fold_variant_id(&mut run, listed);
            assert_eq!(run.model.as_deref(), Some(id));
            assert!(run.model_options.is_empty() && run.reasoning.is_none());
        }
        let mut run = run_of("gpt-5.5[reasoning=high]");
        fold_variant_id(&mut run, |id| id == "gpt-5.5[reasoning=high]");
        assert_eq!(run.model.as_deref(), Some("gpt-5.5[reasoning=high]"));
    }

    #[test]
    fn the_model_probe_gets_a_loaded_machines_start_time() {
        assert_eq!(
            AcpHarness::cursor_agent().model_discovery_timeout,
            Duration::from_secs(30)
        );
    }

    #[test]
    fn sdk_api_key_injection_reads_auth_json_respects_overrides_and_falls_back() {
        let home = tempfile::tempdir().unwrap();
        let auth_path = home.path().join(".cursor").join("sdk").join("auth.json");
        std::fs::create_dir_all(auth_path.parent().unwrap()).unwrap();

        let injected = |cmd: &crate::process::Command| -> Option<String> {
            cmd.as_std()
                .get_envs()
                .find(|(k, _)| *k == API_KEY_ENV)
                .and_then(|(_, v)| v.map(|s| s.to_string_lossy().into_owned()))
        };

        // Missing auth.json falls back cleanly without setting CURSOR_API_KEY.
        let mut cmd = crate::process::Command::new("cursor-agent");
        cmd.env("HOME", home.path()).env_remove(API_KEY_ENV);
        inject_sdk_api_key(&mut cmd);
        assert_eq!(injected(&cmd), None);

        // Malformed auth.json falls back cleanly.
        std::fs::write(&auth_path, "{not-json").unwrap();
        let mut cmd = crate::process::Command::new("cursor-agent");
        cmd.env("HOME", home.path()).env_remove(API_KEY_ENV);
        inject_sdk_api_key(&mut cmd);
        assert_eq!(injected(&cmd), None);

        // Empty apiKey falls back cleanly.
        std::fs::write(&auth_path, r#"{"apiKey":"   "}"#).unwrap();
        let mut cmd = crate::process::Command::new("cursor-agent");
        cmd.env("HOME", home.path()).env_remove(API_KEY_ENV);
        inject_sdk_api_key(&mut cmd);
        assert_eq!(injected(&cmd), None);

        // Expired apiKey is ignored.
        std::fs::write(
            &auth_path,
            r#"{"apiKey":"expired-key","apiKeyExpiresAtMs":1000}"#,
        )
        .unwrap();
        let mut cmd = crate::process::Command::new("cursor-agent");
        cmd.env("HOME", home.path()).env_remove(API_KEY_ENV);
        inject_sdk_api_key(&mut cmd);
        assert_eq!(injected(&cmd), None);

        // Valid unexpired apiKey is injected.
        std::fs::write(
            &auth_path,
            r#"{"version":1,"apiKey":"sdk-live-key","apiKeyExpiresAtMs":99999999999999}"#,
        )
        .unwrap();
        let mut cmd = crate::process::Command::new("cursor-agent");
        cmd.env("HOME", home.path()).env_remove(API_KEY_ENV);
        inject_sdk_api_key(&mut cmd);
        assert_eq!(injected(&cmd).as_deref(), Some("sdk-live-key"));

        // Explicit CURSOR_API_KEY on cmd takes precedence and is not overwritten.
        let mut cmd = crate::process::Command::new("cursor-agent");
        cmd.env("HOME", home.path())
            .env(API_KEY_ENV, "explicit-override-key");
        inject_sdk_api_key(&mut cmd);
        assert_eq!(injected(&cmd).as_deref(), Some("explicit-override-key"));

        // Key without apiKeyExpiresAtMs is treated as usable.
        std::fs::write(&auth_path, r#"{"apiKey":"no-expiry-key"}"#).unwrap();
        let mut cmd = crate::process::Command::new("cursor-agent");
        cmd.env("HOME", home.path()).env_remove(API_KEY_ENV);
        inject_sdk_api_key(&mut cmd);
        assert_eq!(injected(&cmd).as_deref(), Some("no-expiry-key"));
    }

    #[cfg(unix)]
    mod probes {
        use crate::acp::cursor_sessions::fixture;
        use crate::{AcpHarness, Harness};

        fn harness(dir: &std::path::Path) -> AcpHarness {
            AcpHarness::cursor_agent()
                .with_executable(fixture::agent(dir))
                .with_sessions_root(dir.join("acp-sessions"))
        }

        #[tokio::test]
        async fn a_model_probe_leaves_no_session_behind() {
            let dir = tempfile::tempdir().unwrap();
            let harness = harness(dir.path());
            let catalog = harness.model_catalog(true).await.unwrap();
            assert_eq!(catalog.source, "live");
            assert_eq!(catalog.models[0].id, "composer-2.5[fast=true]");
            assert_eq!(fixture::starts(dir.path()), 1, "it did open a session");
            assert!(fixture::sessions(dir.path()).is_empty());
        }

        #[tokio::test]
        async fn a_command_probe_leaves_no_session_behind() {
            let dir = tempfile::tempdir().unwrap();
            let harness = harness(dir.path());
            let commands = harness.commands_for(dir.path()).await.unwrap();
            assert_eq!(commands[0].name, "review");
            assert_eq!(fixture::starts(dir.path()), 1);
            assert!(fixture::sessions(dir.path()).is_empty());
        }

        #[tokio::test]
        async fn a_probed_session_that_has_a_turn_is_kept() {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("turn"), "").unwrap();
            harness(dir.path()).model_catalog(true).await.unwrap();
            let sessions = fixture::sessions(dir.path());
            assert_eq!(sessions.len(), 1);
            assert!(sessions[0].join("meta.json").is_file());
            assert!(sessions[0].join("store.db").is_file());
        }

        #[tokio::test]
        async fn runs_read_the_loaded_catalog_instead_of_probing_each_time() {
            let dir = tempfile::tempdir().unwrap();
            let harness = harness(dir.path());
            for _ in 0..3 {
                let models = harness.models_for_run().await.unwrap();
                assert_eq!(models[0].id, "composer-2.5[fast=true]");
            }
            assert_eq!(fixture::starts(dir.path()), 1, "only a cold catalog probes");
            // The picker's refresh still probes, and still cleans up.
            harness.models().await.unwrap();
            assert_eq!(fixture::starts(dir.path()), 2);
            assert!(fixture::sessions(dir.path()).is_empty());
        }

        #[tokio::test]
        async fn another_agents_probe_session_is_not_touched() {
            let dir = tempfile::tempdir().unwrap();
            let grok = AcpHarness::grok()
                .with_executable(fixture::agent(dir.path()))
                .with_sessions_root(dir.path().join("acp-sessions"));
            grok.model_catalog(true).await.unwrap();
            assert_eq!(fixture::sessions(dir.path()).len(), 1);
        }
    }
}

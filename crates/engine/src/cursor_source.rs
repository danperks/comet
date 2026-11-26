//! Which source new Cursor chats start on (Settings → Agents → Cursor):
//! the Cursor SDK or the `cursor-agent` CLI. Per-device, saved in
//! `harness-prefs.json`; a child of `registry` so it can persist those prefs.
//! Routing lives in [`zeron_harness::cursor_source`].

use serde::{Deserialize, Serialize};
use zeron_rpc::{RpcError, RpcReply, parse_params};

pub use zeron_harness::cursor_source::CursorSource;

use super::{HarnessDescriptor, HarnessRegistry};

pub mod methods {
    /// `{}` → `{ source, overridden? }` for this device (relay-forwardable).
    pub const GET_CURSOR_SOURCE: &str = "GetCursorSource";
    /// `{ source }` → `{ source, overridden? }` (relay-forwardable).
    pub const SET_CURSOR_SOURCE: &str = "SetCursorSource";
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CursorSourceParams {
    pub source: CursorSource,
    /// In a reply: `ZERON_CURSOR_SOURCE` holds this device to `source`, so
    /// the saved choice has no effect until it is unset. Left out otherwise.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub overridden: bool,
}

/// What this device answers: its saved choice, or the one its environment
/// forces (`forced`), said as such.
fn answer(saved: CursorSource, forced: Option<CursorSource>) -> CursorSourceParams {
    CursorSourceParams {
        source: forced.unwrap_or(saved),
        overridden: forced.is_some(),
    }
}

pub fn handles(method: &str) -> bool {
    matches!(
        method,
        methods::GET_CURSOR_SOURCE | methods::SET_CURSOR_SOURCE
    )
}

pub fn forwardable(method: &str) -> bool {
    handles(method)
}

pub fn handle_rpc(
    registry: &HarnessRegistry,
    method: &str,
    params: serde_json::Value,
) -> Result<RpcReply, RpcError> {
    if method == methods::SET_CURSOR_SOURCE {
        let p: CursorSourceParams = parse_params(params)?;
        registry.set_cursor_source(p.source);
    } else if method != methods::GET_CURSOR_SOURCE {
        return Err(RpcError::UnknownMethod(method.to_owned()));
    }
    RpcReply::value(&answer(
        registry.prefs().cursor_source,
        zeron_harness::cursor_source::forced(),
    ))
}

/// Cursor's catalog entry before its harness has resolved, where the two
/// sources differ: how it takes a steer, the access modes it honors and
/// whether it plans are `harness`'s, the source new chats start on. The
/// slot's static descriptor can't follow a setting; building the pair
/// ([`zeron_harness::cursor_source::CursorSourceHarness`]) starts nothing.
pub(super) fn describe_source(descriptor: &mut HarnessDescriptor, harness: &dyn zeron_harness::Harness) {
    descriptor.steering_mode = harness.steering_mode();
    descriptor.access_modes = harness.access_modes().to_vec();
    descriptor.supports_plan = harness.supports_plan();
}

impl HarnessRegistry {
    /// Push the loaded preference to the router.
    pub(super) fn apply_cursor_source(&self) {
        zeron_harness::cursor_source::set_source(self.prefs().cursor_source);
    }

    pub fn set_cursor_source(&self, source: CursorSource) {
        self.prefs().cursor_source = source;
        self.persist_prefs();
        self.apply_cursor_source();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(registry: &HarnessRegistry, method: &str, params: serde_json::Value) -> CursorSource {
        let Ok(RpcReply::Value(value)) = handle_rpc(registry, method, params) else {
            panic!("{method} failed");
        };
        serde_json::from_value::<CursorSourceParams>(value)
            .unwrap()
            .source
    }

    #[test]
    fn the_preference_persists_across_engine_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let registry = HarnessRegistry::new();
        registry.load_prefs(dir.path());
        assert_eq!(
            reply(&registry, methods::GET_CURSOR_SOURCE, serde_json::json!({})),
            CursorSource::Cli
        );
        for (word, source) in [("sdk", CursorSource::Sdk), ("cli", CursorSource::Cli)] {
            let set = serde_json::json!({ "source": word });
            assert_eq!(reply(&registry, methods::SET_CURSOR_SOURCE, set), source);

            let reloaded = HarnessRegistry::new();
            reloaded.load_prefs(dir.path());
            assert_eq!(
                reply(&reloaded, methods::GET_CURSOR_SOURCE, serde_json::json!({})),
                source
            );
        }
    }

    /// The pickers offer what the catalog lists, before any Cursor chat has
    /// run: on each source, what that source's harness honors.
    #[test]
    fn the_catalog_lists_cursor_as_the_chosen_source_runs_it() {
        use zeron_harness::cursor_source::CursorSourceHarness;
        use zeron_proto::{AccessMode, HarnessId, SteeringMode};

        let listed = || {
            crate::registry::full_registry()
                .descriptors()
                .into_iter()
                .find(|d| d.id == HarnessId::Cursor)
                .unwrap()
        };
        let on = |source| {
            let mut descriptor = listed();
            describe_source(&mut descriptor, &CursorSourceHarness::on(source));
            (
                descriptor.steering_mode,
                descriptor.access_modes.clone(),
                descriptor.supports_plan,
                descriptor.steers_mid_turn(),
            )
        };
        let sdk = on(CursorSource::Sdk);
        assert_eq!(
            sdk,
            (
                SteeringMode::StepBoundary,
                vec![AccessMode::FullAccess],
                false,
                true
            )
        );
        let cli = on(CursorSource::Cli);
        assert_eq!(
            cli,
            (
                SteeringMode::TurnBoundary,
                vec![AccessMode::AutoAcceptEdits, AccessMode::FullAccess],
                true,
                false
            )
        );
        // The unresolved slot lists one of them, never a mix (the choice is
        // this process's: another test may be changing it).
        let cursor = listed();
        let cursor = (
            cursor.steering_mode,
            cursor.access_modes.clone(),
            cursor.supports_plan,
            cursor.steers_mid_turn(),
        );
        assert!(cursor == sdk || cursor == cli, "{cursor:?}");
    }

    #[test]
    fn an_environment_override_is_said() {
        let saved = serde_json::to_value(answer(CursorSource::Cli, None)).unwrap();
        assert_eq!(saved, serde_json::json!({ "source": "cli" }));
        let forced = serde_json::to_value(answer(CursorSource::Cli, Some(CursorSource::Sdk))).unwrap();
        assert_eq!(
            forced,
            serde_json::json!({ "source": "sdk", "overridden": true })
        );
        // A request from a client that knows nothing of it still parses.
        let request: CursorSourceParams =
            serde_json::from_value(serde_json::json!({ "source": "cli" })).unwrap();
        assert_eq!(request, answer(CursorSource::Cli, None));
    }
}

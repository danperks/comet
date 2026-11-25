//! Opt-outs for upstream's injected `zeron mcp` server.
//!
//! Upstream's `drive_run` stamps `RunRequest.mcp` (the engine's own MCP
//! server, identified as the run's chat) onto every run it drives and each
//! driver renders it in its own dialect. [`filter`] runs right after that and
//! takes it off again for runs that must not get it: the kill switch, or the
//! device's agent tool policy (off globally, or for this harness).

use zeron_proto::agent_tools::AgentToolPolicy;
use zeron_proto::{HarnessId, McpServer};

/// Kill switch: `ZERON_AGENT_MCP=0` (or `false`/`off`/`no`) injects nothing.
pub const KILL_SWITCH_ENV: &str = "ZERON_AGENT_MCP";

/// Clear `mcp` when this run must not carry the injected server.
pub fn filter(device_id: &str, harness: HarnessId, mcp: &mut Option<McpServer>) {
    if mcp.is_some() && !injects(device_id, harness) {
        *mcp = None;
    }
}

/// Whether runs of `harness` on `device_id` get the injected server.
pub fn injects(device_id: &str, harness: HarnessId) -> bool {
    let env = |key: &str| std::env::var(key).ok();
    let policy = crate::agent_rpc::policy_for(device_id).unwrap_or_default();
    injects_with(&env, &policy, harness)
}

fn injects_with(
    env: &dyn Fn(&str) -> Option<String>,
    policy: &AgentToolPolicy,
    harness: HarnessId,
) -> bool {
    let killed = env(KILL_SWITCH_ENV).is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        )
    });
    !killed && policy.injects(harness)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_of(value: Option<&'static str>) -> impl Fn(&str) -> Option<String> {
        move |key| {
            (key == KILL_SWITCH_ENV)
                .then_some(value)
                .flatten()
                .map(Into::into)
        }
    }

    #[test]
    fn kill_switch_values() {
        let policy = AgentToolPolicy::default();
        assert!(injects_with(&env_of(None), &policy, HarnessId::ClaudeCode));
        assert!(injects_with(
            &env_of(Some("1")),
            &policy,
            HarnessId::ClaudeCode
        ));
        for off in ["0", "false", "OFF", " no "] {
            assert!(
                !injects_with(&env_of(Some(off)), &policy, HarnessId::ClaudeCode),
                "{off}"
            );
        }
    }

    #[test]
    fn policy_switches_injection_off_globally_or_per_harness() {
        let off = AgentToolPolicy {
            inject: false,
            ..Default::default()
        };
        assert!(!injects_with(&env_of(None), &off, HarnessId::ClaudeCode));
        let no_cursor = AgentToolPolicy {
            disabled_harnesses: vec![HarnessId::Cursor],
            ..Default::default()
        };
        assert!(!injects_with(&env_of(None), &no_cursor, HarnessId::Cursor));
        assert!(injects_with(&env_of(None), &no_cursor, HarnessId::Codex));
    }
}

//! Small suites in one test binary: each tests/*.rs file is its own binary,
//! linked against the whole crate, so a handful of tests each cost more to
//! link than to run.

mod claude_models;
mod model_catalog;
mod model_refresh;
mod run_env;
mod pi_mcp;
mod claude_availability;
mod acp_hardening;

// Pure top-level `crates/harness/tests/*.rs` suites mounted in place to avoid
// linking a separate binary per file.
#[path = "../acp_tool_fixture.rs"]
mod acp_tool_fixture;
#[path = "../claude.rs"]
mod claude;
#[path = "../cursor.rs"]
mod cursor;
#[path = "../cursor_agent.rs"]
mod cursor_agent;
#[path = "../cursor_ext.rs"]
mod cursor_ext;
#[path = "../cursor_modes.rs"]
mod cursor_modes;
#[path = "../cursor_subagents.rs"]
mod cursor_subagents;
#[path = "../muse.rs"]
mod muse;
#[path = "../muse_account_live.rs"]
mod muse_account_live;
#[path = "../pi_live.rs"]
mod pi_live;
#[path = "../real_acp_lifecycle.rs"]
mod real_acp_lifecycle;
#[path = "../real_acp_titles.rs"]
mod real_acp_titles;
#[path = "../real_quiet_survey.rs"]
mod real_quiet_survey;

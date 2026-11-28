//! Engine integration tests, as one test binary: each binary links the whole
//! engine, so one per file cost a large executable (and its debug info) per
//! file on every build. Add new test files as modules here, not as new files
//! directly under `tests/`.
//!
//! Every test shares this process. A test that changes process-wide state
//! (env knobs the engine reads, `PATH`, the tracing subscriber, the Cloud
//! session, `Engine::run`'s IPC-port expectation) runs in a child through
//! `support::in_own_process`.
//!
//! Run one file's tests with `cargo test -p zeron-engine --test it <file>::`.

mod support;

// What Windows CI builds and runs. The other modules have never been built on
// Windows (several use Unix-only APIs without a cfg), so they stay off there.
mod auth;
mod codex_catalog;
mod codex_login_resolution;
mod worktree_on_run;

macro_rules! not_on_windows {
    ($($module:ident,)*) => {
        $(
            #[cfg(not(windows))]
            mod $module;
        )*
    };
}

macro_rules! not_on_windows_top_level {
    ($($module:ident => $path:literal,)*) => {
        $(
            #[cfg(not(windows))]
            #[path = $path]
            mod $module;
        )*
    };
}

// Top-level `crates/engine/tests/*.rs` suites mounted in place (keeps upstream
// file paths conflict-free while avoiding a separate ~150 MB binary per file).
not_on_windows_top_level! {
    acp_registry_rpc => "../acp_registry_rpc.rs",
    agent_commands => "../agent_commands.rs",
    agent_lifecycle => "../agent_lifecycle.rs",
    agents_die_with_engine => "../agents_die_with_engine.rs",
    antigravity_live => "../antigravity_live.rs",
    big_remote_chats => "../big_remote_chats.rs",
    cloud_attachments => "../cloud_attachments.rs",
    cloud_killed_turn => "../cloud_killed_turn.rs",
    cloud_wake_update => "../cloud_wake_update.rs",
    delegation => "../delegation.rs",
    delete_ends_run => "../delete_ends_run.rs",
    launch_agents => "../launch_agents.rs",
    queue_attachments => "../queue_attachments.rs",
    registry_login_tunnel => "../registry_login_tunnel.rs",
    registry_writes_live => "../registry_writes_live.rs",
    steer_now => "../steer_now.rs",
    terminal_query_order => "../terminal_query_order.rs",
    warm_start => "../warm_start.rs",
}

not_on_windows! {
    acp_lifecycle,
    adapter_chaos_live,
    agent_interrupt,
    agent_mcp,
    agent_titles,
    agent_tool_policy,
    agents,
    archive_stop,
    born_chat2_race,
    cloud_delegates,
    cloud_rpc,
    cloud_runner,
    cloud_side_chats,
    cloud_sleep_quiesce,
    codex_login_resolver,
    computer_use,
    cursor_live,
    density_sync,
    device_routing,
    diff_sync_churn,
    e2e,
    forge_import,
    github_cli_login_shell,
    host_metrics,
    import,
    import_state,
    local_first,
    local_import,
    m5_repos_diffs_terminals,
    m5c_accounts_uploads_titles,
    message_queue,
    mode_mirror,
    notify_user,
    open_url,
    previews,
    project_action_commands,
    projectless,
    provider_switch,
    provider_switch_live,
    queue_order_live,
    queued_attachments,
    relay_delivery,
    restart_resume,
    rich_composer_delivery,
    run_recovery,
    runtime_survival,
    runtime_survival_live,
    screen,
    search_chats,
    secure_input,
    self_continued_quiesce,
    session_list_sync,
    session_publication,
    set_workspace,
    side_chats,
    sleep,
    space_icon,
    stale_spaces,
    steer_now_live,
    steer_tool_live,
    steering_live,
    subagent_idle_reap,
    sync_resources,
    terminal_link_p2p,
    title_frequency,
    transcript_salvage,
    turn_quiesce,
    unarchive_on_send,
    voice_runtime,
    workspace_files,
    workspace_sync,
}

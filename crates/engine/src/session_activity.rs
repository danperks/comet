//! One projection for local watchers, the synced registry, sidebar, and MCP.
//! Native execution state stays separate from terminal-reported activity.

use super::*;
use zeron_proto::TerminalActivity;

impl SessionsEngine {
    pub(crate) fn track_terminal_activity(
        &self,
        terminal_owner: crate::Terminals,
        workspace: crate::WorkspaceHost,
    ) {
        if self.inner.activity_tx.get().is_some() {
            return;
        }
        let mut chats = workspace.watch_chats();
        terminal_owner.refresh_seen(&chats.borrow());
        let mut terminals = terminal_owner.watch_activity();
        let mut native = self.inner.sessions_tx.subscribe();
        let initial = project(
            &self.inner.device_id,
            &native.borrow(),
            &terminals.borrow(),
            Utc::now(),
        );
        let (tx, _) = watch::channel(initial);
        if self.inner.activity_tx.set(tx.clone()).is_err() {
            return;
        }
        let inner = Arc::downgrade(&self.inner);
        let task = tokio::spawn(async move {
            // Only checks: a refresh is stored once a heartbeat old, so this
            // bounds terminal leases to a heartbeat plus one tick apart.
            // On the beat grid, with the sockets' pings (`zeron_sync::wake`).
            let mut tick = zeron_sync::wake::beat_interval(super::HEARTBEAT_CHECK);
            let mut previous = Vec::<Session>::new();
            loop {
                let Some(inner) = inner.upgrade() else { break };
                terminal_owner.refresh_seen(&chats.borrow_and_update());
                let now = Utc::now();
                let previous_by_id: HashMap<_, _> = previous
                    .iter()
                    .map(|row| (row.chat_id.as_str(), row))
                    .collect();
                let mut current = project(
                    &inner.device_id,
                    &native.borrow_and_update(),
                    &terminals.borrow_and_update(),
                    now,
                );
                // Unrelated native transitions must not turn terminal leases
                // into per-event registry writes. Refresh them at most every
                // heartbeat (each refresh is a stored write) unless an actual
                // program report changed.
                for row in &mut current {
                    if let Some(old) = previous_by_id.get(row.chat_id.as_str())
                        && old.terminal_activity == row.terminal_activity
                        && row
                            .terminal_activity
                            .as_ref()
                            .is_some_and(|a| a.report.state.active())
                        && (now - old.updated_at).num_milliseconds()
                            < zeron_proto::view::SESSION_HEARTBEAT_MS
                    {
                        let native_at = native
                            .borrow()
                            .iter()
                            .find(|s| s.chat_id == row.chat_id)
                            .map(|s| s.updated_at);
                        row.updated_at = native_at.unwrap_or(old.updated_at).max(old.updated_at);
                    }
                }
                // This task owns registry publication once installed, avoiding
                // a native row racing a terminal projection and erasing it.
                // A row whose chat hasn't reached this workspace yet is held
                // back, and stays unpublished so it is written once the chat
                // arrives (the chats watch wakes this loop) — not at the
                // chat's next transition.
                let mut unpublished = std::collections::HashSet::new();
                // Rows whose only movement is `updated_at` are heartbeats
                // (`touch_session`, terminal leases): one liveness beat covers
                // them all instead of a full row write each.
                let mut beat = Vec::<&Session>::new();
                for row in &current {
                    let Some(change) = previous_by_id
                        .get(row.chat_id.as_str())
                        .map_or(Some(RowChange::Fields), |old| classify(old, row))
                    else {
                        continue;
                    };
                    if workspace.chat(&row.chat_id).ok().flatten().is_none() {
                        unpublished.insert(row.chat_id.clone());
                        continue;
                    }
                    match change {
                        RowChange::Fields => workspace.record_session(row),
                        RowChange::Liveness => beat.push(row),
                    }
                }
                if !beat.is_empty() {
                    let at = beat.iter().map(|row| row.updated_at).max().unwrap_or(now);
                    let chats: Vec<String> = beat.iter().map(|row| row.chat_id.clone()).collect();
                    if !workspace.beat_sessions(at, &chats) {
                        // The room predates liveness beats: heartbeats stay
                        // row writes so an old edge keeps seeing them.
                        for row in beat {
                            workspace.record_session(row);
                        }
                    }
                }
                let current_ids: std::collections::HashSet<_> =
                    current.iter().map(|row| row.chat_id.as_str()).collect();
                for old in &previous {
                    if !current_ids.contains(old.chat_id.as_str())
                        && workspace.chat(&old.chat_id).ok().flatten().is_some()
                    {
                        let mut cleared = old.clone();
                        cleared.terminal_activity = None;
                        cleared.status = SessionStatus::Idle;
                        cleared.updated_at = Utc::now();
                        workspace.record_session(&cleared);
                    }
                }
                tx.send_if_modified(|rows| {
                    if *rows == current {
                        false
                    } else {
                        *rows = current.clone();
                        true
                    }
                });
                // Only an active terminal report's lease moves with the
                // clock (`project`); everything else changes by the watches.
                let leasing = leases_running(&current);
                previous = current
                    .into_iter()
                    .filter(|row| !unpublished.contains(&row.chat_id))
                    .collect();
                drop(inner);
                tokio::select! {
                    changed = native.changed() => if changed.is_err() { break },
                    changed = terminals.changed() => if changed.is_err() { break },
                    changed = chats.changed() => if changed.is_err() { break },
                    _ = tick.tick(), if leasing => {},
                }
            }
        });
        *lock(&self.inner.activity_task) = Some(task);
    }

    /// Drain the projection before the registry's final snapshot. Shutdown
    /// closes PTYs first; no live terminal lease may survive an engine restart.
    pub(crate) async fn stop_activity_projection(&self) {
        let task = lock(&self.inner.activity_task).take();
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
        let Some(tx) = self.inner.activity_tx.get() else {
            return;
        };
        let mut final_rows = self.inner.sessions_tx.borrow().clone();
        for old in tx.borrow().iter() {
            if !final_rows.iter().any(|row| row.chat_id == old.chat_id) {
                let mut cleared = old.clone();
                cleared.terminal_activity = None;
                cleared.status = SessionStatus::Idle;
                cleared.updated_at = Utc::now();
                final_rows.push(cleared);
            }
        }
        final_rows.sort_by(|a, b| a.chat_id.cmp(&b.chat_id));
        if let Some(workspace) = self.inner.workspace() {
            for row in &final_rows {
                if workspace.chat(&row.chat_id).ok().flatten().is_some() {
                    workspace.record_session(row);
                }
            }
        }
        tx.send_replace(final_rows);
    }
}

/// What a projected row changed since its last publish.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowChange {
    /// Some field other than `updated_at` moved: a real row write.
    Fields,
    /// Only `updated_at` advanced: a heartbeat, published as a liveness beat.
    Liveness,
}

/// `None` when `row` equals `old` (nothing to publish).
fn classify(old: &Session, row: &Session) -> Option<RowChange> {
    if old == row {
        return None;
    }
    let mut refreshed = old.clone();
    refreshed.updated_at = row.updated_at;
    if refreshed == *row && row.updated_at > old.updated_at {
        Some(RowChange::Liveness)
    } else {
        Some(RowChange::Fields)
    }
}

/// Whether a row holds a lease the clock refreshes: a terminal program
/// reporting itself active ([`project`] stamps it now, and once a heartbeat
/// old it is stored again). Without one the projection is a function of the
/// watches alone, and the loop sleeps until they change.
fn leases_running(rows: &[Session]) -> bool {
    rows.iter().any(|row| {
        row.terminal_activity
            .as_ref()
            .is_some_and(|activity| activity.report.state.active())
    })
}

fn project(
    device: &str,
    native: &[Session],
    terminals: &[(String, TerminalActivity)],
    now: chrono::DateTime<Utc>,
) -> Vec<Session> {
    let mut rows: std::collections::BTreeMap<_, _> = native
        .iter()
        .map(|row| (row.chat_id.clone(), row.clone()))
        .collect();
    for (chat, activity) in terminals {
        let row = rows.entry(chat.clone()).or_insert_with(|| Session {
            chat_id: chat.clone(),
            device_id: device.into(),
            status: SessionStatus::Idle,
            started_at: None,
            updated_at: activity.updated_at,
            running_subagents: 0,
            background_tasks: Vec::new(),
            last_completed_turn: None,
            last_turn_outcome: None,
            terminal_activity: None,
            waiting: None,
            blocked_on_wait: false,
        });
        row.terminal_activity = Some(activity.clone());
        // OSC 7501 has no heartbeat requirement. The PTY owner supplies the
        // registry lease, even for a quiet blocked program with no viewers.
        row.updated_at = row.updated_at.max(if activity.report.state.active() {
            now
        } else {
            activity.updated_at
        });
    }
    rows.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeron_proto::{ProgramInputKind, ProgramState, ProgramStatus};

    /// A run can start before its chat's row reaches this workspace (it is
    /// created on another device, or the row is still syncing). Its status
    /// must land in the registry when the row does, not at the next change.
    #[tokio::test]
    async fn status_for_a_chat_whose_row_arrives_later_is_published_then() {
        let dir = tempfile::tempdir().unwrap();
        let core = crate::EngineCore::assemble(
            dir.path(),
            Arc::new(crate::HarnessRegistry::new()),
            zeron_proto::HarnessId::Mock,
            None,
        )
        .unwrap();
        let published = |core: &crate::EngineCore| {
            core.workspace
                .watch_session_rows()
                .borrow()
                .iter()
                .find(|row| row.chat_id == "late")
                .map(|row| row.status)
        };
        core.sessions.set_status("late", SessionStatus::Working, true);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(published(&core), None, "no chat row yet");

        core.workspace
            .create_chat(
                "late",
                None,
                Some(&core.device_id),
                None,
                Some(dir.path().display().to_string()),
            )
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while published(&core) != Some(SessionStatus::Working) {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the held status is published once the chat row exists");
    }

    use zeron_sync::registry::mock_server::MockRegistryServer;

    async fn wait_for<F: FnMut() -> bool>(mut predicate: F, what: &str) {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        while !predicate() {
            assert!(tokio::time::Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    /// An engine joined to `server` with `n` chats running (rows landed).
    async fn running_engine(
        dir: &std::path::Path,
        server: &MockRegistryServer,
        n: usize,
    ) -> (crate::EngineCore, Vec<String>) {
        let core = crate::EngineCore::assemble(
            dir,
            Arc::new(crate::HarnessRegistry::new()),
            zeron_proto::HarnessId::Mock,
            None,
        )
        .unwrap();
        core.workspace.connect_registry_url(&server.url());
        let chats: Vec<String> = (0..n).map(|i| format!("chat-{i:02}")).collect();
        for chat in &chats {
            core.workspace
                .create_chat(chat, None, Some(&core.device_id), None, Some("/tmp".into()))
                .unwrap();
            core.sessions.set_status(chat, SessionStatus::Working, true);
        }
        wait_for(
            || {
                chats.iter().all(|chat| {
                    server
                        .row("sessions", chat)
                        .is_some_and(|row| row.fields["status"] == "working")
                })
            },
            "running rows at the room",
        )
        .await;
        (core, chats)
    }

    /// F4 in docs/ios-energy-profile-2026-11.md: the 15 s heartbeat for a
    /// running chat used to re-upsert the whole session row (11 fields, a
    /// clock each). Now the projection sees only `updated_at` moved and
    /// sends one small `live` frame — no push, no row rewrite, no seq bump.
    #[tokio::test]
    async fn heartbeat_for_unchanged_running_chat_is_a_liveness_beat_not_a_row() {
        let dir = tempfile::tempdir().unwrap();
        let server = MockRegistryServer::start().await;
        let (core, chats) = running_engine(dir.path(), &server, 1).await;
        let device = core.device_id.clone();
        let chat = chats[0].clone();
        // Let the join/row traffic settle so the push count is stable.
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let pushes = server.pushes(&device);
        let seq = server.seq();
        let row_before = server.row("sessions", &chat).unwrap();

        core.sessions.heartbeat_now(&chat);
        wait_for(
            || server.liveness(&device).is_some_and(|beat| beat.chats == vec![chat.clone()]),
            "liveness beat at the room",
        )
        .await;
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        assert_eq!(server.pushes(&device), pushes, "a heartbeat is not a push");
        assert_eq!(server.seq(), seq, "a heartbeat does not move the room's seq");
        assert_eq!(server.row("sessions", &chat).unwrap(), row_before, "row untouched");
        let wire = server.wire(&device);
        let live = wire.last_bytes["live"];
        let row = wire.last_bytes["push"];
        eprintln!("heartbeat: live frame {live} B vs row push {row} B");
        assert!(live * 3 < row, "live frame ({live} B) must be a fraction of a row ({row} B)");
        // The local replica saw the beat too (own freshness moved).
        let local = core.workspace.read_sessions().unwrap();
        let local = local.iter().find(|s| s.chat_id == chat).unwrap();
        assert_eq!(
            local.updated_at.timestamp_millis(),
            server.liveness(&device).unwrap().at
        );
    }

    /// Rollout: an edge that predates liveness beats never says `caps`, so
    /// heartbeats stay row writes there — the old path, exactly.
    #[tokio::test]
    async fn heartbeat_falls_back_to_row_writes_on_a_legacy_room() {
        let dir = tempfile::tempdir().unwrap();
        let server = MockRegistryServer::start_legacy().await;
        let (core, chats) = running_engine(dir.path(), &server, 1).await;
        let device = core.device_id.clone();
        let chat = chats[0].clone();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let pushes = server.pushes(&device);
        let updated_at = server.row("sessions", &chat).unwrap().fields["updatedAt"]
            .as_i64()
            .unwrap();

        core.sessions.heartbeat_now(&chat);
        wait_for(|| server.pushes(&device) > pushes, "a row push on the legacy room").await;
        assert!(
            server.row("sessions", &chat).unwrap().fields["updatedAt"]
                .as_i64()
                .unwrap()
                > updated_at
        );
        assert_eq!(server.liveness(&device), None, "legacy rooms never see a live frame");
        assert_eq!(server.wire(&device).frames.get("live"), None);
    }

    /// Bytes per minute on the registry socket for N running chats, before
    /// (legacy room: one full row push per chat per 15 s) and after (one
    /// `live` frame per 15 s covering all N).
    #[tokio::test]
    async fn heartbeat_bytes_per_minute_for_n_running_chats() {
        const N: usize = 10;
        let before = {
            let dir = tempfile::tempdir().unwrap();
            let server = MockRegistryServer::start_legacy().await;
            let (core, chats) = running_engine(dir.path(), &server, N).await;
            let device = core.device_id.clone();
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            let pushed = server.wire(&device).bytes["push"];
            let pushes = server.pushes(&device);
            for chat in &chats {
                core.sessions.heartbeat_now(chat);
            }
            wait_for(
                || server.pushes(&device) >= pushes + 1,
                "heartbeat row pushes on the legacy room",
            )
            .await;
            // Heartbeats fired in one tick coalesce into one push batch;
            // the row count, not the push count, is the steady state.
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            server.wire(&device).bytes["push"] - pushed
        };
        let after = {
            let dir = tempfile::tempdir().unwrap();
            let server = MockRegistryServer::start().await;
            let (core, chats) = running_engine(dir.path(), &server, N).await;
            let device = core.device_id.clone();
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            let pushes = server.pushes(&device);
            for chat in &chats {
                core.sessions.heartbeat_now(chat);
            }
            wait_for(
                || server.liveness(&device).is_some_and(|beat| beat.chats.len() == N),
                "one liveness beat covering every running chat",
            )
            .await;
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            assert_eq!(server.pushes(&device), pushes, "no row pushes for heartbeats");
            server.wire(&device).bytes["live"]
        };
        // Four heartbeat rounds a minute (15 s tick), engine → room only;
        // the room then fans each out to every subscribed phone.
        let before_min = before * 4;
        let after_min = after * 4;
        eprintln!(
            "heartbeat bytes/min for {N} running chats: before {before_min} B (rows), after {after_min} B (live)"
        );
        assert!(after > 0 && after * 5 < before, "after {after} B vs before {before} B");
    }

    #[test]
    fn terminal_projection_preserves_native_receipts_and_control_state() {
        let now = Utc::now();
        let native = Session {
            chat_id: "chat".into(),
            device_id: "device".into(),
            status: SessionStatus::Working,
            started_at: Some(now),
            updated_at: now,
            running_subagents: 0,
            background_tasks: Vec::new(),
            last_completed_turn: Some("previous-turn".into()),
            last_turn_outcome: None,
            terminal_activity: None,
            waiting: None,
            blocked_on_wait: false,
        };
        let activity = TerminalActivity {
            terminal_id: "pty".into(),
            updated_at: now,
            report: ProgramStatus {
                id: "worker".into(),
                state: ProgramState::Blocked,
                kind: Some(ProgramInputKind::Permission),
                app: None,
                progress: None,
                title: None,
                message: Some("Approve?".into()),
            },
        };
        let later = now + chrono::Duration::minutes(2);
        let rows = project(
            "device",
            std::slice::from_ref(&native),
            &[("chat".into(), activity.clone())],
            later,
        );
        assert_eq!(rows[0].status, SessionStatus::Working);
        assert_eq!(rows[0].activity_status(), SessionStatus::AwaitingInput);
        assert_eq!(rows[0].last_completed_turn, native.last_completed_turn);
        assert_eq!(rows[0].updated_at, later);
        assert_eq!(rows[0].terminal_activity.as_ref().unwrap().updated_at, now);
        assert_eq!(
            project("device", &[native.clone()], &[], later),
            vec![native]
        );
        let rows = project("device", &[], &[("chat".into(), activity)], later);
        assert_eq!(rows[0].status, SessionStatus::Idle);
        assert_eq!(rows[0].last_completed_turn, None);
    }
}

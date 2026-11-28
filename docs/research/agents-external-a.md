# External agent orchestration: Open SWE and Gas Town

Sources read at [langchain-ai/open-swe](https://github.com/langchain-ai/open-swe) `fbd7914` (2026-10-23) and [gastownhall/gastown](https://github.com/gastownhall/gastown) `ef70b0b` (2026-10-20). Paths are relative to each repo.

The two take opposite approaches. Open SWE is a hosted service: a LangGraph thread is the unit of work, Postgres holds the state, and Slack/GitHub/Linear are the surfaces people use. Gas Town is local and built around the CLI: tmux sessions running Claude/Codex, and a git-backed issue ledger ("beads") that holds every piece of state. Gas Town assumes agent sessions are disposable and the ledger is the truth.

## Open SWE

**Topology.** Each thread is one agent conversation with a persistent sandbox. A thread becomes a *coordinator* the first time it calls `start_async_task`. That call creates a `Task`, and each *worker* is a separate thread with its own checkpoints (`openswe/tasks/store.py`: `Task`, `TaskMembership`, `TaskDelegation`). The coordinator gets three tools: `task_status`, `message_task_thread` and `control_worker`, which can cancel a worker (`openswe/tasks/service.py`). Workers cannot delegate further, so the tree is one level deep. When a worker needs a sibling, it asks the coordinator. When a worker run ends, its last message is delivered to the coordinator automatically, truncated to about 16k chars, through `prompts/tasks/finished.md.jinja`. The coordinator is told not to poll and to end its turn so the result can wake it (`prompts/tasks/role.md.jinja`). Worker output is wrapped in `<untrusted-worker-output>` and treated as evidence, not as instructions. The prompt also says a worker finishing does not mean the request is done; the coordinator has to judge that against the acceptance criteria.

**Planning.** There is no task graph. Planning uses Deep Agents' todo primitives plus an optional plan artifact: a self-contained HTML file in `/workspace/plans` that is mirrored to Postgres `thread_plan`. Humans can leave anchored comments on it (`thread_plan_comment`) and approve it (`openswe/threads/plan_store.py`, `plan_api.py`). To revise a plan, a comment dispatches a new run on the thread.

**Isolation.** Each thread gets one persistent cloud sandbox. LangSmith is the default provider; the code is in `openswe/sandboxes/`. **All workers in a task share the coordinator's mutable sandbox.** The prompt asks agents to coordinate file ownership and says plainly that this is "not an isolation boundary" (`role.md.jinja`). The agent opens PRs itself (`tools/open_pull_request.py`). An experimental merge queue exists but does not promote to the target branch yet (`docs/MERGE_QUEUE.md`).

**Memory.** State is the LangGraph checkpoint, and runs checkpoint every step with `durability="async"` (`openswe/dispatch.py`). Compaction is Deep Agents' `SummarizationMiddleware`, wrapped as "conversation offloading" (`middleware/conversation_offloading.py`). The original `state["messages"]` stay intact and the summary is kept alongside them, so later readers such as the review scout can read the full steering history (`review/author_guidance.py`). Long-lived memory comes from user instructions the agent saves (`tools/save_user_instructions.py`), per-repo review style profiles (`review/styles.py`), and `AGENTS.md` files. Those files are loaded automatically when a read touches their subtree (`mda/rt/subdir_agents.py`). Sometimes a thread can't take new activity, for example after the runtime migration. In that case the thread gets a *successor* that inherits its metadata, and the old thread records `succeeded_by` (`threads/succession.py`).

**Steering and human-in-the-loop.** One dispatch function handles every trigger. By default it uses `multitask_strategy="interrupt"`: a follow-up message halts the active run and resumes it with the new message, with progress preserved by checkpoints. Background triggers can choose `enqueue` instead (`dispatch.py`). Messages that arrive mid-run are injected before the next model call (`middleware/check_message_queue.py`). The steer/run race was modelled in TLA+ (`docs/tla/SteerRace.tla`). Approval gates are narrow. Pushes that touch `.github/workflows/` are fingerprinted and need a Slack or dashboard approval (`middleware/workflow_push_guard.py`, `threads/workflow_approval.py`). There are also Slack human-review and "expedited review" cards for small PRs (`openswe/human_review/`, `openswe/expedited_review/`). Notification rule: only the agent that owns a Slack thread posts in it. Background work hands events to that owner with `wake_thread_owner` or `note_for_thread_owner` (`AGENTS.md`).

**Triggers and context.** Work can come from the dashboard, Slack mentions and DMs, GitHub issues and PR comments, Linear comments, and cron schedules (`openswe/schedules/`, `jobs/`). A thread can subscribe to event-log rows such as CI `check_run` (`webhooks/event_subscriptions.py`) and can schedule its own wake-up (`tools/schedule_thread_wakeup.py`). Sandbox *monitors* tail a command through a filter and wake the thread when there are matches (`monitors/`). `/baby-sit` watches a PR's CI and reruns only flaky jobs where there is evidence for it (`baby_sit.py`).

**Failure handling.**
- Every run sets a completion webhook. A reconcile sweep cancels runs stuck in `pending` after the webhook fails to fire (`reconcile.py`).
- `RepairOrphanedToolCalls` inserts a synthetic error result for any tool call cut off by a cancel or sandbox death. Without it, the provider rejects the thread permanently (`middleware/repair_orphaned_tool_calls.py`).
- Each model call has a timeout. A subagent `task` call is retried on transient HTTP errors, while context-length errors go back to the model (`mda/rt/model_calls.py`, `mda/rt/task_retry.py`).
- `ModelCallLimitMiddleware` caps steps per run, and hitting the cap posts to Slack (`middleware/notify_step_limit.py`).
- An unreachable sandbox is reported to the user and never silently replaced (`middleware/sandbox_circuit_breaker.py`).
- **Wake budgets.** Self-scheduled wakeups and monitor wakes are capped at 10 per *human-message generation*, and monitors at 50 events or 24 hours. The counters reset only when a person speaks, so an idle thread can't keep spending (`threads/wake_budget.py`, `monitors/budget.py`).

## Gas Town

**Topology.** A *Town* (`~/gt`) contains *Rigs* (one per repo). The *Mayor* is the user-facing coordinator agent. *Polecats* are workers with a permanent identity and short-lived sessions. Each rig has a *Witness* that monitors its polecats and a *Refinery* that runs its merge queue. Across all rigs, a *Deacon* patrols, and it dispatches *Dogs* for maintenance. The unit of work is a **bead**, an issue ID like `gt-abc12`. You assign work with `gt sling <bead> <rig>`, which puts the bead on a polecat's **hook** (`README.md`, `internal/cmd/sling*.go`). The core rule is the *Propulsion Principle*: "If you find something on your hook, YOU RUN IT." The agent doesn't ask for confirmation (`docs/concepts/propulsion-principle.md`). Agents talk through typed mail stored as beads: `POLECAT_DONE`, `MERGE_READY`, `MERGED`, `MERGE_FAILED`, `REWORK_REQUEST`, `RECOVERED_BEAD` (`docs/design/mail-protocol.md`). Real-time pokes use `gt nudge`. A polecat finishes with `gt done`, which pushes its branch, submits an MR, clears its hook and kills its own session.

**Planning.** Plans are beads: epics with child beads and dependency edges between them. A *Convoy* bundles beads to track progress, and `gt convoy create --from-epic` walks the epic's children breadth-first (`docs/concepts/convoy.md`). Stage-launch runs Kahn's algorithm over the DAG to compute waves. The ConvoyManager feeds the next ready bead as blockers close, triggered by events with a 5-second response, and a stranded-work scan runs every 30 seconds as backup (`docs/design/convoy/mountain-eater.md`). Multi-step procedures are *Formulas* (TOML), instantiated as *Molecules*. Steps can be ephemeral ("wisps", read inline at prime time) or "poured" into checkpointed sub-beads (`docs/concepts/molecules.md`). Operators override behaviour through per-role *directives* (markdown) and per-step *formula overlays* with `replace`, `append` or `skip` modes, without changing code (`docs/design/directives-and-overlays.md`).

**Isolation.** Each polecat gets its own git worktree and branch, `polecat/<name>/<issue>@<suffix>`. The worktree survives session cycling and is retired only after the Refinery confirms the merge. The Refinery runs a Bors-style bisecting batch queue with verification gates. On a rebase conflict it sends a `REWORK_REQUEST` (`docs/concepts/polecat-lifecycle.md`). *Integration branches* gather an epic's children: later waves spawn from the integration branch, and the whole epic lands on main as one merge (`docs/concepts/integration-branches.md`).

**Memory.** The ledger holds the state; agent context holds none. A polecat has three layers with separate lifecycles. Its *identity* (agent bead, CV, mailbox) is permanent. Its *sandbox* (worktree) lasts for one assignment. Its *session* (context window) can end after any step (`polecat-lifecycle.md`). "No explicit handoff payload is needed. The beads state IS the handoff." A new session re-orients with `gt prime --hook` and `bd mol current` (`docs/design/polecat-lifecycle-patrol.md`). A PreCompact hook saves state before compaction. `gt handoff` voluntarily restarts a session with the bead hooked. `gt seance` finds earlier sessions from `.events.jsonl` and can ask a predecessor questions (`internal/cmd/seance.go`).

**Human-in-the-loop.** Escalation is routed by severity: `gt escalate -s MEDIUM|HIGH|CRITICAL` creates an escalation bead that goes Deacon, then Mayor, then *Overseer* (the human). Each tier either resolves it or forwards it. Delivery routes per severity are configured: mail, email, SMS or Slack webhook. Escalations nobody acknowledges within 4 hours are re-escalated with the severity bumped, up to 2 times (`docs/design/escalation.md`).

**Context and triggers.** It is mostly local. Triggers are the CLI, mail, hooks and patrol loops. Context is injected per runtime through Claude `settings.json` hooks, Copilot JSON hooks, or a startup nudge for runtimes without hooks (`docs/HOOKS.md`). There is a cross-town federation, *Wasteland*, over DoltHub.

**Failure handling.**
- **Operating states:** Working, Idle, Done, Stalled (stopped mid-work) and Zombie (finished but failed to exit). The Witness handles each (`polecat-lifecycle.md`).
- **Heartbeats:** session heartbeats are self-reported (`working|idle|exiting|stuck`) and go stale after 3 minutes (`internal/polecat/heartbeat.go`).
- **Respawn limits:** respawns are counted per bead (`internal/witness/spawn_count.go`). The *Mountain-Eater* marks a bead `blocked` plus `mountain:skipped` after 3 failures, and the convoy keeps working around it ("Float over Integer").
- **Second-order monitoring:** Witnesses watch the Deacon.
- **Admission control:** a scheduler caps concurrent polecats to protect rate limits (`docs/design/scheduler.md`).

## Vocabulary worth borrowing

- **Hook:** the work an agent must run on startup.
- **Propulsion:** start immediately, don't announce yourself.
- **Handoff / seance:** a session restart, and asking a predecessor session questions.
- **Convoy:** tracked batch of work.
- **Integration branch.**
- **Refinery:** the merge queue as a dedicated role.
- **Witness:** a per-project lifecycle monitor.
- **Escalation severity and staleness.**
- **Stalled vs Zombie.**
- **Identity/Sandbox/Session split.**
- **ZFC ("Zero Framework Cognition"):** Go code transports and agents decide (`docs/design/plugin-system.md`).
- **"No agent holds the thread":** the epic is the thread, and each check rediscovers state fresh (`mountain-eater.md`).
- From Open SWE: **coordinator/worker** roles, **wake budget per human-message generation**, **thread succession**, **untrusted worker output**, and **"worker finished ≠ goal met"**.

## Mistakes to avoid, from their own docs

- **Gas Town conflated identity, sandbox and session.** Nuking a polecat destroyed its history, and finished sessions went back into the reuse pool (`polecat-lifecycle.md`).
- **Gas Town's mechanical feeder re-slung failing beads endlessly** before skip-after-N existed (`mountain-eater.md`).
- **Gas Town has three heartbeat stores that diverge.** This caused false "stuck" escalations, so its rule is never to declare an agent stuck from one signal; cross-check tmux activity first (`docs/concepts/heartbeats.md`).
- **Gas Town materialised every step as a database row.** That produced about 6k rows/day, which led to the root-only wisps change (`molecules.md`).
- **Gas Town had no override path.** Crew posted GitHub reviews nobody wanted, which motivated directives and overlays.
- **Open SWE's shared sandbox for parallel workers** relies on prompt discipline for isolation. Gas Town's worktree per worker is the safer default.
- **Open SWE's interrupted tool calls** wedged threads permanently until the synthetic-result repair. Lost completion webhooks left threads busy forever until the reconcile sweep.

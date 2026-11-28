# External agents digest B: Microsoft ArgusAgent and Cursor Projects

Researched 2026-10-23. Argus was read from source: `github.com/microsoft/ArgusAgent`, shallow clone at `fdfeb71` (2026-10-16). It is public and synced from the `lbx154/Argus` dev preview. Paths below are relative to that repo. The Cursor section comes from public docs, the changelog, and the forum. There is no Cursor source, so internals are inferred from release notes.

## 1. ArgusAgent ("persistent, reviewed autonomy")

A local Python daemon that drives existing CLIs: Codex, Claude Code, Cursor CLI, Copilot, Pi, and others. It doesn't ship its own model loop. Argus "takes the Driver's seat" and leaves the harness to the CLIs (`README.md`).

**Topology.** The hierarchy is `Operator → Project → Mission → Role → provider session/turn` (`docs/CORE_CONCEPTS.md`). There are four fixed roles, and each has a ban on what it may do (`README.md`, `argus/core/role_config.py`):
- Manager is the front door and owns stage transitions.
- Planner queues the next work and writes no code.
- Engineer does the work but can't declare it done.
- Reviewer is read-only and returns `done/continue/blocked/replan_requested`.

The unit of work is a Mission, which is a backlog row in `backlog.jsonl`. A supervisor claims one Mission, runs the roles in rounds, then "settles" it (`argus/life/supervisor/_mission_execution_settlement.py`). Parallel children are "teammates". They take tasks from a file-locked task board, where a claim succeeds only if the task is pending and all its dependencies are done (`argus/team/task_board.py`). A daemon thread, the Curator, owns teammate process lifetimes. The lead sets only a target `width`, plus `running/draining` (`argus/team/pool.py`). The width is clamped so one provider slot always stays free for the lead. That rule came from a real starvation incident documented in the code.

**Planning.** The Planner writes a dependency DAG of Missions, and the backlog schedules them topologically (`argus/life/memory.py:943`). Each Mission carries objective, scope, acceptance check, non-goals, owned paths, and dependency edges. A Reviewer challenge goes to the Manager, which picks one of `keep | revise | replace | ask_operator` by authority level (`argus/manager/plan_challenge.py`). `/plan` is a preview-only outline that waits for operator confirmation before anything is queued (`argus/manager/plan_mode.py`).

**Isolation.** Weak by default. The workdir is "an ownership boundary, not a sandbox" (`integrations/agent-skills/argus-runtime-orchestration/SKILL.md`). Codex `workspace-write` sandboxing is opt-in, and its stated invariant is that builders can never write Argus's own state, so they can't edit their own gate (`argus/core/sandbox.py`). The Reviewer can validate inside a no-network, read-only Docker container (`docs/ROLE_SESSIONS_AND_SKILLS.md`). Git worktrees are used only for self-maintenance Missions, and one is removed only if all its work is committed (`argus/life/supervisor/_mission_execution_runtime.py:64`). Merging always stays a human decision: Reviewer `done` only makes a change "eligible for an ordinary operator decision" (`docs/FEATURES.md:362`).

**Memory.** Four layers (`docs/ARGUS_MEMORY.md`):
- Execution: `events.jsonl`.
- Working: the per-Mission `frontier.json`, `CHECKPOINT.md`, and handoffs.
- Curated: Wiki facts, Skills for procedures, and experience capsules.
- Operator: an `operator_context.jsonl` ledger of directives, preferences, and revocations.

The rule is that durable truth lives in state files and never in a transcript. Provider threads are disposable. Role sessions "roll" and rotate after 6 turns, after 120k input tokens, or on a branch, objective, or model change. On rotation, a small capsule is re-injected: inspected paths, latest decisive output, and a checkpoint pointer, never a transcript (`docs/ROLE_SESSIONS_AND_SKILLS.md`). The Manager rotates at a 16k-token watermark with a handoff of at most 12 KiB (`docs/manager-session-capacity.md`). Skills are given to roles as ordered paths (project → vertical → global) and are never injected as bodies. The doc's line on this is "A wrong Skill is worse than no Skill." When operator context is full, new writes fail loudly rather than silently dropping active instructions.

**Scoping.** A Project is one workdir plus `~/.argus-skill/projects/<id>/`, with its own Wiki, Skills, backlog, and Missions (`docs/PROJECTS.md`). True parallel work means separate Projects. Workdirs must not overlap.

**Human in the loop.** Three autonomy modes: `cautious`, `pragmatic` (default), and `autonomous`. The default asks only about credentials, spend, irreversible or outward-facing actions, and acceptance-boundary changes. Questions show up in a "Needs you" queue. Steering goes through an exactly-once operator inbox: SQLite, leases, frozen decisions, and receipts (`docs/operator-inbox-delivery.md`). Surfaces are a TUI, a web UI, and Telegram/Feishu bots with `/add /status /nudge /backlog`.

**Integrations.** Only Telegram and Feishu. There's no Slack, Linear, Notion, or GitHub trigger layer. Argus is the long-running worker, and an outer agent is expected to poll it.

**Stuck and loop handling** (the strongest part):
- `frontier.json` labels each round's outcome (`artifact_improved`, `unchanged_failure`, `expanding_regression`, and so on) and counts `unchanged_failure_streak` (`argus/core/task_frontier.py`).
- A persisted replan-streak guard stops filtered-replan livelock from surviving a restart (`memory.py:973`).
- Failures are grouped into experiment "families", so rephrased retries of the same failing idea still trip a breaker (`_subagent_family_failures.py`).
- After an orchestration crash, a circuit breaker holds dispatch until the code changes (`argus/life/runtime_failure_circuit.py`).

**Mistakes they record** (`docs/failure-modes-and-fixes.md`, `docs/system-audit.md`): settling for finishing instead of achieving, ceremony, local hill-climbing, and over-defensive gates. In their words, gates "produce work that passes checks". There are also 2,277 exception handlers and a "simplification plan" to delete machinery. Borrow the authority boundaries, not the bureaucracy.

## 2. Cursor Projects + Cloud Agents

Projects launched in beta on 2026-09-10 ([blog](https://cursor.com/blog/projects), [changelog](https://cursor.com/changelog/projects), [docs](https://cursor.com/docs/agent/projects)). It builds on subscriptions, `/goal`, and cloud subagents from 2026-08-19 ([changelog](https://cursor.com/changelog/08-19-26)).

**Topology.** The user chats with a coordinator that "doesn't write code itself… because it delegates rather than executes, it is never blocked". It starts workers, which are Cloud Agents on their own VM and branch, and "thousands" of them in parallel. Every worker is a normal, openable chat that the user can talk to directly. Steering features from the [Cloud Agents release notes](https://cursor.com/docs/release-notes/cloud-agents):
- Coordinator messages are delivered into a worker's running turn rather than queued (week of Aug 31).
- The coordinator can switch a worker's model (Sep 21).
- Agents can message their parent and any @-mentioned agent, and read its transcript (Oct 5).

Subagent nesting is capped. Only the main agent and its direct children can spawn ([subagents docs](https://cursor.com/docs/subagents)). A failed spawn returns the real reason, such as "nesting limit" (Sep 14).

**Planning.** Not documented as a structure. The coordinator plans in chat or in files. A forum user's top request is "turn every request into a task list… keep track of waiting on user" ([forum, Oct 21](https://forum.cursor.com/t/feedback-on-projects-tasks-being-forgotten-remote/175600)), which suggests there is no durable task ledger.

**Isolation.** Each worker gets a VM and a branch. Local subagents can get git worktrees, and "changes stay on each subagent's branch until the parent merges". Workers run in the environment that holds the code. Using a repo, environment, or machine outside the Project needs an approval card naming it, and approved ones go into a revocable allow-list (Oct 12). Merge approvals show the exact commit subject and message that will land (Sep 7). Agents subscribe to the PRs they open and drive CI to green (`/autopilot`).

**Memory and scoping.** "Shared context" is a set of files synced across every cloud and local machine in the Project. Agents write research, codebase learnings, and user preferences there, and cloud workers inherit the coordinator's Context (Sep 14). A Project groups a workspace repo, a coordinator model, chats (existing cloud chats can be dragged in), rules, Context, and subscriptions. Inside a session, compaction is ordinary summarization, and forum threads show it misfiring ([compaction thread](https://forum.cursor.com/t/compaction-not-happening-soon-enough/149490)).

**Human in the loop.** The coordinator is marked unread only when it actually messaged you (Sep 7). Approval cards appear for machines and merges, and there's iOS remote control (Oct 6). The web project board links agents from coordinator files.

**Integrations and triggers.** "Subscriptions" can watch a Slack channel, PR or CI events, or a schedule, and a "Listening" pill lists them. Wake-ups are de-noised: no wake on repeated green CI, the agent's own pushes, or label edits, and quiet turn-ends replace filler replies (Aug 31). A CI subscription on `main` fires once and then closes (Sep 7). Linear, Jira, and GitHub can launch agents through inline options like `pool=` and `sh=t`.

**Failure handling, mostly fixed after users hit it:**
- Calls stuck as "running" (Sep 14).
- Queued runs released after 1 hour.
- Stuck builds failed after 9 hours.
- MCP rate-limit backoff without loops (Oct 5).

There is no documented stuck-agent detector. Users report 12-hour stalls (forum link above).

**Mistakes to avoid** (from the forum):
- Handoffs lose detail because workers get only a brief plus shared context, and token use "exploded" ([forum, Sep 19](https://forum.cursor.com/t/projects-has-not-been-a-good-experience/172364)).
- A local dispatch landed in the wrong checkout. The Project view showed "completed", and the access was visible only deep in the trace ([forum, Sep 20](https://forum.cursor.com/t/cursor-project-local-agent-initially-accessed-a-different-local-repository-than-the-project-repository/172432)).
- Two workers on one checkout get no edit coordination at all ([forum, Oct 19](https://forum.cursor.com/t/project-coordinator-with-local-agents/175337)).
- "Long-running mode" was removed from the web picker (Sep 21), replaced by `/goal`, subscriptions, and Projects.

## Borrowable vocabulary

From Argus: Mission, settle, frontier, checkpoint, capsule, Needs you, nudge, Curator, width and draining, `blocked` as a first-class verdict, OWN vs REFERENCE skills. From Cursor: coordinator and worker, shared context, subscriptions with a Listening pill, approval card, allowed list, `/goal`, `/autopilot`, `/in-cloud`.

# Agents

An **Agent** is a long-lived orchestrator scoped to one or more projects. You
give it a directive; it plans tasks, runs each in a worker chat (its own git
worktree, or a folder on another device), checks the results, and reports.
Design and rationale:
[`docs/plans/2026-10-24-agents.md`](plans/2026-10-24-agents.md).

## Pieces

| Piece | Where | Notes |
| --- | --- | --- |
| Agent row | registry kind `agents` (`zeron_proto::agents::AgentRow`, `crates/doc/src/registry/agents.rs`) | Synced to every device. Per-field LWW, so two devices changing different settings both keep their change. |
| Coordinator chat | an ordinary top-level chat, `AgentRow.chat_id` | Runs in the home folder for the Agent's whole life. Its harness compacts as usual. |
| Workers | side chats of the coordinator | One per task attempt. By default, a fresh `zeron/<name>` worktree of the task's project (`create_chat` `worktree`). With `device`, a projectless side chat on that device: no checkout is copied, and an optional `cwd` is a folder that already exists there. |
| Home folder | `{store}/agents/<id>/` on the host | `AGENTS.md` / `CLAUDE.md` (generated; notes below the marker are kept), `MEMORY.md`, `directives.md`, `topics/`, `scratch/`, `journal/`, `ledger.json`, `inbox.json`. A git repository: the engine commits after every coordinator turn and its own writes. |
| Task ledger | `ledger.json` (`zeron_proto::agent_ledger`) | Engine-owned: tasks, dependencies (no cycles), attempts (capped), check results. |
| Needs you | `inbox.json` (`zeron_proto::agents::InboxItem`) | Decisions from `ask_human`: a question and two to four options. At most one is open. It shows as a card at the `ask_human` call in the coordinator's transcript (desktop and iOS), with a button per option and a typed answer; there is no separate list. See "Needs you" below. |

Host-side logic is `crates/engine/src/agents.rs` (`AgentHost`, wired by
`AgentHubs::with_agents`), with `agents/home.rs` (folder, instructions, git,
journal) and `agents/brief.rs` (briefing, state block, notes).

## Lifecycle

1. **Create** (`CreateAgent`, on the host): validates the name, limits and
   projects (all on the host device), writes the home folder, creates the
   coordinator chat (projectless, cwd = home, titled with the Agent's name),
   writes the row, and with a `directive` queues it as the coordinator's
   first run.
2. **Directives.** The host appends what the user tells the coordinator to
   `directives.md`, verbatim and dated, as each message is handed to the
   agent (`DocHost::on_user_delivery` → `AgentHost::user_delivered`): a
   message from any client (with the names of attached files), the first
   directive, and each `ask_human` answer (`Chose: "<option>" for
   "<question>"`). Once per message id (`.directive-messages.json` in the
   home), with a `Directive received` journal line. Not recorded: Zeron's own
   prompts (wakes, pushed replies, briefings, save / recovery / refresh
   notes) and messages another chat's agent sends with `send_message`; the
   coordinator may add a note for an instruction that arrived another way.
3. **Briefing.** Every fresh harness session of a coordinator (its first turn,
   a lost resume, a provider switch) starts with a briefing put in front of the
   prompt by `SessionsEngine` (`set_agent_briefing`): who it is, the core
   rules, and a state block (settings, open tasks with their workers, open
   questions) built from the ledger and inbox. The transcript keeps only what
   the user sent.
4. **Work.** The coordinator uses its tools (below). Each worker's final
   message comes back as a pushed reply (`[Reply from Zeron chat …]`,
   `docs/agent-mcp.md` "Pushed replies"), so the coordinator ends its turn
   instead of polling.
5. **Upkeep after each coordinator turn** (the Agent watcher follows the
   merged session rows): commit the home folder; read the chat's context usage
   and, at 75 % or more, ask the coordinator once to save memory; when a turn
   ends at under 60 % of the previous turn's usage (from at least 40 %), treat
   it as a compaction and re-brief it with the state block. Harnesses that
   report no usage (Cursor) get neither note; their briefing still covers
   fresh sessions.
6. **Settings** (`UpdateAgent`, any device): name, icon, tint, projects,
   coordinator/worker config, autonomy, limits, connectors, state. The host
   regenerates `AGENTS.md` when the settings it depends on change. Archiving
   archives the coordinator chat. Paused Agents get no upkeep notes and
   `start_worker` refuses. `icon` is a name from
   `zeron_proto::agents::look::ICONS` (60 Solar Linear icons, bundled on
   desktop in `crates/ui/assets/agent-icons` and on iOS as `agent-<name>`
   template images) or free text such as an emoji; `tint` is a
   `look::TINTS` key. Clients draw the icon over a wash of the tint and fall
   back to the initial for a name they don't have. The New Agent sheet (the
   tile beside the name) and Settings → Icon and colour set both.
7. **Renaming.** An Agent and its coordinator chat have one name: the Agent
   row, the Agent tab and the chat's title all show it. Renaming either
   renames both in one registry write (`RegistryDoc::update_agent` with a
   `name`, `RegistryDoc::rename_chat_with_agent` for the chat's `RenameChat`
   / the phone's `rename_session`), from any device and with the host
   offline. The name is held to `validate_name` (trimmed, not empty, at most
   60 characters, no control characters) on either path; other chat titles
   have no such limit. The host follows the registry: it rewrites
   `AGENTS.md` ("You are <name>, a Zeron Agent", notes below the marker
   kept), journals `Renamed from … to …`, and commits. The live coordinator
   session is not told; it reads the new name at its next fresh session or
   re-briefing. A client that writes the chat title alone (an older build) is
   put right by the host, which retitles its Agents' coordinator chats to
   the Agent's name (`reconcile_agent_names`): the name wins. The gestures
   are the session ones. Desktop: double-click the Agent's sidebar row,
   Rename in its right-click menu (which offers Rename and Copy only: an
   Agent's row is not a session to pin, archive or delete), `/rename` in its
   chat, double-click the name in the Agent tab, or Settings → Name; all
   edit in place. iOS:
   Rename… in the Agent row's long-press menu, in the coordinator chat's ⋯
   menu, and Settings → Name.

## Coordinator tools

Listed only when the MCP server speaks for an Agent's coordinator chat
(`AgentForChat` at server start; the row is re-read on every call).

| Tool | Does |
| --- | --- |
| `agent_status` | Settings, open tasks, ready tasks, running workers, and the decision waiting on the user if one is open. |
| `task_create` / `task_update` / `task_list` | Edit and read the ledger. `check` is a shell command the engine runs in the worker's folder. |
| `start_worker` | Checks limits (state, width, attempts, dependencies) first. Without `device`, creates a side chat in a fresh worktree of the task's project (`reply: push`; `base` selects the ref; `cwd` is rejected). With `device` (id or name), creates a projectless side chat on that device and does not send a project, worktree, or base (`device` with `base` is rejected; `cwd` is sent only when the caller passed one, and is not checked on the Agent's machine). The brief is `zeron_proto::agents::worker_brief`. Then records the attempt. A lost race archives the new chat. A device-targeted worker skips the overlapping-paths warning. Harness and model are checked on the device `create_chat` resolves. In the `chatControl` policy group. |
| `verify_task` | `AgentVerify` on the Agent's host. When the worker chat is on that host and its cwd exists there, runs the task's check with `sh -c` in that cwd (20 min timeout, stdout and stderr tail kept). When the chat is on another device, calls `AgentRunCheck` there (`targetDeviceId`) so that device runs the same check in the chat's own folder. A device that does not answer is recorded as a failed check naming the device. Records the result on the attempt. |
| `finish_task` | Ends the live attempt with a verdict; sending a task back with no attempts left blocks it. |
| `ask_human` | A decision only the user can make: `question` and `options` (two to four, required; fewer is refused and the tool says to ask in a normal message). `AgentAsk` plus a `NotifyUser` banner. The result starts `[prompt <id>]`, which is how transcripts tie the card to its inbox item. |

## Needs you

An Agent reads "Needs you" only while an `ask_human` prompt is open
(`AgentRow.open_questions`, published by the host) or its coordinator turn is
itself waiting on input. No task status produces it: `review` and `blocked`
are Board columns.

The host (`AgentHost` in `crates/engine/src/agents.rs`) closes a prompt when:

- the user picks an option or types an answer on the card (`AgentAnswer`),
  which reaches the coordinator as a steer starting `Answer to your question`;
- the user sends any message to the coordinator chat after it was asked
  (`DocHost::on_user_send`; messages Zeron writes in the user's role, such as
  worker replies, wakes and the answer steer, do not count);
- the coordinator asks again (the new prompt replaces it);
- the Agent is refreshed (the new chat has no card to answer).

All but the first set `answeredAt` with `superseded` (`message`, `question`,
`refreshed`, `notAChoice`) and no `answer`, so an older client's "open" test
agrees. `AgentAnswer` on a closed prompt is refused.

Once per engine run, for each Agent it hosts, the host applies the same rules
to what is already in `inbox.json`: prompts without options, all but the
newest open one, ones with no card in the current coordinator transcript, and
ones the user has written past are closed. Each is logged and written to the
journal ("Closed an unanswered question (…)").

Clients draw the card from the transcript's `ask_human` call
(`zeron_proto::agent_messages::asked_human`) and its state from the inbox
(`zeron_proto::agents::prompt_card`), which they follow with
`WatchAgentDetail` while the coordinator's transcript shows: the desktop in
`crates/ui/src/transcript/ask_card.rs`, the phone in
`crates/mobile/src/layout` (`PromptFollow`, `Content::Ask`).

## RPCs

In `crates/rpc/src/agent_methods.rs`. Registry-backed (any device):
`ListAgents`, `WatchAgents`, `AgentForChat`, `UpdateAgent`. Host-owned and
relay-forwardable with `targetDeviceId`: `CreateAgent`, `AgentDetail`,
`WatchAgentDetail` (a frame per ledger, inbox or memory change), `AgentLedger`,
`AgentVerify`, `AgentAsk` (`question`, `options`; a `taskId` from an older
caller is ignored), `AgentAnswer`, `AgentDirective`, `ReadAgentMemory`,
`WriteAgentMemory` (relative `.md` paths inside the home only).

`AgentRunCheck` is relay-forwardable to the device that hosts the worker chat
(`targetDeviceId`). That device must host the chat. It runs the task's stored
check with `sh -c` in the chat's own cwd (the same 20 minute timeout and
output tail) and returns `CheckResult`. Any other cwd is refused. It is not a
general remote shell. `AgentVerify` on the Agent's host is the caller: the
home and the ledger stay there. If the device does not answer, the host
records a failed check that names the device.

## Not built yet

Connectors on every harness (`RunRequest.extra_mcp`), subscriptions (schedule,
PR/CI, Slack, Linear), engine-enforced autonomy gates beyond the instructions
(merges go through the coordinator's own tools today), reviewer workers, a
synced ledger for offline viewing, iOS, and Claude Code / Codex compaction
tests. See the plan's PR list.

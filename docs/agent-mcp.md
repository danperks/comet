# Agent MCP

Upstream injects Zeron's own MCP server (`zeron mcp`, see [mcp.md](mcp.md))
into every run the host engine drives: `drive_run` sets `RunRequest.mcp` to a
server named `zeron` with `ZERON_IPC_PORT`, `ZERON_CHAT_ID` and
`ZERON_DEVICE_ID`, and each driver (Claude, Codex, ACP, Pi, Cursor, opencode)
renders it in its own dialect. Title runs never carry it. Forge adds opt-outs
on top of that and extends the server with its own tools.

## Opting out

`crates/engine/src/agent_mcp.rs::filter` runs right after upstream stamps
`RunRequest.mcp` and clears it when:

- `ZERON_AGENT_MCP=0` (or `false`/`off`/`no`) is set in the engine's
  environment, which switches injection off everywhere.
- The device's agent tool policy (below) switches it off (`inject: false`)
  or lists the run's harness in `disabledHarnesses`.

## Injected vs hand-run

The server treats itself as injected when `ZERON_CHAT_ID` is set (upstream's
`Origin::chat_id`), which is what upstream's injection always sets and a
server a person runs from a terminal normally lacks.

## Zeron's own tools

Upstream's tools ([mcp.md](mcp.md)) are listed first, then ours from
`crates/mcp/src/agent_tools/` (one file per tool). The engine side of each
lives in `crates/engine/src/agent_rpc.rs` (+ `agent_rpc/`), routed from
`EngineRpc::handle`; method names are in `crates/rpc/src/agent_methods.rs`.

| Tool       | Engine calls                     | Effect                                                                                     |
| ---------- | -------------------------------- | ------------------------------------------------------------------------------------------ |
| `open_url` | `OpenUrl {url, target?, chatId}` | The desktop UI on the chat's host device opens it (`WatchOpenUrl`): in-app browser or system browser. |
| `notify_user` | `NotifyUser {title, body, urgency?, sessionId}` | A desktop banner on the host (`WatchNotifyUser`) and on the user's other devices via the registry (`WatchAgentNotify`). |
| `search_chats` | `SearchChats {query, spaceId?, includeArchived?, limit?, hitsPerChat?}` per host device (`targetDeviceId`) | Chats whose title or messages contain every term, with `read_chat` offsets. |
| `sleep` | `Sleep {chatId, durationMs? \| untilMs?, reason?, wakePrompt?, cancel?, untilChats?}` | The chat's host holds a wake time, and with `untilChats` also watches those chats; at that time, or when one of them ends a turn, a new turn starts with a wake prompt (carrying that chat's last message). |
| `agent_status`, `task_create`, `task_update`, `task_list`, `start_worker`, `verify_task`, `finish_task`, `ask_human` | `AgentDetail`, `AgentLedger`, `AgentVerify`, `AgentAsk` (+ `create_chat`, `NotifyUser`) | An Agent coordinator's tools, listed only for a coordinator chat. See [`docs/agents.md`](agents.md). |
| `secure_input` | `SecureInput {chatId, label, prompt, envVar, envFile?, command?}` (blocks) | The user types a secret into a masked field; the host writes it to a dotenv file and/or runs one command with it. The agent gets the path and exit status only. |
| `set_workspace` | `SetChatWorkspace {chatId, spaceId?, path?}` | The chat moves to a project (created from the folder when missing) and folder on its host; the next turn runs there. |
| `unlock_computer_use` | `ComputerUnlock {chatId, holderId, reason}` (blocks) | Asks the user, on the host's desktop, to approve computer use for this chat; opens the four tools below. |
| `computer_screenshot` / `computer_act` / `computer_apps` / `computer_wait` | `ComputerScreenshot` / `ComputerAct` / `ComputerApps` / `ComputerWait {chatId, …}` | Look at and drive the host's desktop (approved chats only). Screenshots arrive as MCP image blocks. |

`open_url` accepts only http(s) URLs with a host. `target` (alias `where`) is
`internal` or `external`; omitted, the UI follows the user's "Open links in
Zeron" setting. In-app needs macOS/Linux and an open session to host the
browser panel (it opens in the currently active session's panel); otherwise
the system browser is used. With several windows open, one opens it.

`notify_user` validates locally (title ≤ 80 and body ≤ 240 characters,
truncated with an ellipsis; no control characters; `urgency` `normal` or
`high`) and defaults the chat a click opens to the caller's. The engine drops
an identical title and body within 30 s, publishes the ping to its own UI, and
writes it to the registry row `agentNotify/latest` (field `event`, one JSON
object so LWW never mixes two pings). Each desktop app shows its engine's
pings and relayed pings from other devices (skipping its own device's echo and
anything older than two minutes) through `ui::notify::post`, gated only by the
desktop-notification setting: the agent asked for attention, so the
background-only rule does not apply. `high` also plays the input-request sound
when that sound is on. iOS does not follow the relay yet.

`search_chats` sends the same `SearchChats` to this device's engine and, with
`targetDeviceId`, to every other device hosting a candidate chat (12 s each),
then merges newest first. Each engine scans only the chats it hosts, newest
first, for at most 8 s (`truncated` when it stops early), reading transcripts
without opening them (the live handle if one is cached, else the stored
snapshot plus unacked updates). A message matches when it contains every term
(quoted runs are one term) across its text and tool-chip lines; a title
matches the same way. Messages are counted like `read_chat` counts them
(continuations folded), and each quoted match carries the `offset` that makes
`read_chat` return it as the newest message. A device that does not answer is
listed in `unreachableDevices` and its chats can still match by title
(`transcriptUnavailable`). It is in the `chatHistory` policy group.

An agent points the user at a chat by writing `[title](zeron-chat:<chat id>)`
in its reply. Desktop and iOS render that as a clickable link and open the
chat. The id is the one `list_chats`, `search_chats`, `get_chat`,
`read_chat`, `create_chat`, or `whoami` returns. The sidebar's
`zeron://open/chat/…?workspace=` copy-link is for sharing outside the app;
agents do not build one, because the workspace locator is not in the tool
results. The same instruction is part of the server's `initialize` text, and
of the descriptions of the tools that return a chat id.

`sleep` needs `ZERON_CHAT_ID`. The server parses the duration grammar (`30s`,
`2h`, `1h30m`, a bare number is seconds) or `until` (RFC 3339, a local
timestamp, epoch ms) and sends `durationMs`/`untilMs`; the engine resolves the
wake time against its own clock (1 s to 7 days) and replies with prose telling
the agent to end its turn. One sleep per chat: a second replaces the first.
Sleeps live in `{store}/sleeps.json` (identity-scoped, beside the docs) and
survive restarts; the first overdue wake after boot waits 5 s. A due sleep is
removed and persisted before delivery, then queued as a `Steer` command with no
message id, so the ledger steers it into a live turn or starts a new one from
the chat row. Any user-authored send (a `Run`, a typed `Steer`, a queued row
draining) cancels the chat's sleep silently through the doc host's user-send
hook. `WakeNow` delivers the promised wake early; `ListSleeps` / `WatchSleeps`
report the pending list. All four are relay-forwardable (the host holds the
timer). The desktop app follows its own engine's `WatchSleeps`: a sleeping chat
shows "Sleeping · wakes in …" with the reason and a Wake now button under the
last transcript row, and a delivered wake prompt draws as a "Woke after …"
badge. Chats hosted on another device get the badge but no trailer yet; iOS
shows neither (the raw prompt is a user message there).

**Waiting on chats.** `sleep` also takes `untilChats` (ids, prefixes or exact
titles; `zeron mcp` resolves them). The record keeps each chat's session row
from when the wait began (`ChatWait.baseline`: the row from before this
connection's last send to it, else the engine fills in the current row;
`neverRan` marks a chat the caller just created). The scheduler follows the
merged session rows (local runs plus other devices' registry rows) and ends
the sleep when any of those chats ends a turn: it moved past the baseline and
came to rest idle, awaiting input, errored or interrupted
(`zeron_proto::chat_wait::TurnWatch`, the rule `wait_for_turn` uses; stale
rows never count). The wake prompt names the chat and appends its last message
(the last assistant message after the last user message, from its last tool
call on, capped at 8,000 characters, read for up to 10 s while the transcript
catches up with the row) as a delivered reply. Without `durationMs`/`untilMs`
the backstop is two hours, after which the agent is told the chat has not
finished. The rest is a normal sleep: one per chat, cancelled by the user's
next message, listed by `ListSleeps`.

**Pushed replies.** `ExpectReply {chatId, from: ChatWait}` asks the host of
`chatId` to deliver `from`'s next finished turn into `chatId` as a `Steer`
starting `[Reply from Zeron chat …]` (`chat_wait::reply_prompt`; the desktop
transcript draws it as "Reply from **name**"). `zeron mcp` sends it after
`send_message` / `create_chat` with `reply: push`, the default when the server
speaks for a chat, with the recipient's row from before the send so a turn
that ends before the watch lands still counts. A chat may await any number of
replies (`{store}/reply_watches.json`). They are not the chat's sleep: the
user typing does not cancel them. Archiving the waiting chat drops its watches;
archiving the chat being waited on delivers "was archived before it finished"
to everyone waiting on it (sleeps included). A reply not delivered within 24 h
is replaced by a note that Zeron stopped waiting. `ExpectReply` is
relay-forwardable like `Sleep`.

`secure_input` needs `ZERON_CHAT_ID`, a live turn, and a chat folder (not the
Home `~` marker). The server validates the metadata (label ≤ 80, prompt ≤ 600
characters, a shell-safe `envVar`, at least one of `envFile`/`command`) and
calls `SecureInput`, which parks a request in the engine's `SecureInputHub` and
publishes it (metadata only) on `WatchSecureInput`. The desktop app draws the
chat's open request under its last transcript row: label, reason, what Zeron
will do, a masked field (its own key handler, no undo/draft/copy path; the
value sits in a zeroizing buffer and shows as dots) and Provide / Decline.
It also posts a banner and plays the input sound. The answer goes back over
`SubmitSecureInput {chatId, requestId, secret | declined}`, a direct RPC that
never touches the command ledger, a doc, the registry or the journal; it is
parsed by hand so no error can quote the value. The host then writes
`ENV_VAR="…"` into the dotenv file (inside the chat folder, no `..`, walked
with `O_NOFOLLOW`, replaced atomically at 0600) and/or runs the command with
`/bin/sh -c` in the chat folder with the variable set, output discarded, 10
minute limit, its process group killed afterwards. The request fails when the
user declines, the turn ends (checked every 500 ms), or 30 minutes pass.
`SecureInput`, `SubmitSecureInput` and `WatchSecureInput` are
relay-forwardable, so a relayed submit crosses the edge device room inside the
RPC frame (TLS, but the relay sees the frame). The app follows only its own
engine, so requests from chats hosted on another device are not shown yet; iOS
has no prompt (it would need to follow `WatchSecureInput` with
`targetDeviceId` for the host and submit with a secure text field).
`crates/engine/tests/it/secure_input.rs` checks that the value reaches its
destinations and nowhere else: not the reply, transcript, registry row, any
file under the data dir, or anything logged at TRACE.

`set_workspace` needs `ZERON_CHAT_ID`. `project` (id, path or name, resolved
like `create_chat`'s) becomes `spaceId`; `path` is an absolute folder on the
host (`~/` expands, no `..`, must exist). The engine refuses chats hosted on
another device and projects owned by one. With only a path, the project is the
one at that folder or its linked worktree's checkout root, created when
missing (upstream's claim logic). With a project, a path inside it is kept (a
subfolder or worktree), else the project root is used. The registry row gets
`cwd` and `spaceId` in one write, and the chat's remembered run config is
pointed at the new folder so engine-built turns (steer fallbacks, sleep wakes)
run there too. The turn that called the tool is not interrupted and keeps its
folder. The harness session is not carried over: resume is cwd-scoped, and
Claude Code cannot resume a session from another folder (no fallback in the
native driver), so the next turn is a fresh agent session, exactly as after
upstream's `setChatCwd`. The reply says so and points the next session at
`read_chat`.

Computer use (`crates/engine/src/computer_use.rs`, `agent_rpc/computer.rs`,
`crates/mcp/src/agent_tools/computer.rs`) needs `ZERON_CHAT_ID`. All five
tools are always listed; at start the server locks the four acting tools
(`Gate::lock`) and opens them only if `ComputerUseStatus {chatId}` says the
chat is already approved. `unlock_computer_use` (a reason is required, ≤ 600
characters) calls `ComputerUnlock`, which returns at once for an approved chat
and otherwise needs a live turn: it parks a request on the engine's
`ComputerApprovals` and blocks until the user answers, the turn ends (checked
every 500 ms), or 10 minutes pass. The desktop app follows `WatchComputerUse`
(open requests and approved chats) and draws an Approve / Deny panel under the
chat's last transcript row, plus a banner and the input sound; an approved chat
shows "Computer use approved" with Revoke instead.

Approval is granted only by the user at the host. There is no RPC for it: the
panel's buttons call `zeron_engine::computer_use::approve_from_desktop` /
`deny_from_desktop` / `revoke_from_desktop`, Rust functions that reach only an
engine running in the same process as the UI. The IPC socket (which the
agent's own shell can dial), the relay and `zeron mcp` have no path to them,
and the generic `InputRequested` / `respond_to_input` flow is not used (an
agent with chat control could answer that itself). A window attached to an
engine in another process (a headless daemon) shows the request but cannot
answer it. Approvals are per chat, device-local in `{data_dir}/computer-use.json`
(no doc or registry field), and last until revoked; one approval covers the
chat's subagents and later sessions. The engine checks it again on every
`ComputerScreenshot` / `Act` / `Apps` / `Wait`, independent of the MCP gate.

Acting batches take an advisory desktop lease under the server's holder id
(`mcp-<pid>`): another agent's live lease makes `computer_act` refuse with the
alternatives, `computer_wait` parks until it frees, and a lease lapses after
60 s idle. The server sends `ComputerRelease` when stdin closes if it ever
acted. None of the computer methods are relay-forwardable. The
`computer_{probe,drive,live,roundtrip}` engine examples exercise a real
desktop; only `computer_probe` is read-only.

`lift_images` (in `agent_tools/mod.rs`) turns `structuredContent.images[]
{data, mimeType}` into MCP image blocks.

## Agent tool policy

Per device, in `{data_dir}/agent-tools.json` (`AgentToolPolicy`,
`crates/proto/src/agent_tools.rs`), read and patched with
`GetAgentToolPolicy` / `SetAgentToolPolicy` (relay-forwardable via
`targetDeviceId`). No Settings UI yet. Missing fields take their defaults:

| Field               | Default | Effect                                                                                           |
| ------------------- | ------- | ------------------------------------------------------------------------------------------------ |
| `inject`            | `true`  | Keep upstream's injected `zeron mcp` on runs at all.                                              |
| `disabledHarnesses` | `[]`    | Harness ids whose runs never get it.                                                              |
| `chatHistory`       | `true`  | `list_chats`, `get_chat`, `read_chat`, `search_chats`.                                            |
| `chatControl`       | `true`  | `create_chat(s)`, `send_message(s)`, `wait_for_turn`, `interrupt_chat`, `respond_to_input`, `archive_chat`. |
| `computerUse`       | `true`  | The five computer-use tools. On lists them; each chat still needs the user's approval. |

`chatControl` is on by default because upstream injects its server precisely
so a chat's agent can spawn and drive side chats (upstream itself refuses
nested side chats).

The engine reads `inject`/`disabledHarnesses` when starting each run. The
injected server reads the groups once at start (2 s timeout; defaults if the
engine does not answer), hides disabled groups from `tools/list`, refuses them
by name with a message naming the switch, and drops upstream's chat-control
guidance from its `instructions` when `chatControl` is off. Changes land on
the next agent session.

A `zeron mcp` run by hand (no `ZERON_CHAT_ID`) ignores the policy and lists
every upstream tool, exactly as upstream does, plus our tools.

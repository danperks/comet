//! RPC methods behind Zeron's own agent tools (re-exported from [`crate::methods`]).

/// Ask this device's UI to open a web URL.
/// `{ url, target?: "internal"|"external", where?, chatId? }` → `OpenUrlEvent`.
/// Not relay-forwardable: it acts on the UI of the engine you are dialed into
/// (for an injected `zeron mcp`, the chat's host device).
pub const OPEN_URL: &str = "OpenUrl";
/// Stream of `OpenUrlEvent`: the latest request first (generation 0 before
/// any), then one frame per request. The desktop UI subscribes.
pub const WATCH_OPEN_URL: &str = "WatchOpenUrl";
/// Ping the user: a desktop banner on this device plus a registry relay to
/// their other devices. `{ title, body|message, urgency?, sessionId|chatId? }`
/// → `NotifyUserResult`. Identical title+body within 30s is debounced. Not
/// relay-forwardable (an injected `zeron mcp` dials the chat's host).
pub const NOTIFY_USER: &str = "NotifyUser";
/// Stream of this engine's accepted `NotifyUserEvent`s: the latest first
/// (generation 0 before any), then one frame per ping. The desktop UI shows
/// them as banners.
pub const WATCH_NOTIFY_USER: &str = "WatchNotifyUser";
/// Stream of the latest ping relayed through the synced registry, from any
/// device (same `NotifyUserEvent` shape; the current value first).
pub const WATCH_AGENT_NOTIFY: &str = "WatchAgentNotify";
/// Search the titles and transcripts of the chats this device hosts
/// (relay-forwardable: `targetDeviceId` picks the device).
/// `SearchChatsRequest` → `SearchChatsResult`.
pub const SEARCH_CHATS: &str = "SearchChats";
/// Park the chat until a wake time, replacing any pending sleep on it
/// (relay-forwardable: the chat's host holds the timer and runs the wake).
/// `{ chatId, durationMs? | untilMs?, reason?, wakePrompt?, cancel?,
/// untilChats?: [ChatWait] }` →
/// `SleepResult`. The engine resolves the wake time against its own clock.
pub const SLEEP: &str = "Sleep";
/// Deliver another chat's next finished turn into this chat as a pushed reply
/// (relay-forwardable to `chatId`'s host, which holds the watch and runs the
/// delivery). `{ chatId, from: ChatWait }` → `ReplyWatch`.
pub const EXPECT_REPLY: &str = "ExpectReply";
/// Bring a pending wake forward to now: the agent gets the wake it was
/// promised, early (relay-forwardable). `{ chatId }` → `SleepResult`.
pub const WAKE_NOW: &str = "WakeNow";
/// Pending sleeps on this device, soonest first (relay-forwardable).
/// `{}` → `{ sleeps: [SleepRecord] }`.
pub const LIST_SLEEPS: &str = "ListSleeps";
/// Stream of `{ sleeps: [SleepRecord] }`: the current list first, then one
/// frame per change (relay-forwardable).
pub const WATCH_SLEEPS: &str = "WatchSleeps";
/// Ask the user for one secret the model never sees, then write it to a
/// dotenv file in the chat's folder and/or run one command with it in the
/// environment. `SecureInputRequest` (with `chatId`) → `SecureInputResult`,
/// after the user answers (blocks; fails when the turn ends, the user
/// declines, or 30 minutes pass). Relay-forwardable to the chat's host.
pub const SECURE_INPUT: &str = "SecureInput";
/// The trusted UI's answer to a pending request: `{ chatId, requestId, secret }`
/// or `{ chatId, requestId, declined: true }` → `{ accepted }`. Relay-
/// forwardable, and never routed through the command ledger or any other
/// persisted path: the secret exists only in this call and the host's memory.
pub const SUBMIT_SECURE_INPUT: &str = "SubmitSecureInput";
/// Stream of pending `SecureInputPrompt`s on this engine (metadata only): the
/// current list first, then one frame per change. Relay-forwardable.
pub const WATCH_SECURE_INPUT: &str = "WatchSecureInput";
/// Move a chat to one of its host's projects and/or an absolute folder there
/// (relay-forwardable to the host). `{ chatId, path?, spaceId? }` →
/// `SetChatWorkspaceResult`. The running turn keeps its folder; the next one
/// runs in the new folder with a fresh harness conversation.
pub const SET_CHAT_WORKSPACE: &str = "SetChatWorkspace";
/// Desktop permissions, displays, the lease holder and whether `chatId` is
/// approved for computer use. `{ chatId? }` → `{ permissions, ready, blocked,
/// displays, approved, holder }`. Not relay-forwardable (none of the computer
/// methods are: they drive the engine you dialed, which for an injected
/// `zeron mcp` is the chat's host).
pub const COMPUTER_USE_STATUS: &str = "ComputerUseStatus";
/// Ask the user to approve computer use for a chat, and learn who else is
/// driving. `{ chatId, reason, holderId? }` → `ComputerUnlockStatus`. Returns
/// at once for an approved chat; otherwise parks a request on the host's
/// desktop UI and blocks until the user answers there, the turn ends, or 10
/// minutes pass. There is deliberately no RPC that grants approval: only the
/// desktop UI in the host's own process can (`computer_use::approve_from_desktop`).
pub const COMPUTER_UNLOCK: &str = "ComputerUnlock";
/// Park until the desktop lease is free for the caller or the timeout
/// passes. `{ chatId, holderId?, timeoutMs? }` → `ComputerWaitResult`.
/// Requires an approved chat.
pub const COMPUTER_WAIT: &str = "ComputerWait";
/// Hand the desktop lease back. `{ holderId }` → `{}`.
pub const COMPUTER_RELEASE: &str = "ComputerRelease";
/// A PNG of a display, optionally cropped. `{ chatId, displayId?, region? }`
/// → `ComputerShot`. Requires an approved chat.
pub const COMPUTER_SCREENSHOT: &str = "ComputerScreenshot";
/// Run a batch of desktop actions, then screenshot the result.
/// `{ chatId, holderId?, actions, displayId?, settleMs? }` →
/// `ComputerActionOutcome`. Requires an approved chat; an acting batch takes
/// the desktop lease under `holderId`.
pub const COMPUTER_ACT: &str = "ComputerAct";
/// Running apps and their windows, in screenshot pixels.
/// `{ chatId, displayId? }` → `{ apps: [ComputerApp] }`. Requires an approved
/// chat.
pub const COMPUTER_APPS: &str = "ComputerApps";
/// Stream of `ComputerUseState` (open approval requests and approved chats):
/// the current value first, then one frame per change. The desktop UI draws
/// the approval prompt from it.
pub const WATCH_COMPUTER_USE: &str = "WatchComputerUse";
/// This device's `AgentToolPolicy` (relay-forwardable). `{}` → policy.
pub const GET_AGENT_TOOL_POLICY: &str = "GetAgentToolPolicy";
/// Patch this device's policy (relay-forwardable).
/// `AgentToolPolicyPatch` → the saved `AgentToolPolicy`.
pub const SET_AGENT_TOOL_POLICY: &str = "SetAgentToolPolicy";
/// An injected `zeron mcp` server saying its agent connected to it.
/// `{ chatId, run }` → `{}`; `run` is the run id the engine put in the
/// server's environment (`McpServer::RUN_ENV`). The engine restarts an agent
/// session it does not hear this from. Not relay-forwardable: the server
/// dials the engine that hosts its chat.
pub const MCP_CONNECTED: &str = "McpConnected";

// ── Agents (docs/plans/2026-10-24-agents.md) ─────────────────────────────────

/// Create an Agent hosted by the addressed device (relay-forwardable): home
/// folder, coordinator chat, registry row, and an optional first directive.
/// `CreateAgent` params → `AgentRow`.
pub const CREATE_AGENT: &str = "CreateAgent";
/// Change an Agent's settings (a registry write; any device).
/// `{ agentId, patch: AgentPatch }` → `AgentRow`.
pub const UPDATE_AGENT: &str = "UpdateAgent";
/// Reorder non-archived Agents (a registry write; any device).
/// `{ agentIds: [string] }` → `{ agents: [AgentRow] }`.
pub const REORDER_AGENTS: &str = "ReorderAgents";
/// `{}` → `{ agents: [AgentRow] }` (registry).
pub const LIST_AGENTS: &str = "ListAgents";
/// Stream of `{ agents: [AgentRow] }` (registry).
pub const WATCH_AGENTS: &str = "WatchAgents";
/// `{ chatId }` → `{ agent: AgentRow | null, reason? }`: the Agent a
/// coordinator chat belongs to. `reason` says why not, for a chat that used
/// to be one or runs in an Agent's home folder.
pub const AGENT_FOR_CHAT: &str = "AgentForChat";
/// `{ agentId }` → `AgentDetail` (relay-forwardable to the host).
pub const AGENT_DETAIL: &str = "AgentDetail";
/// Stream of `AgentDetail` frames (relay-forwardable).
pub const WATCH_AGENT_DETAIL: &str = "WatchAgentDetail";
/// `{ agentId, op: LedgerOp }` → `{ task, summary }` (relay-forwardable).
pub const AGENT_LEDGER: &str = "AgentLedger";
/// Run a task's acceptance check from the Agent's host and record it.
/// `{ agentId, taskId }` → `CheckResult` (relay-forwardable to the Agent's
/// host; blocks). A worker on that host is checked locally. A worker on
/// another device is checked there via [`AGENT_RUN_CHECK`].
pub const AGENT_VERIFY: &str = "AgentVerify";
/// Run a task's stored acceptance check in a worker chat's own folder.
/// `{ chatId, command, cwd? }` → `CheckResult` (relay-forwardable with
/// `targetDeviceId`; blocks). The device must host the chat. `cwd`, when
/// sent, must be that chat's folder; any other folder is refused. The
/// command is the task's check, the same `sh -c` as a local check (20 min,
/// output tail kept). Not a general remote shell.
pub const AGENT_RUN_CHECK: &str = "AgentRunCheck";
/// `{ agentId, question, options }` → `InboxItem` (relay-forwardable): a
/// choice between 2–4 options, shown in the coordinator chat. It supersedes
/// a prompt still open; fewer than two options is refused.
pub const AGENT_ASK: &str = "AgentAsk";
/// `{ agentId, itemId, answer }` → `InboxItem`; the answer goes to the
/// coordinator as the user's message (relay-forwardable). Refused once the
/// prompt is closed (answered, or superseded).
pub const AGENT_ANSWER: &str = "AgentAnswer";
/// `{ agentId, text }`: record a directive and send it to the coordinator
/// (relay-forwardable).
pub const AGENT_DIRECTIVE: &str = "AgentDirective";
/// Replace an Agent's coordinator chat with a new one in the same home
/// folder. The new session is told to read the previous chat; that chat is
/// archived, and worker chats move under the new one.
/// `{ agentId }` → `{ agent: AgentRow, previousChatId, chatId }`
/// (relay-forwardable to the host).
pub const REFRESH_AGENT: &str = "RefreshAgent";
/// `{ agentId, path }` → `{ path, text }` (relay-forwardable).
pub const READ_AGENT_MEMORY: &str = "ReadAgentMemory";
/// `{ agentId, path, text }` → `{}` (relay-forwardable).
pub const WRITE_AGENT_MEMORY: &str = "WriteAgentMemory";

/// The methods above that an agent's `zeron mcp` server calls for Zeron's
/// own agent tools, so the agent-scoped IPC token reaches them
/// ([`crate::agent_allowed`]). One line per method the MCP server calls;
/// `zeron-mcp`'s tests fail when a tool calls one that isn't here. The
/// engine pins the ones that name a chat or an Agent to the caller's own
/// (`agent_rpc::agent_scope`).
///
/// Never here, because they are the person's or the UI's: changing the tool
/// policy (`SetAgentToolPolicy`, which would let an agent switch its own
/// tools on), answering for the person (`SubmitSecureInput`, `AgentAnswer`,
/// `AgentDirective`, `WakeNow`), making or changing an Agent (`CreateAgent`,
/// `UpdateAgent`, `RefreshAgent`), an Agent's memory files, running a check
/// by command (`AgentRunCheck`: the host engine calls it, never a tool), and
/// the watch streams the windows use.
pub const AGENT_TOOL_METHODS: &[&str] = &[
    OPEN_URL,
    GET_AGENT_TOOL_POLICY, // reading only
    MCP_CONNECTED,
    NOTIFY_USER,
    SEARCH_CHATS,
    SLEEP,
    SECURE_INPUT,
    SET_CHAT_WORKSPACE,
    COMPUTER_USE_STATUS,
    COMPUTER_UNLOCK, // asks the person; nothing here grants
    COMPUTER_WAIT,
    COMPUTER_RELEASE,
    COMPUTER_SCREENSHOT,
    COMPUTER_ACT,
    COMPUTER_APPS,
    EXPECT_REPLY,
    AGENT_FOR_CHAT,
    AGENT_DETAIL,
    AGENT_LEDGER,
    AGENT_VERIFY,
    AGENT_ASK,
];

/// Whether `method` is one of [`AGENT_TOOL_METHODS`].
pub fn agent_tool_allowed(method: &str) -> bool {
    AGENT_TOOL_METHODS.contains(&method)
}

#[cfg(test)]
mod tests {
    /// What our tools call is open to agents; what is the person's or the
    /// UI's stays closed. Names, not constants, so the list reads as the
    /// wire does.
    #[test]
    fn agents_reach_the_tools_methods_and_nothing_that_is_the_persons() {
        for method in super::AGENT_TOOL_METHODS {
            assert!(crate::agent_allowed(method), "{method}");
        }
        for method in [
            "SetAgentToolPolicy",
            "SubmitSecureInput",
            "WatchSecureInput",
            "WakeNow",
            "ListSleeps",
            "WatchSleeps",
            "WatchOpenUrl",
            "WatchNotifyUser",
            "WatchAgentNotify",
            "WatchComputerUse",
            "CreateAgent",
            "UpdateAgent",
            "ReorderAgents",
            "ListAgents",
            "WatchAgents",
            "WatchAgentDetail",
            "AgentRunCheck",
            "AgentAnswer",
            "AgentDirective",
            "RefreshAgent",
            "ReadAgentMemory",
            "WriteAgentMemory",
        ] {
            assert!(!crate::agent_allowed(method), "{method}");
        }
    }
}

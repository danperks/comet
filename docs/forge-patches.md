# Forge patches on upstream main

The fork is a linear series of commits on top of `origin/main`, grouped by the `Forge-Patch:` trailer. It was rebuilt on 2026-11-20 on `origin/main` `17d777fa0` as 69 patches, one commit each, and the zgx port has since put 62 commits on top (`docs/forge-desktop-port.md`). On 2026-11-21 the whole series was rebased onto `origin/main` `46f18fe43`, 25 upstream commits later: 132 commits under 88 patch names, the one that wrote this included ([what the rebase changed](#rebased-onto-46f18fe43)). The table below lists the 69 rebuilt patches, each row its bottom commit as it now stands. The rebuild replaced `zeron/strip-cursor-cloud` at `bc422ebff` (fleet 0.2.138.202611182240), which was 363 commits and 136 patch names on merge-base `82a81968e`, with merge commits and three commits that had no trailer.

Every commit carries exactly one `Forge-Patch: <name>` trailer, and there are no merge commits. To change a patch, add a commit with its trailer; the next rebuild folds it in.

How it was built: the old stack was merged with `origin/main` and fixed up until it built and passed its tests. That tree is the end state. It was then cut into one commit per patch by attributing each line that differs from `origin/main` to the patch that last wrote it (`git blame` through the merge, then the trailer of that commit). The tip's tree is byte-for-byte the end state. The commits below the tip were never built on their own, so do not bisect inside the series; bisect upstream, or revert a whole patch at the tip.

## The desktop app

Upstream retired the GPUI desktop (`crates/ui`, commit `fee8cfa1b`) for `apps/zgx`, whose interface is Luau. 74 of the old patches touched `crates/ui`; 24 were nothing else. None of that code is in this series. `docs/forge-desktop-port.md` lists each one with what the user saw, the old files at `bc422ebff`, the RPCs it used, what zgx has today, and 22 port groups in priority order. Engine, client and proto code that only the desktop called is kept where zgx will need it for the port.

## The series, bottom to top

| Patch | What it does | Folded in | Files | Lines |
|---|---|---|---|---|
| `engine-test-binary` | Engine integration tests: one test binary |  | 120 | +39800 / -39727 |
| `dev-build` | Build: fast release profile, incremental dev builds, shared worktree targets | `worker-build` | 24 | +1971 / -24 |
| `daemon-log-rotation` | Daemon: events go to the rotating log only, and daemon.log is bounded |  | 3 | +216 / -8 |
| `rpc-stream-cancel` | rpc: cancel an idle legacy stream as soon as its receiver drops |  | 2 | +97 / -11 |
| `selfhost` | Self-host: an AUTH_MODE=none edge, pairing, the fleet's release feed, and zgx on that edge | `fleet-update`, `edge-migrate` | 37 | +3060 / -52 |
| `forge-compat` | Read chats, rows and settings written by Forge engines and earlier Forge builds | `canvas` | 16 | +649 / -11 |
| `forge-import` | engine: import spaces and chats from a Forge workspace |  | 8 | +1054 / -2 |
| `queue-steer` | Queue and steer messages in chats hosted by Forge engines, with Send now on iOS | `ios-send-now` | 10 | +382 / -23 |
| `forge-prs` | PR badges for chats hosted by Forge engines |  | 13 | +534 / -1 |
| `origin-prs` | prs: pull request state for origin.cursor.com remotes |  | 6 | +625 / -5 |
| `pr-state` | engine: PullRequestState answers a PR's state with the host's gh; iOS marks PR links with it | `markdown-chips`, `ios-pr-marks` | 11 | +860 / -13 |
| `pr-watch-load` | Change requests: ask GitHub only about a PR URL the chat already has |  | 5 | +516 / -80 |
| `sync-backoff` | sync: back off from HTTP sync endpoints the edge can't serve |  | 5 | +638 / -0 |
| `registry-seed-chunks` | registry: seed a wide row in ops under the server's size cap |  | 2 | +117 / -14 |
| `chat-gap-refetch` | sync: don't re-download a checkpoint that already left rows parked |  | 3 | +150 / -1 |
| `tail-preview` | chat2: bounded transcript preview on /tail |  | 4 | +246 / -4 |
| `chat-open` | Chat open: the opening tail is cached and painted first, one open gate per chat | `open-tail-prewarm`, `bounded-open`, `doc-open-per-chat` | 13 | +793 / -44 |
| `sync-liveness-beats` | sync: registry liveness beats and batched chat2 rows on the wire |  | 24 | +1591 / -108 |
| `registry-row-store` | registry: per-row persistence, cold archived chats, scoped derive |  | 14 | +2653 / -65 |
| `client-room-deltas` | client: persist chat rooms as appended Loro deltas, not whole-doc rewrites |  | 4 | +860 / -51 |
| `phone-sockets-on-demand` | Phone sockets: rooms only while viewed; stale-only tail catch-up |  | 19 | +2102 / -119 |
| `idle-load` | Idle load: ACP session/load bounds a silence, diff-sync rests in proportion to its cost | `acp-load-idle`, `diff-sync-load` | 3 | +172 / -19 |
| `agent-mcp` | Agent MCP: a kill switch for the injected server, and a session without Zeron's tools is restarted | `harness-mcp-health`, `child-guard` | 19 | +1690 / -12 |
| `agent-tool-policy` | engine: per-device agent tool policy |  | 12 | +751 / -0 |
| `open-url` | Agent tool: open_url, through a shared agent hub |  | 14 | +688 / -1 |
| `notify-user` | Agent tool: notify_user, debounced and relayed through the registry |  | 24 | +1421 / -0 |
| `search-chats` | Agent tool: search_chats over the transcripts this device hosts |  | 15 | +1246 / -0 |
| `sleep` | Agent tool: sleep, with a persisted wake timer; iOS shows and skips sleeping chats |  | 30 | +2523 / -8 |
| `secure-input` | Agent tool: secure_input hands a secret to the host, never to the model |  | 16 | +2081 / -0 |
| `set-workspace` | Agent tool: set_workspace moves a chat into a project or folder |  | 17 | +808 / -0 |
| `screen-share` | Screen share: capture, the wire format, P2P media, host opt-in, remote control, iOS viewer | `capture`, `screen-wire`, `ios-screen-share-overhaul`, `ios-screen-share-fold-mode`, `desktop-remote-control` | 69 | +23483 / -2 |
| `computer-use` | Agent tool: approval-gated computer use | `computer` | 34 | +7259 / -2 |
| `mcp-servers` | User-configured MCP servers for every harness, with sign-in through the engine |  | 27 | +9318 / -59 |
| `slack-links` | Slack: permalink previews through a Slack MCP server, thread pills, open in the Slack app on iOS | `link-previews`, `slack-pills`, `ios-slack-links` | 14 | +1360 / -5 |
| `agents` | Agents: long-lived Agents that coordinate chats | `agent-message-lines`, `agent-row-sleep`, `ios-agent-working`, `ios-agent-live-activity` | 89 | +18741 / -155 |
| `agent-icons` | Agents: an icon and a colour for each Agent |  | 136 | +1829 / -0 |
| `running-subagents-card` | Running sub-agents under the latest message |  | 30 | +836 / -31 |
| `side-chats` | Session list: side chats under their parent chat |  | 10 | +231 / -21 |
| `turn-recovery` | Turn recovery: hand back a swallowed prompt, Continue after Stop, revival and stall handling | `revival-progress`, `stuck-turn-watchdog`, `resume-queue-thaw` | 17 | +1659 / -16 |
| `provider-resume` | Resume a turn the provider connection killed |  | 13 | +1791 / -17 |
| `archive-stop` | engine: archiving a chat stops it |  | 6 | +521 / -5 |
| `cancelled-send-marker` | Stop-cancelled sends read as not sent, with Send again |  | 4 | +69 / -6 |
| `next-turn-config` | Engine: a provider or model picked mid-turn applies on the next turn |  | 33 | +982 / -38 |
| `chat-titles` | engine: re-title chats every turn or every few turns |  | 18 | +1355 / -80 |
| `plan-view` | Plan write-ups that survive into the doc |  | 20 | +1776 / -0 |
| `acp-plan-diagnostics` | harness: ACP plan updates and stderr diagnostics survive the turn |  | 2 | +267 / -14 |
| `grok-turn-errors` | Surface Grok turn errors and compact rejected history |  | 5 | +239 / -4 |
| `cursor-harness` | Cursor: SDK or cursor-agent CLI, CLI sign-in from any device, auth errors, background subagents | `cursor-source`, `cursor-cli-login`, `cursor-auth-errors`, `cursor-background-subagents` | 19 | +1317 / -21 |
| `opus-lock` | Lock chats to Opus 4.8 after Cursor's safety downgrade |  | 4 | +217 / -0 |
| `slash-commands` | Slash commands: each harness's catalog cached across sessions, and iOS's slash menu | `slash-catalog-cache`, `ios-slash-menu` | 11 | +1235 / -41 |
| `voice-providers` | voice: pluggable voice providers behind a driver |  | 15 | +623 / -211 |
| `chat-links` | Links: @-mention chats as zeron-chat links, open them from transcripts, bare URLs in user messages | `chat-mentions`, `user-links` | 22 | +683 / -53 |
| `transcript-density` | engine: account-synced transcript density |  | 9 | +414 / -0 |
| `session-list-sync` | Session list: Organize, Sort and the row switches follow the account | `sidebar-status-dot` | 20 | +1388 / -9 |
| `project-icons` | Project icons: Forge's icon search, served by the engine | `sidebar-project-icon` | 16 | +2986 / -25 |
| `stale-projects` | Remove projects whose folder is gone, keeping their chats archived |  | 7 | +715 / -3 |
| `machines` | Machines: host metrics sampler and history |  | 18 | +4004 / -0 |
| `transcript-import` | engine: import transcripts from Claude Code, Codex and Cursor |  | 26 | +5789 / -0 |
| `ios-app` | iOS app: the fork's signing identity, OTA publish, app icon choice, zeron:// chat links | `ios-identity`, `ios-ota`, `ios-alternate-app-icon`, `ios-deep-links` | 20 | +686 / -9 |
| `ios-host-bridge` | ios: generic JSON host-RPC bridge (unary and streams) and feature hooks |  | 14 | +783 / -1 |
| `ios-widgets` | ios: Live Activities for running sessions, in upstream's widget extension |  | 25 | +2368 / -0 |
| `ios-composer-pills` | ios: the composer pill row |  | 15 | +1361 / -14 |
| `ios-session-ui` | ios: session menu and overview, home header, type scale, first unread, file links | `ios-session-menu`, `ios-session-overview`, `ios-home-header`, `ios-type-scale`, `ios-first-unread`, `ios-transcript-file-links` | 40 | +1437 / -126 |
| `ios-files` | ios: a file browser beside every session |  | 13 | +2681 / -5 |
| `ios-git` | ios: a git sheet with the working diff and history |  | 6 | +1697 / -0 |
| `ios-duo` | ios: Duo panes and chat actions in the Duo navigation bar |  | 11 | +721 / -41 |
| `ios-energy` | ios: energy work in the client and app |  | 32 | +2883 / -116 |
| `ios-bindings` | ios: regenerate the core bindings for the fork's FFI |  | 2 | +18705 / -10905 |
| `forge-docs` | Docs: the patch list and the desktop port inventory |  | 2 | +1731 / -0 |

Order follows dependencies: the test binary and build settings first, then self-hosting, Forge data, sync, the agent tools, Agents, turn and harness behaviour, lists and projects, iOS, and the generated iOS bindings and these docs last.

## Old patch to new patch

| Old patch | Commits | Now |
|---|---|---|
| `engine-test-binary` | 1 | same name |
| `selfhost` | 12 | same name; desktop part port group 0 |
| `capture` | 1 | `screen-share` |
| `computer` | 1 | `computer-use` |
| `screen-wire` | 1 | `screen-share` |
| `agent-mcp` | 5 | same name |
| `open-url` | 4 | same name; desktop part port group 2 |
| `agent-tool-policy` | 3 | same name |
| `transcript-import` | 5 | same name; desktop part port group 19 |
| `notify-user` | 5 | same name; desktop part port group 2 |
| `search-chats` | 3 | same name |
| `sleep` | 6 | same name; desktop part port group 2 |
| `secure-input` | 7 | same name; desktop part port group 2 |
| `set-workspace` | 3 | same name |
| `computer-use` | 4 | same name; desktop part port group 2 |
| `screen-share` | 6 | same name; desktop part port group 14 |
| `mcp-servers` | 7 | same name; desktop part port group 9 |
| `child-guard` | 1 | dropped: upstream `f558b51af` keeps a ledger of agent processes and ends them with the engine |
| `turn-recovery` | 3 | same name; desktop part port group 3 |
| `archive-undo` | 1 | desktop only, not in the series: port group 5 |
| `markdown-chips` | 2 | `pr-state`; desktop part port group 17 |
| `plan-view` | 4 | same name; desktop part port group 12 |
| `chat-titles` | 4 | same name; desktop part port group 18 |
| `ios-deep-links` | 2 | `ios-app` |
| `rpc-stream-cancel` | 1 | same name |
| `tail-preview` | 1 | same name |
| `machines` | 6 | same name; desktop part port group 13 |
| `ios-host-bridge` | 2 | same name |
| `ios-identity` | 2 | `ios-app` |
| `transcript-density` | 3 | same name; desktop part port group 11 |
| `link-previews` | 2 | `slack-links`; desktop part port group 17 |
| `ios-widgets` | 2 | same name |
| `ios-ota` | 1 | `ios-app` |
| `ios-slash-menu` | 1 | `slash-commands` |
| `sync-backoff` | 1 | same name |
| `forge-import` | 2 | same name |
| `chat-mentions` | 2 | `chat-links`; desktop part no port needed |
| `archive-stop` | 1 | same name |
| `sidebar-buckets` | 1 | desktop only, not in the series: port group 7 |
| `sidebar-location` | 2 | desktop only, not in the series: port group 7 |
| `sidebar-rail` | 1 | desktop only, not in the series: port group 13 |
| `sidebar-status-dot` | 2 | `session-list-sync`; desktop part port group 7 |
| `sidebar-activity` | 1 | desktop only, not in the series: port group 7 |
| `project-icons` | 4 | same name; desktop part port group 16 |
| `sound-pack` | 1 | dropped with the GPUI desktop (its sounds were `crates/ui` assets; the render script went with them) (port group 21) |
| `fleet-update` | 1 | `selfhost`; desktop part port group 0 |
| `forge-compat` | 3 | same name; desktop part no port needed |
| `sidebar-remote-icon` | 1 | desktop only, not in the series: no port needed |
| `composer-pills` | 3 | desktop only, not in the series: port group 15 |
| `session-list-sync` | 1 | same name; desktop part port group 7 |
| `forge-prs` | 1 | same name; desktop part port group 4 |
| `activation-focus` | 1 | desktop only, not in the series: port group 5 |
| `archive-cmd-w` | 2 | desktop only, not in the series: port group 5 |
| `sidebar-perf` | 1 | desktop only, not in the series: no port needed |
| `sidebar-inline-pr` | 1 | desktop only, not in the series: no port needed |
| `open-links-setting` | 1 | desktop only, not in the series: no port needed |
| `slash-space` | 1 | desktop only, not in the series: port group 18 |
| `opus-lock` | 1 | same name; desktop part port group 10 |
| `registry-seed-chunks` | 1 | same name |
| `queue-steer` | 1 | same name |
| `new-from-chat` | 1 | desktop only, not in the series: no port needed |
| `queue-send-now` | 1 | desktop only, not in the series: port group 3 |
| `chat-gap-refetch` | 1 | same name |
| `subagent-wait` | 1 | desktop only, not in the series: port group 6 |
| `slack-pills` | 4 | `slack-links`; desktop part port group 15 |
| `edge-migrate` | 1 | `selfhost` |
| `cursor-source` | 1 | `cursor-harness`; desktop part port group 10 |
| `pr-state-colors` | 1 | desktop only, not in the series: port group 4 |
| `draft-chats` | 1 | desktop only, not in the series: port group 16 |
| `cursor-cli-login` | 1 | `cursor-harness`; desktop part port group 10 |
| `cursor-auth-errors` | 4 | `cursor-harness`; desktop part port group 10 |
| `resume-queue-thaw` | 1 | `turn-recovery` |
| `cursor-background-subagents` | 1 | `cursor-harness` |
| `ios-composer-pills` | 6 | same name |
| `ios-session-menu` | 1 | `ios-session-ui` |
| `ios-files` | 1 | same name |
| `stale-projects` | 2 | same name |
| `slash-catalog-cache` | 1 | `slash-commands`; desktop part port group 18 |
| `voice-providers` | 1 | same name; desktop part no port needed |
| `acp-plan-diagnostics` | 2 | same name |
| `device-remove` | 1 | dropped: upstream `91d8a0104` has `removeDevice` and Settings → Devices → Remove (no port needed) |
| `origin-prs` | 1 | same name; desktop part port group 4 |
| `user-links` | 1 | `chat-links`; desktop part no port needed |
| `chat-links` | 1 | same name; desktop part no port needed |
| `ios-pr-marks` | 1 | `pr-state` |
| `sidebar-project-icon` | 1 | `project-icons`; desktop part port group 7 |
| `ios-type-scale` | 1 | `ios-session-ui` |
| `ios-home-header` | 1 | `ios-session-ui` |
| `side-chats` | 1 | same name; desktop part port group 20 |
| `dev-build` | 4 | same name |
| `ios-session-overview` | 3 | `ios-session-ui` |
| `ios-git` | 1 | same name |
| `agents` | 28 | same name; desktop part port group 1, 8 |
| `agent-icons` | 1 | same name; desktop part port group 1, 8 |
| `agent-message-lines` | 1 | `agents`; desktop part port group 6 |
| `ios-transcript-file-links` | 1 | `ios-session-ui` |
| `device-daemon` | 1 | desktop only, not in the series: port group 21 |
| `pr-watch-load` | 3 | same name; desktop part port group 4 |
| `acp-load-idle` | 1 | `idle-load` |
| `diff-sync-load` | 2 | `idle-load` |
| `worker-build` | 3 | `dev-build` |
| `revival-progress` | 1 | `turn-recovery` |
| `bench-scroll` | 1 | desktop only, not in the series: no port needed |
| `sidebar-scroll-cache` | 1 | desktop only, not in the series: no port needed |
| `ios-duo` | 4 | same name |
| `open-chat-trace` | 1 | desktop only, not in the series: port group 21 |
| `open-tail-prewarm` | 7 | `chat-open`; desktop part no port needed |
| `ios-agent-working` | 1 | `agents` |
| `agent-row-sleep` | 2 | `agents`; desktop part port group 21 |
| `ios-slack-links` | 1 | `slack-links` |
| `bounded-open` | 4 | dropped: nothing called it any more; one guard for an open chat is kept in `chat-open` |
| `doc-open-per-chat` | 1 | `chat-open` |
| `ios-agent-live-activity` | 1 | `agents` |
| `stuck-turn-watchdog` | 1 | `turn-recovery` |
| `cancelled-send-marker` | 1 | same name; desktop part port group 3 |
| `ios-send-now` | 1 | `queue-steer` |
| `ios-energy` | 19 | same name |
| `send-interrupts` | 1 | desktop only, not in the series: port group 3 |
| `grok-turn-errors` | 2 | same name |
| `running-subagents-card` | 3 | same name; desktop part port group 6 |
| `canvas` | 31 | removed inside the old stack; the tolerances for its stored rows are in `forge-compat` |
| `provider-resume` | 2 | same name |
| `ios-first-unread` | 1 | `ios-session-ui` |
| `client-room-deltas` | 1 | same name |
| `sync-liveness-beats` | 2 | same name |
| `registry-row-store` | 2 | same name |
| `phone-sockets-on-demand` | 1 | same name |
| `next-turn-config` | 2 | same name; desktop part no port needed |
| `daemon-log-rotation` | 2 | same name |
| `ios-bindings` | 2 | same name |
| `ios-alternate-app-icon` | 1 | `ios-app` |
| `ios-screen-share-overhaul` | 11 | `screen-share`; desktop part port group 14 |
| `ios-screen-share-fold-mode` | 1 | `screen-share` |
| `desktop-remote-control` | 1 | `screen-share`; desktop part port group 14 |
| `harness-mcp-health` | 1 | `agent-mcp` |
| `desktop-perf` | 5 | desktop only, not in the series: no port needed |
| (no trailer) `09a737124` engine records user messages in `directives.md` | 1 | `agents` |
| (no trailer) `09d2bc097` iOS idle auto-archive skips sleeping chats | 1 | `sleep` |
| (no trailer) `6c69dcacb` Cursor discovery probes leave no empty `acp-sessions` | 1 | `cursor-harness` |

## Combined

Patches that changed the same code, or were one feature split by platform, are one patch now. The "Folded in" column above is the full list. The larger ones:

- `screen-share` takes the capture crate, the wire-format crate, remote control and the iOS viewer work (`capture`, `screen-wire`, `desktop-remote-control`, `ios-screen-share-overhaul`, `ios-screen-share-fold-mode`).
- `agents` takes the message lines, the sleeping row, and iOS's working state and Live Activity.
- `cursor-harness` takes the four Cursor patches: SDK or CLI, CLI sign-in, auth errors, background subagents.
- `chat-open` takes `open-tail-prewarm`, `doc-open-per-chat` and what was left of `bounded-open`.
- `turn-recovery` takes `revival-progress`, `stuck-turn-watchdog` and `resume-queue-thaw`.
- `selfhost` takes `fleet-update` and `edge-migrate`.
- `ios-session-ui` takes six small iOS list and transcript patches; `ios-app` takes signing identity, OTA, the app icon choice and deep links.
- `slack-links`, `chat-links`, `slash-commands`, `pr-state`, `idle-load`, `session-list-sync`, `project-icons`, `dev-build`, `queue-steer`, `computer-use` and `agent-mcp` each take one to three patches that were the other half of the same feature.

## Dropped because upstream does it now

- `cancelled-send-marker`, the engine half (dropped in the rebase onto `46f18fe43`): upstream `8c5549ecb` leaves the sends and steers Stop was holding in the queue, paused, where the fork wrote them into the transcript as `Aborted`. Nothing new is written that way, so `write_user_message_with(…, Aborted)` and its `runtime_survival` assertion are gone. The iOS, mobile and zgx halves stay for rows already in chats.
- `child-guard`: upstream `f558b51af` keeps a ledger of agent processes and ends them when the engine dies. `crates/harness/src/child_guard.rs` and its hooks are gone.
- `device-remove`: upstream `91d8a0104` has `Mutate removeDevice` (it refuses this device, cloud devices and online devices) and zgx's Settings → Devices has Remove. The fork's `deleteDevice` and its tests are gone. The iOS Machines sheet still removes a device through the client's own registry write.
- `bounded-open`: `WatchDocMessages {bounded}`, `ReadOlderDocMessages` and `SessionDoc::bound_open_entries` had no caller left in the old stack. Upstream's `window`, `known` and `partPatches` on the same watch do the job. One guard is kept in `chat-open`: no cached opening tail for a chat that is already open.
- `agent-mcp`, the run waiting for the engine's IPC port (`0d53a115d`): upstream has `ipc_port_ready` and `set_no_ipc_port`.
- `phone-sockets-on-demand`, the 60 s idle close of device links: upstream `413382fc7` closes every idle link after 5 minutes. Dropping links on backgrounding is kept.
- `sync-liveness-beats`, the 10 s touch throttle: upstream's `touch_due` writes only rows that are about to expire. Where the edge takes beats, a beat is still sent in place of a row write.
- `diff-sync-load`, `root_watched`: upstream's `watched_whole`.
- `agents`, the Codex tool timeout for Zeron's MCP server: upstream sets `tool_timeout_sec` itself.
- Grok's access modes are upstream's Auto and Full access. The fork's pin to full access is gone.
- `sound-pack`: its sounds were `crates/ui` assets. `scripts/render-cuelume-sounds.mjs` and its `THIRD_PARTY_NOTICES.md` section are gone with them.
- `canvas` was removed inside the old stack. What is left is in `forge-compat`: rows and tool-policy switches of a kind this build no longer reads are kept and ignored, and chat sync skips `canvas/` outboxes that existing stores still hold.

## Clashes with upstream, and what was chosen

- chat2 frames. The fork's `rows` (0x0c) and `attach` (0x0d) collided with upstream's relay layer (`relay` 0x0c, `announce` 0x0d). The fork's frames are now `rows` 0x40 and `attach` 0x41, and the capability is `rows2`. The edge still accepts an old client's attach (0x0d with a boolean `attached`, from a socket that did not ask for the relay layer). Deploy the edge before clients.
- Docs store migrations (`crates/sync/src/store.rs`). Fleet stores are at the fork's version 9, so the fork's 7 to 9 stay where they are and upstream's six follow as 10 to 15. Version 16 creates the fork's tables again with `IF NOT EXISTS`, for a store that an upstream build migrated first. Upstream's tests that roll back "the last N migrations" roll back one more.
- Registry change tracking. The fork's per-row persistence and cold archived chats (client) and upstream's row cache (engine) are both kept, joined at upstream's `touch_row`, `touch_overlay` and `touch_everything`.
- Chat persistence. The engine uses upstream's `snapshot_deltas`; the client's `client-room-deltas` keeps its own `snapshot_updates` table. `ChatPersistence::new_on` is the one fork addition to upstream's persister: an open from a bare thread names its runtime.
- PR watches. The fork's policy (`pr-watch-load`: ask GitHub only about a PR URL the chat already has, re-check open PRs every 4 minutes) sits on upstream's git-event-driven watch and shared cache. Upstream alone asks every 45 s for a branch with no PR. The only caller that passed a URL was the GPUI transcript scan, so on zgx an ordinary chat gets no PR badge until port group 4. Chats stamped by a Forge engine still do.
- Zeron's MCP server. Upstream now serves the tools from the engine process, so the per-call limit for Cursor's 60 s MCP client no longer arrives through the server's environment. It travels with each run's grant (`Harness::mcp_call_limit`, `McpHttpServer::grant_limited`, `Tools::limit_calls`). The stdio fallback still reads `ZERON_MCP_CALL_LIMIT_SECS`.
- Agent tool policy. Upstream's new tools sit outside the fork's three groups and are always offered: `device_stats`, the plugin, template and theme tools, and `run_command`, `command_output`, `stop_command`, `list_commands` (shell commands on any of the person's online devices, which upstream allows only from a full-access chat).
- `chat-titles`: the wait for a harness's own title starts at the agent's first output (upstream's `TitleAfterFirstOutput`), not at run start.
- Edge tests: the fork's `chat-relay.workerd.test.ts` is `chat-rows.workerd.test.ts`; upstream's file of that name is upstream's.
- `scripts/package-linux.sh` forces fat LTO upstream; `ZERON_PACKAGE_FAT_LTO=0` opts out and `scripts/publish-fleet.sh` sets it.
- Phone sockets. The fork's policy stays: a chat has a room only while it is on screen or has sends pending, and `on_background` closes every socket once writes in flight have drained. Upstream's `on_background_idle` (sockets at rest) runs after it and finds little left to do. Upstream keeps a room for every open chat.
- iOS send banners. Upstream shows an offline banner for a send that waits on the phone's own network. The fork has no offline banner (the composer's connection pill says "Phone offline"), so that case shows no banner, and the host is still not blamed.
- iOS `SplitRootController`: the fork's Duo panes are kept and upstream's sidebar hide and show buttons are added.
- Self-hosted desktop. `scripts/selfhost-install-macos.sh` builds and bundles zgx (`zeron-zgx` as `Contents/MacOS/zeron`, the engine as `Zeron Engine`) and needs Zig 0.16. `--edge` is required and `--local` is gone, since zgx has no local-only mode. A `beta` zgx build follows `ZERON_EDGE_URL` for its account calls, the engine it starts and its update feed. Its sign-in and intro screens have not been run against an `AUTH_MODE=none` edge: port group 0.

## Rebased onto `46f18fe43`

Done 2026-11-21 with `git rebase`, so every commit keeps its message, author and trailer. 13 files conflicted. The tip differs from a plain merge of the old tip with `46f18fe43` only in those files, in `runtime_survival.rs`, and in the fixes listed last.

- `RunRequest` has upstream's `code_mode`. The fork's `mcp_generation`, `between_turns` and auto-resume checks in `sessions.rs` sit beside upstream's `code_mode_changed`, and every `RunRequest` the fork builds sets `code_mode: false`.
- `agents`, replayed history: upstream's `format_history_prompt` (which its new recovery prompt also uses) gets its text from the fork's `replay_history`. `drive_run` builds upstream's recovery prompt and then the fork's Agent briefing. The `create_chat` tool description is upstream's with the fork's sentence about chat links.
- `crates/harness/src/acp/mod.rs`: the turn loop selects on both upstream's steer-preempt deadline and the fork's tool-stall watchdog; `provider-resume`'s tail observer runs after upstream's skip of a synthetic cancel chunk.
- `crates/cli`: upstream's `DiscoverModels` and the fork's `ImportForge` are both engine commands.
- `crates/engine/src/registry.rs`: upstream's `CatalogPublisher` and `discover_catalog` with the fork's `command_catalogs`, `skill_catalogs` and `title_frequency`.
- zgx `chat.rs`: upstream now works out a send's configuration before the queue branch and reads `shown_config` in set-config. `forge_opus_lock::pinned` wraps both, so a queued message of a locked chat is pinned too. A queued row goes through `queue_now::method` with upstream's `row_reconfigures`: a row for another agent or model is never steered.
- zgx Luau: `turn_glue` keeps upstream's step line and falls to `SubagentWait.line` when there is nothing to say; `transcript` uses the fork's `bubble()` under upstream's `switch` rows; `model_picker` has both upstream's `say_mark` and the fork's `flag`; `markdown` puts the PR glyph inside upstream's pending-link guard.
- `zeron-v2/.base.json` was blessed again at each commit that touched it, never merged by hand.
- Self-host: `edge/wrangler.selfhost.jsonc` turns on `CHAT_ROOM_WRITE_THROUGH` and `REGISTRY_ROOM_WRITE_THROUGH` (see [Before switching the fleet](#before-switching-the-fleet)), with `edge/test/unit/selfhost-config.test.ts`.
- `Cargo.lock`: the fork's three crates follow the workspace version, 0.3.14.

## Dead code removed

Each of these had no caller left at the tip (checked with a workspace search and `cargo check --workspace --all-targets`).

- `crates/proto/src/harness_list.rs`: only the GPUI harness picker read it.
- `crates/engine/src/transcript_import`: `TimeRange::RECENT`, `OLDER`, `is_older`, and `ParsedMessage::from_text`, `with_parts`.
- `crates/engine/src/change_requests.rs`: `default_branch_ttl` and `DEFAULT_BRANCH_TTL`.
- `crates/engine/src/chat_persistence.rs`: `new_offline`, `build`, `flush_offline` and the test for the offline path.
- `crates/harness/src/cursor`: `with_call_limit` and its test.
- `crates/doc` registry: the fork's `read_kind` deserializer; upstream's cached `parse_row` replaces it.
- `crates/engine` sessions: `IPC_PORT_EXPECTED` and `await_ipc_port`.

Kept although only tests reference them now, because the zgx port will call them: in `zeron-proto` (which zgx links) `open_url::resolve_open_url_target`, `sleep::resolve_wake_at` and `SleepRequest`, `space_icon::best_candidate`, the MCP server `blurb` and `without_status`, `screen::from_permission`; `OPUS_SAFETY_FALLBACK_MODEL_LABEL`; and the engine's screen viewer (`crates/engine/src/screen/view.rs`).

## Tests brought in line with fork behaviour

- `change_requests`: upstream's watch tests watch a known PR URL, and a PR's head must match the checkout's branch.
- `chat_persistence` and `store`: the migration rollback tests step over version 16.
- `chat_client`: the plain hello test expects the fork's `caps` and `attached`.
- `crates/client/tests/relay.rs` (upstream's): each test puts its chat on screen before it expects a room, and "the room closed" is read from the edge's socket count, since a chat with no room reports the network's state.
- `e2e::recover_stale_journal_settles_chips_in_completed_local_entries` (upstream's): flushes the journal it wrote before the engine boots. Upstream's own boot is slow enough for the journal's 1 s idle flush to land first; the fork's is not.
- `zeron-mcp` `a_wait_ends_inside_its_own_runs_call_limit` runs on a tokio runtime.
- `agent_tools`: the "every upstream tool is placed" test lists upstream's new tools and names every unplaced one at once.

## Engine tests

`engine-test-binary` keeps `crates/engine/tests/it/` as one binary. The test files upstream added since the old base are left as upstream has them, each its own binary: `agent_commands`, `agent_lifecycle`, `agents_die_with_engine`, `cloud_attachments`, `cloud_killed_turn`, `cloud_wake_update`, `delete_ends_run`, `launch_agents`, `registry_writes_live`, `restart_hook`, `terminal_query_order`, `warm_start`. Folding them in would turn every upstream change to them into a conflict.

## Tests that fail without the fork's help

Seen failing on `origin/main` `17d777fa0` on the same machine, so not counted against the series:

- `zeron-engine` lib: `chat_persistence` `a_kill_mid_save…`, `device_stats` `collecting_on_this_machine…`, and under load `fs_watch`, `git_service_tests`, `terminals`, `workspace_files` search, `doc_host` `sync_lifecycle`, `plugins_watcher_re_signs`, `spaces` `only_changed_git_inputs`.
- `zeron-engine` integration: `runtime_survival` `a_steer_sent_before_stop_is_cancelled_with_it` and `a_send_right_after_stop_runs_in_a_fresh_runtime` (an Interrupt based on a turn that already ended is superseded; 4 of 4 runs), `e2e` `interrupt_stamps_streaming_entry_aborted`, `local_first` `headless_stop_rpc` and `headless_sign_out`, `terminal_link_p2p` `keystroke_echo`, `workspace_files` `workspace_file_rpcs`.
- `zeron-client` `tests/live.rs` `an_online_launch_dials_as_soon_as_the_network_is_reported`: a 1.4 s deadline that both trees miss when the machine is busy.
- `zeron-sync` `maintenance_yields_to_a_connection_holding_the_database`, `zeron-harness` `timed_out_catalog_probe_is_reaped…` and `http_client_never_proxies_the_loopback_server`: pass alone, fail now and then in a full run.

Checked again on `46f18fe43`, same machine:

- `runtime_survival` `stop_cancels_sends_held_for_the_stopped_turn` fails there on every run: upstream `8c5549ecb` leaves held sends in the queue and the test still waits for the queue to empty. `a_steer_sent_before_stop_is_cancelled_with_it` fails there one run in four, and the same here.
- In a full `--test it` run on a busy machine, `auth` `detect_forgets_an_edge_that_is_no_longer_open`, `local_first` `online_runtime_shutdown…`, `message_queue` `interrupt_bypasses_a_saturated_prompt_command_drain` and `batched_remote_steers…`, `voice_runtime` `remote_cancel_before_prepare…` and `turn_quiesce` `parked_self_continuation…` failed once; each passes run alone.
- Edge `npm run test:workerd`: run as it comes (files in parallel), `device-nudges` "drains 300 queued wakes" fails on `46f18fe43` too, and with the fork's files in the run `chat-rows` "flushes a batch early" (which fails on the old tip as well) and `chat-relay` "drops frames past a runaway client's budget" time out. All 41 files pass one at a time: `npx vitest run -c vitest.workerd.config.ts --no-file-parallelism`.

## Before switching the fleet

- Deploy the edge before any client (the chat2 frame numbers above).
- `CHAT_RELAY_LAYER` is `"1"` in upstream's `edge/wrangler.jsonc` and unset in `edge/wrangler.selfhost.jsonc`, so a self-hosted edge stays on stored rows. Keep it unset while any device runs a build from before the relay layer, and while going back to the previous edge image must stay possible: an edge from before the layer cannot serve a room that holds a relay queue, and upstream allows no older edge code for 14 days after the layer is turned off again.
- The edge now works out a chat room's head and the registry's seq from the rows and stores its copy every five minutes. The previous image reads the stored copy. The self-host config writes the copy on every push (`CHAT_ROOM_WRITE_THROUGH`, `REGISTRY_ROOM_WRITE_THROUGH`), so the previous image can go back on the same volume at any time. `docs/SELFHOST.md`, "Upgrading and going back", has the commands.
- The first start on this series migrates each docs store from version 9 to 16. An older build cannot open the store after that.
- Build machines need Zig 0.16 for zgx. The first zgx build fetches `github.com/zeronsh/zgx` and builds Ghostty.
- The desktop app the fleet gets is zgx without the fork's desktop features. Read `docs/forge-desktop-port.md` group 0 first.

## Known leftovers

- zgx queue rows: mid-turn with an agent that cannot steer, upstream's row action reads "Send now" and the fork's "Send now (interrupt)" icon sits beside it. Both do the same thing in that one case.
- The client's `snapshot_updates` and the engine's `snapshot_deltas` do the same job for different callers. Moving the client onto `append_snapshot_delta` would drop one table.
- Five engine tests that open a terminal can hang at teardown in a full `--test it` run: `device_routing` `target_device_id_routes_over_the_relay`, `terminal_stream_proxies_over_the_relay`, `projectless_terminal_stream_proxies_over_the_relay`, and `m5_repos_diffs_terminals` `rpc_dispatch_for_m5_methods`, `project_actions_run_in_fresh_host_resolved_terminals`. The body passes; the runtime then waits for a `zsh -l` that is blocked in `tcsetattr` on a pty nobody reads any more, and the engine's hang-up is a SIGHUP only. `crates/engine/src/terminals.rs` is upstream's, unchanged; the old stack hung the same way. The one binary starts every engine test at once, which makes the slow shell start more likely. They pass run one at a time (`--test-threads=1`).
- The iOS Machines section on the home screen still has unused code.
- `ios-bindings` is one commit near the top that sets the generated Swift bindings and C header. Regenerate with `scripts/ios/build-core.sh` after changing the core API.

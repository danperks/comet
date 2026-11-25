# Forge desktop port: what the GPUI app had that zgx does not

Upstream retired the GPUI desktop (`crates/ui`, commit `fee8cfa1b`). The desktop is now `apps/zgx`: a Rust
host with the interface written in Luau. When the Forge patch stack was rebuilt on `origin/main` `17d777fa0`
(`docs/forge-patches.md`), every patch kept its engine, client, proto, rpc, harness, MCP, mobile, iOS, edge and
script parts, and its `crates/ui` part was dropped. This file lists those dropped parts so they can be ported.

- 74 of the old stack's 137 patches touched `crates/ui`. 24 were `crates/ui` only and are gone from the series;
  50 keep their other parts. All 74 are listed below.
- 22 port groups (0 to 21), in priority order, in [Port groups](#port-groups). 18 patches need no port.
- Ported so far: groups 0, 1, 2, 3, 4 to 19 and 21, together on one branch on the rebased series.
  The Status column in [Port groups](#port-groups) says what each has left; each patch's entry says how it
  was done. Not started: group 20 (`side-chats`, left out: zgx shows side chats natively).

## Reading the old code

The last tree with `crates/ui` is the old stack's tip, **`bc422ebff`** (`zeron/strip-cursor-cloud`, fleet build
0.2.138.202611182240). Every "Old code" path below is read there:

```bash
git show bc422ebff:crates/ui/src/shell/agents_sidebar.rs
git log --format='%h %s' 82a81968e..bc422ebff --grep='^Forge-Patch: agents$' -- crates/ui   # one patch's commits
git diff 82a81968e bc422ebff -- crates/ui/src/shell/sidebar_buckets.rs                        # against its base
```

`82a81968e` is the upstream commit the old stack sat on. Keep `bc422ebff` reachable (a tag such as
`forge-gpui-last`) before `zeron/strip-cursor-cloud` is retired. The old tests named in the entries are the
best statement of each feature's rules.

## How zgx works, in short

The long version is in [Appendix: zgx for porters](#appendix-zgx-for-porters).

- **Two binaries, one bundle.** `apps/zgx` is a cargo workspace of its own (bin `zeron-zgx`, a git dependency on
  the zgx framework, Zig 0.16 to build on macOS). Built with `--features beta` it is the Zeron app:
  `Zeron.app/Contents/MacOS/zeron`, with the root workspace's engine beside it as `Zeron Engine` and the Luau in
  `Contents/Resources/ui` and `plugins-builtin`. It finds the engine by `ZERON_IPC_PORT`/`ZERON_DATA_DIR`, uses
  one already serving that port, and otherwise starts the bundle's.
- **The interface is Luau; Rust is the only way out.** `apps/zgx/ui` (design system in `ui/ds`, screens in
  `ui/screens`) can reach neither the engine nor the OS. Each Rust module in `apps/zgx/src` has
  `install(cx, host)` and registers what scripts may use: `host.shared("name", v)` (data, read with
  `ui.shared`), `host.async_action` (`ui.call("name", arg):after(ok, err)`), `host.action` (`ui.invoke`),
  `host.function` (`ui.call_sync`). So every port that needs a new engine call is a Rust binding, a Luau
  wrapper and a fixture stub. The one shortcut is the `ENGINE_METHODS` allow-list in `src/settings.rs` for
  settings pages (`settings.engine({ method, params })`).
- **Raw IPC, no shared client.** zgx links `zeron-proto` and not `zeron-client`, `zeron-rpc`, `zeron-doc` or
  `zeron-engine`. `src/engine/rpc.rs` sends `{id, method, params}` with method names as string literals and
  params as hand-built JSON: `engine::get().call("Method", json!({…}))`, `rpc.watch("WatchX", …)`. A renamed
  fork RPC fails at run time, not at compile time. Helpers the GPUI app took from `zeron_client::*`,
  `zeron_doc::*` or `zeron_engine::*` have to be re-declared or reached through a new dependency; helpers in
  `zeron_proto::*` can be called as they are.
- **Where things are.** Shell and routes: `ui/screens/shell/` (`init.luau`, `route.luau`, `keys.luau`,
  `palette.luau`). Sidebar: `ui/screens/shell/sidebar.luau` over `ui/ds/sidebar.luau` and
  `ui/ds/session_row.luau`; chat rows come from `src/sessions.rs`. Transcript: `ui/ds/transcript.luau`, with rows
  shaped in `src/chat.rs`. Composer: `ui/ds/composer*.luau`, bound in `ui/screens/chat/composer.luau`. Right
  panel: `ui/screens/panel/`. Settings: pages registered with `settings.add` in `ui/screens/shell/settings.luau`,
  bodies in `ui/screens/settings/`.
- **Plugins.** A plugin is Luau plus a manifest, sandboxed to the permissions it was granted, placed at stable
  selectors (`zeron.place`, `zeron.tab`, `zeron.page`), with a per-device `service.luau` and agent tools through
  Zeron's MCP server. Built in: `git`, `github` (the PR badge, tab and board), `parallax-scenes`. A port that is
  additive UI over data a grant already exposes can be a plugin and stay out of the patch stack; one that needs
  a new watch or RPC, changes transcript rows, the composer or sidebar grouping is core.
- **Rules that bite.** Tokens only (a raw colour fails `zgx lint ui`). Build once and change data in place;
  publish per-entry changes from Rust. `ui/templates/zeron-v2/` copies some default files, and a test fails
  until the copy follows a change. Strings go through `ui/locales/*.json`. Tests: `ui/tests/*.test.luau`
  (`zgx test ui`), `cargo test --bin zeron-zgx`, `apps/zgx/tests/*.rs`.
- **Upstream churn.** `ui/screens/shell/sidebar.luau`, `ui/screens/chat/composer.luau`, `src/chat.rs` and
  `src/sessions.rs` change often. Prefer new modules, `settings.add` and plugin slots, and prefix fork state
  names (`ui.state`/`ui.persist`/`ui.shared` names are global).

## Port groups

In priority order: what a daily user of the fleet misses first. Sizes: S under a day, M two to four days,
L a week or more. Each patch's entry is in the area sections below.

| # | Group | Patches | Size | Why here | Status |
|---|---|---|---|---|---|
| 0 | zgx on a self-hosted edge | `selfhost`, `fleet-update` | M | Decides whether the fleet can run zgx at all | Ported. Left: a fleet feed run end to end; idle install on Linux and Windows; hosted wording on an open edge ([Group 0](#group-0-zgx-on-a-self-hosted-edge)) |
| 1 | Agents core | `agents` (registry follow, sidebar section, `ask_human` card, Refresh, rename, Started lines), `agent-icons` (tile) | L | Agents run but cannot be found or answered | Ported. Left: Agents on the collapsed rail; a Refresh row on the session card; a live `ask_human` run |
| 2 | Agent tool prompts | `secure-input`, `computer-use`, `sleep`, `open-url`, `notify-user` | L | These tools hang or do nothing on a zgx desktop | Ported (`apps/zgx/src/agent_tools`). Left: the secure-input tray and the sleep line in split panes and lane tabs; the computer-use mouse badge on a sidebar row |
| 3 | Sending while a turn runs | `send-interrupts`, `queue-send-now`, `cancelled-send-marker`, `turn-recovery` | M | Changes what Enter does; decide `send-interrupts` first | Ported. `send-interrupts` is not ported: Enter queues, and an empty Enter interrupts and sends the next queued message (Dan's rule). Left: under "⌘↩ sends" the empty-Enter force-send is not offered; a cancelled message's files are not sent again |
| 4 | PR badges on a Forge engine | `pr-watch-load`, `forge-prs`, `pr-state-colors`, badge half of `origin-prs` | M | Remote and Forge-hosted chats show no PR | Ported. Left: the engine resolving an Origin `prUrl`; the state glyph on pull request links (with `markdown-chips`); the plugin's own `gh` polling (Dan's call) |
| 5 | Archive and keyboard flow | `archive-undo`, `archive-cmd-w`, `activation-focus` | S–M | Daily muscle memory, pure Luau | Ported. Left: middle click on the Archived shelf and in the rail's flyouts |
| 6 | Subagent and agent-to-agent visibility | `subagent-wait`, `running-subagents-card`, `agent-message-lines` | M | | Ported. Left: the running-subagents card in a panel tab; holding a line still as it opens at a chat's end |
| 7 | Sidebar view options | `sidebar-buckets`, `sidebar-location`, `sidebar-activity`, `sidebar-status-dot`, `sidebar-project-icon`, then `session-list-sync` | L | | Ported. Left: bucket headers' tiles are plain glyphs; `zeron-v2` rows have no project tile; `session-list-sync` against a live engine with a phone |
| 8 | Agents management | `agents` (New Agent sheet; Agent pane: Board, Memory, Settings), `agent-icons` (picker) | L | Agents can be created from iOS meanwhile | Ported. Left: Memory is read-only; a live coordinator filling the Board |
| 9 | MCP servers | `mcp-servers` | L | Servers keep working; they cannot be changed from the desktop | Partial: the Settings page is ported. Left: the composer chip and popover (M) |
| 10 | Sign-in and Cursor settings | `cursor-auth-errors`, `cursor-cli-login`, `cursor-source`, `opus-lock` | M | | Ported |
| 11 | Transcript density | `transcript-density` | M–L | | Ported. Left: Full looks back at most 24 messages for the latest group; the account's level against a live engine with a second device |
| 12 | Plan tab | `plan-view` | M | | Ported |
| 13 | Machines | `machines`, then `sidebar-rail` | L | Screen tab waits for group 14 | Ported. Left: the Machines button is not on the collapsed rail; the page's old keyboard focus zones are not carried; the Projects row shows only with Show → Project filter, and the collapsed island has no Projects entry |
| 14 | Screen sharing | `screen-share`, `desktop-remote-control`, `ios-screen-share-overhaul` | L | Ship the host opt-in switch (S) first so iOS can view zgx desktops | Ported (the viewer is macOS only). Left: a live share with a real host (the share and the window are tested against a fake engine); right and middle drags; the window's "Offline" line |
| 15 | Composer pill row | `composer-pills` (PR pill), `slack-pills` | M | | Ported. Left: the pills in split panes and lane tabs; a run against a live Slack MCP server |
| 16 | Draft rows and project icons | `draft-chats` (M), `project-icons` (S) | M | | Ported. Left: a project icon that changes shows after the next launch, and `GetSpaceIcon` against a live engine; under `zeron-v2` a parked draft lists under Chats |
| 17 | Link decoration | `markdown-chips`, `link-previews` | L | `link-previews` is opt-in; easiest large item to defer | Ported. Link previews are off until turned on. Left: a pull request glyph appears when the state is known; a page that can't be read stays the short address |
| 18 | Small settings and commands | `chat-titles` (frequency row), `slash-space`, `slash-catalog-cache` (warm-up) | S | | Ported |
| 19 | Transcript import | `transcript-import` | M | Used rarely after the first import | Ported |
| 20 | Sidebar side chats | `side-chats` | M | zgx shows children in three other places | Not ported. Left out: zgx shows side chats natively |
| 21 | Engine ownership, sounds, dev tools | `device-daemon` (M), `sound-pack` (S chimes, M cues), `agent-row-sleep` (S, after 1 and 2), `open-chat-trace` (S) | M | | Ported. Left: the device daemon is only tested against fakes; the sounds were not listened to |

The biggest are Agents (groups 1 and 8, about two weeks together), agent tool prompts (2), sidebar view
options (7), MCP servers (9), screen sharing (14) and Machines (13).

**No port (18).** zgx already behaves this way: `new-from-chat`, `device-remove`, `sidebar-inline-pr`,
`chat-mentions`, `chat-links`, `user-links`, `open-links-setting`. GPUI-specific fixes: `sidebar-scroll-cache`,
`sidebar-perf`, `desktop-perf`, `sidebar-remote-icon`, `bench-scroll`, `open-tail-prewarm` (desktop half),
`bounded-open`. Engine or client only once the UI is gone: `next-turn-config`, `voice-providers`,
`forge-compat`, `canvas`. Each has an entry below saying why. The link-glyph half of `origin-prs` waits for
`markdown-chips`.

### Group 0: zgx on a self-hosted edge

Done in this series (patch `selfhost`): a `beta` build follows `ZERON_EDGE_URL` from its bundle's
`LSEnvironment` for its own account calls, the engine it starts and its update feed
(`apps/zgx/src/auth.rs` `self_hosted`, `apps/zgx/src/engine/manager.rs`), and
`scripts/selfhost-install-macos.sh`, `scripts/forge-deploy-macos.sh` and `scripts/publish-fleet.sh` build and
bundle zgx with this checkout's engine. Without the override a fleet bundle would have sent a fleet engine's
token to `edge.zeron.sh` and followed the stock release feed.

Ported since (patch `selfhost`, which `fleet-update` is folded into), on a `beta` build whose bundle names
an edge and no sign-in client (`auth::Endpoint::open_edge`):

1. **Sign-in and setup against `AUTH_MODE=none`.** Done. The engine takes the edge's identity, so the app has
   a session without `session.json` (`auth::session_exists`), reads `local@local` as user `local` in
   organization `local` (`auth::edge_identity`), never shows the intro or Sign in, and opens on the chats. A
   first launch on a device is three pages: appearance, agents, done (`ui/screens/onboarding/state.luau`
   path `self_hosted`); username, card and organization are not asked. Sign out is refused (it would leave an
   engine no screen can sign back in). Settings → Account shows the server and identity instead of the hosted
   profile, and Members is not listed (`ui/screens/settings/self_hosted.luau`).
2. **Pairing card.** Done: `apps/zgx/src/pairing.rs` (`account.pairing`), `ui/screens/settings/pairing.luau`,
   on Settings → Devices. See the `selfhost` entry.
3. **Idle install.** Done: `apps/zgx/src/about.rs` `Desktop::install_when_away`. See the `fleet-update` entry.
4. **Versions.** Done, with nothing to change: the fleet's `<workspace>.<YYYYMMDDHHMM>` passes through
   `apps/zgx/build.rs`, both binaries' `--version`, the bundle's `ZeronVersion` and every `zeron_update`
   comparison the About page makes (pinned by `about.rs` `the_fleet_s_version_stamps_compare_as_versions`).
   "Get beta updates" is hidden on a self-hosted feed, which has one channel (`about::offers_channels`).
   Upstream's own packaging scripts (`package-zgx-macos.sh`, `package-linux.sh` with `ZGX_VERSION`) still
   refuse the stamp, which is why the fork packages with its own script.
5. **The fork's sidebar settings.** Carried (`apps/zgx/src/carried_settings.rs`), as themselves since group
   7: Organize by Last updated, Created or Status is that bucketed view (with the Sort it had inside its
   buckets), the Workspace and Machine switches are Forge's two (and zgx's one Location, which follows them:
   on unless both were off), and Activity and Status dot are their switches. Title first, Remote icon and
   Side chats have no switch in zgx and are left at its own behaviour.

Left:

- **A fleet feed run end to end.** Staging and installing a bundle from a self-hosted edge's `/releases`
  (publish with `scripts/publish-fleet.sh`, let an older bundle find, download and idle-install it) was not
  run: it needs a published feed. The parts are unit-tested; the path through `zeron_update` is upstream's.
- **Linux and Windows.** Idle install is macOS only (the idle time is the window server's), as it was.
- **The Devices list's version.** A device's row says the workspace version (`v0.3.10`), not the fleet stamp:
  the engine registers `CARGO_PKG_VERSION` (`crates/engine/src/workspace_host.rs`), where About and the
  updater use the stamp. An engine change, not zgx's.
- **Hosted wording left on an open edge.** General → "Keep chats on this device" still speaks of Zeron's
  servers, and the sidebar's "Star on GitHub" banner still shows. Neither blocks anything.

Run on 2026-11-20 as a packaged bundle (`selfhost-install-macos.sh --package-only`, stamp
`0.3.10.202611200900`) against a local `edge/` in `AUTH_MODE=none`, with its own data dir, port and home: a
first launch goes appearance → agents → done → chats with no sign-in; a second opens on the chats; Account,
the pairing card (loopback hint, and the code once the edge has a `PUBLIC_ORIGIN`) and About (the stamp, no
beta switch) show as described. A packaged build takes no `--inspect`, so a bundle can only be driven by
real clicks.

## Sidebar, shell, machines, pull requests, performance (28 patches)

Old code = `bc422ebff:crates/ui/...` (read with `git show`). New desktop = `apps/zgx/` in the rebased tree.

Things that apply to every entry below:

- zgx does not use `crates/client`. Its Rust host calls the engine with raw JSON (`engine::get().call("Mutate", …)`,
  `rpc.watch_ending("WatchX", …)` in `apps/zgx/src/sessions.rs`, `src/plugins/mod.rs`). "New Rust binding" below means
  a host action or watch added there, then read from Luau with `ui.call` / a shared state.
- The sidebar is `apps/zgx/ui/ds/sidebar.luau` (the component, 5,287 lines), `ui/ds/session_row.luau` (row parts),
  and `ui/screens/shell/sidebar.luau` (wires it to the engine's sessions; holds the view options as `ui.persist`
  states in `shared`). What it has today: Organize by project and/or device as ordered levels, or one list; Sort by
  last updated or created; Show switches for branch, PR, harness, project icon, location, keep active, project filter,
  archived, empty projects; Compact; Pinned and user sections (synced through `WatchSidebarPreferences`); an Activity
  view (one list of what needs you, with Working / Asleep / Archived shelves, `ui/screens/shell/activity.luau`); a
  collapsed "rail" island with flyouts; a virtualized list; inline rename; hover card; ⌘1–9 jumps.
- `ui/templates/zeron-v2/ds/sidebar.luau` and `ui/templates/zeron-v2/ds/tokens.luau` are copies of the default files.
  Changing `ui/ds/sidebar.luau` or `ui/ds/tokens.luau` fails `zeron_v2_is_in_step_with_the_default`
  (`apps/zgx/src/plugins/official.rs`) until the v2 copy is looked at and re-blessed.
- All 28 patches still have their code at `bc422ebff`; none was removed by a later commit.

---

### `sidebar-rail`
- **User sees:** One "Projects" row at the top of the sidebar. Clicking it opens a panel in place listing each machine with its most recently active projects as icon chips; a chip filters the session list to that project, a machine name opens it on the Machines page, and a search button opens the searchable project menu.
- **Old code (`bc422ebff`):** `crates/ui/src/shell/projects_flyout.rs` (`ProjectsFlyout`, `MachineRow`, `ProjectChip`, `machine_rows`, `render_projects_drawer`, `render_machine_row`, `render_project_chip`); hooks in `shell/spaces.rs` and `shell/project_icon.rs`.
- **Depends on (engine/client):** only synced rows: `zeron_proto::Device`, `Space`, `Chat` (present). No RPC of its own.
- **zgx today:** Ported (port group 13).
  `ui/screens/shell/forge_projects_rail.luau` (`Rail.Drawer`: the row, its search button and the panel) and `forge_projects_rail_rules.luau` (ui-free: machines before servers before cloud in the Machines page's order, each machine's projects by newest session then checkout date, one chip a repository, what folds behind a count). It stands where the project filter's dropdown stood, under the same view option (Show → Project filter): the row reads "Projects", or the project the list is narrowed to; a click opens the panel in place under it and it stays open until clicked again. A chip narrows the list through `shared.project` (the chip again clears it), a machine's name opens it on the Machines page (`route.machines(id)`), a row's "+N" opens that machine, and the search button opens the existing searchable menu (`ds.Dropdown` with the row's button as its `trigger`). One hunk in `project_filter` in `ui/screens/shell/sidebar.luau`; `ui/ds/sidebar.luau` is not touched.
  Tests: `ui/tests/forge_projects_rail.test.luau` (the three from `projects_flyout.rs`, a repository checked out twice, the count).
  Left: the row shows only with Show → Project filter on, which is off by default in zgx (old Forge had it on by default; `src/carried_settings.rs` carries a saved `sidebarShowProjectFilter` across). The collapsed sidebar's island has no Projects entry.
- **Port size:** M. Pure Luau (new panel in `ui/ds/sidebar.luau` + wiring); devices and projects are already in `sessions.now`.
- **Notes:** The machine-name click needs `machines`. Tests that describe it: in `projects_flyout.rs` (`machines_list_their_projects_newest_activity_first`, `machines_come_first_then_servers_then_cloud`, `clicking_projects_expands_the_panel_and_its_chips_act`). No iOS equivalent.

### `sidebar-buckets`
- **User sees:** Three more Organize choices: Last updated and Created file sessions under Today / Yesterday / Last 7 days / Older (local calendar days); Status files them under Needs attention / Working / Unread / Done. Sort still orders rows inside a bucket.
- **Old code (`bc422ebff`):** `crates/ui/src/shell/sidebar_buckets.rs` (`Bucket::of`, `by_age`, `by_status`, `group`, `group_key`, `order_groups`, `default_collapsed_groups`); enum values in `settings.rs` (`SidebarOrganization::ByLastUpdated|ByCreated|ByStatus`); `shell/spaces.rs`.
- **Depends on (engine/client):** `zeron_proto::Chat.last_message_at/created_at`, `ChatIndicator` (present). The same grouping exists for iOS in `crates/client/src/session_list.rs` `group_sessions` (present) and the enum `zeron_proto::session_list::SessionListOrganization` (present).
- **zgx today:** ported (port group 7). Organize has Last updated, Created and Status after None; each is one level alone (`{ "updated" }` in `shell_sidebar_organize`), so choosing a project or device row leaves it.
  - *Rules:* `ui/ds/forge_buckets.luau` (no `ui`, no other module: `by_age` over local calendar days, `by_status`, `of`, the fixed `ORDER`, `folded_at_first`, `archived_folded`, and a day clock so Today turns into Yesterday at midnight). zgx's states map as: input, approval, plan, failed, limited → Needs attention; working, connecting, waiting → Working; done, woke → Unread; none → Done.
  - *Sidebar:* `ui/ds/session_row.luau` `levels` reads a bucketed level; `ui/ds/sidebar.luau` (and its `templates/zeron-v2` copy) gains a branch in `level_groups` (group keys `updated:today` … `status:done`, empty buckets left out, no `by_recency`), the names in `named`, three menu rows (`#sidebar-forge-organize-updated|created|status`), a session count in the title and no "Show N more" in a bucket (`Group.whole`). Chosen from the menu while another grouping is on, Last updated folds `updated:last-7-days`, `updated:older` and the Archived shelf at once; chosen again it leaves them. The rail shows a tile per bucket. `ui/ds/panel_home.luau` treats a bucketed view as one list.
  - *Carried over:* `src/carried_settings.rs` maps `byLastUpdated`, `byCreated`, `byStatus`.
  - *Tests:* `ui/tests/forge_sidebar_buckets.test.luau` (the old `sidebar_buckets.rs` tests, then the sidebar on `shell_fixture` with `ui/forge_sidebar_stub.luau` spreading its sessions over the days); `carried_settings` `a_bucketed_view_comes_across`.
  - *Left:* a bucket header's tile is a plain glyph (clock, calendar, bell, inbox, check); buckets are the sidebar's alone (the panel home's side chats stay one list).
- **Port size:** M. Pure Luau: new group kinds in `groups_of` / `build_shape` of `ui/ds/sidebar.luau`, menu rows, locale strings, v2 template copy.
- **Notes:** Old tests in `sidebar_buckets.rs` (`ages_count_local_calendar_days`, `statuses_file_under_attention_working_unread_and_done`, `sidebar_order_follows_the_buckets`, `last_updated_opens_on_today_and_yesterday`). iOS has it (`apps/ios/Zeron/SessionList/SessionListLook.swift`, `Threads/SessionListController.swift`).

### `sidebar-location`
- **User sees:** Show → Location is two switches, Workspace and Machine, so the "project @ device" line can show either half. A separate "Title first" switch puts the title above that line.
- **Old code (`bc422ebff`):** `crates/ui/src/shell/sidebar_location.rs` (`label`, `sidebar_shows_location`), `shell/spaces/view_switches.rs` (`SWITCHES`, Title first), `settings.rs` (`sidebar_show_project_label`, `sidebar_show_machine_label`, `sidebar_title_first`), `shell.rs` `render_chat_row`.
- **Depends on (engine/client):** none (local settings; synced by `session-list-sync`).
- **zgx today:** ported (port group 7). Show has Workspace and Machine where Location was, both on by default. Title first is how zgx rows are always laid out (title on line one, location and branch on line two), so that switch has nothing to port.
  - *States:* `forge_sidebar_show_workspace`, `forge_sidebar_show_machine` (`ui.persist`, in `shared.details` of `ui/screens/shell/sidebar.luau` as `forge_workspace` / `forge_machine`). Upstream's `shell_sidebar_show_location` stays as what the panel home and the published `sidebar.view` read: an effect keeps it on while either half shows, and Location set off from elsewhere (or from before the split) turns both off.
  - *Rows:* `ui/ds/forge_view.luau` holds the fork's row options as bound getters (`bind`, called once from `screens/shell/sidebar.luau`; unbound, the fork's defaults), so `SessionRow.where` drops a half in one place for the sidebar and the panel home alike. `ui/ds/sidebar.luau` (and the v2 copy) swaps the menu's Location row for the two when the caller has them.
  - *Carried over:* `src/carried_settings.rs` maps `sidebarShowProjectLabel`, `sidebarShowMachineLabel`.
  - *Tests:* `ui/tests/forge_sidebar_location.test.luau`; `carried_settings` `the_forks_switches_come_across`.
  - *Left:* the labels are the fork's (Workspace, Machine) beside zgx's own "By project" / "By device"; a locale change if they should match.
- **Port size:** S. Pure Luau: split `location` into two detail states and two menu rows.
- **Notes:** Old tests in `sidebar_location.rs` (`workspace_and_machine_show_alone_or_together`, `title_first_swaps_the_title_and_location_lines`). iOS has both switches (`SessionListSettingsViewController.swift`).

### `sidebar-status-dot`
- **User sees:** A "Status dot" switch: the status word in a row's corner becomes a small dot (spinner while working; yellow for input or queued, green done, red failed) beside the time, and idle rows show no mark.
- **Old code (`bc422ebff`):** `crates/ui/src/shell/sidebar_status_dot.rs` (`StatusMark::of`, `render_status_dot`), `shell/spaces/view_switches.rs`, `settings.rs` (`sidebar_status_dot`).
- **Depends on (engine/client):** `zeron_proto::ChatIndicator` (present).
- **zgx today:** ported (port group 7). The view menu has a Status dot switch under Compact's, off by default. Off, the corner is zgx's own (the state's glyph in its hue, or the time). On, a row in a state shows a small mark and then its time: the working ring (10pt) while working, connecting or waiting, else a 6pt dot in the state's hue; a row at rest shows its time alone. With Last active off the mark stands alone. Compact and regular rows alike, and the panel home's.
  - *State:* `forge_sidebar_status_dot` (`ui.persist`, `shared.details.forge_status_dot`), bound into `ui/ds/forge_view.luau` (`status_dot`; `corner` and `marked` say what stands in the corner).
  - *Rows:* `SessionRow.forge_mark` and `standing` in `ui/ds/session_row.luau` (the mark is `.forge-status-dot`). The switch is `#sidebar-forge-status-dot` in `ui/ds/sidebar.luau` (and the v2 copy).
  - *Carried over:* `src/carried_settings.rs` maps `sidebarStatusDot`.
  - *Tests:* `ui/tests/forge_sidebar_status_dot.test.luau`; `carried_settings` `the_forks_switches_come_across`.
- **Port size:** S. Pure Luau in `SessionRow.standing` / `Corner` if "dot beside the time" is still wanted; otherwise none.
- **Notes:** Old test `sidebar_status_dot.rs`. iOS: `apps/ios/Zeron/Threads/SessionCell.swift`.

### `sidebar-activity`
- **User sees:** Show → Activity hides or shows how long ago each session was active (the "5m" in the row's corner). Status and the hover archive button still show there.
- **Old code (`bc422ebff`):** `crates/ui/src/shell.rs` (`show_activity` in `render_chat_row`, ~line 9130), `shell/spaces.rs` (menu row), `settings.rs` (`sidebar_show_activity`), tests in `shell/sidebar_activity_tests.rs`.
- **Depends on (engine/client):** none.
- **zgx today:** ported (port group 7). Show has "Last active" (zgx's Activity is its Activity view, so the switch has another name), on by default. Off, a row at rest has an empty corner; a state's glyph and the hover Archive still show there.
  - *State:* `forge_sidebar_show_activity` (`ui.persist`, `shared.details.forge_activity` in `ui/screens/shell/sidebar.luau`), bound into `ui/ds/forge_view.luau` (`activity`, and `corner`, which names what stands in a row's corner where the fork's options change it).
  - *Rows:* `SessionRow.standing` (`ui/ds/session_row.luau`) asks `ForgeView.corner` first, so the sidebar's rows and the panel home's follow alike. `ui/ds/sidebar.luau` (and the v2 copy) adds the menu row when the caller has the state.
  - *Carried over:* `src/carried_settings.rs` maps `sidebarShowActivity`.
  - *Tests:* `ui/tests/forge_sidebar_activity.test.luau` (the old `sidebar_activity_tests.rs` cases); `carried_settings` `the_forks_switches_come_across`.
- **Port size:** S. Pure Luau: one detail state, one menu row, one `ui.show`.
- **Notes:** iOS has the switch (`SessionListLook.swift`).

### `sidebar-remote-icon`
- **User sees:** Show → Remote icon hides or shows the globe on sessions hosted on another machine.
- **Old code (`bc422ebff`):** `crates/ui/src/shell.rs` (~line 9144, `remote && settings.sidebar_show_remote_icon`), `shell/spaces.rs`, `settings.rs`, tests in `shell/sidebar_remote_icon_tests.rs`.
- **Depends on (engine/client):** none.
- **zgx today:** nothing to hide. zgx session rows have no remote globe; where a session runs is said by the second line or the device group (searched `remote`, `globe` in `ui/ds/sidebar.luau`, `ui/ds/session_row.luau`: only the device group tile and the hover card use a remote glyph).
- **Port size:** none.
- **Notes:** Only matters again if someone adds a per-row remote glyph.

### `sidebar-inline-pr`
- **User sees:** A session with a PR but no branch line keeps its two-line height: the PR badge sits at the right end of the row's last line instead of taking a third line.
- **Old code (`bc422ebff`):** `crates/ui/src/shell/sidebar_inline_pr.rs` (`inline_pr_badge`), call sites in `shell.rs`.
- **Depends on (engine/client):** `zeron_proto::ChangeRequestSummary` (present).
- **zgx today:** already so. The badge is on the title line, before the corner (`ui/ds/sidebar.luau` line 1401; the GitHub plugin's badge is placed beside `.session-title`, `plugins-builtin/github/badge.luau`). It never adds a line.
- **Port size:** none.
- **Notes:** Old test `a_pr_without_a_branch_adds_no_line` in `sidebar_inline_pr.rs`.

### `sidebar-project-icon`
- **User sees:** With the location line showing, the project's icon sits just left of the project name on that line (12px) rather than before the title.
- **Old code (`bc422ebff`):** `crates/ui/src/shell.rs` (`icon_by_name`, `SIDEBAR_LOCATION_ICON_SIZE`), `shell/project_icon.rs`, test additions in `shell/sidebar_location.rs`.
- **Depends on (engine/client):** none.
- **zgx today:** ported (port group 7). While a row's second line names its project (a regular row, Location and Workspace on, its group not its project), the project's icon is a 12pt tile just before the words on that line (after the branch glyph, where there is one), and the 16pt tile before the title is gone. Otherwise (compact, Workspace or Location off) it leads the title as upstream has it; grouped by project, or with Show → Project icon off, a row has none. The panel home's rows follow.
  - *Rule:* `ForgeView.icon_by_name(compact, location, named)` and `ICON_BY_NAME` in `ui/ds/forge_view.luau` (the fork's `icon_by_name = !compact && show_label && show_project_label`).
  - *Rows:* `SessionRow.second_line` takes a `lead` and `lead_shown` (the wrapper is `.forge-icon-by-name`); `SessionRow.Row` passes `detail_lead` / `detail_lead_shown`. `ui/ds/sidebar.luau` and `ui/ds/panel_home.luau` build the small tile and hide the title's while it shows. `ui/ds/tile.luau` shrinks the initial of a tile under 16pt so it stays inside. No new setting: it follows `shell_sidebar_show_project_icon`.
  - *Tests:* `ui/tests/forge_sidebar_project_icon.test.luau`.
  - *Left:* the `zeron-v2` template's sidebar has no project tile on a session row at all, so it is unchanged.
- **Port size:** S. Pure Luau: move the tile into `SessionRow.second_line`. Optional; a placement preference.
- **Notes:** iOS has the fork's placement (`apps/ios/Zeron/Design/ProjectTile.swift`, `Threads/SessionCell.swift`).

### `sidebar-scroll-cache`
- **User sees:** Nothing directly; scrolling a transcript no longer redrew the sidebar (smoother scroll).
- **Old code (`bc422ebff`):** `crates/ui/src/overscroll.rs`, `transcript.rs`, `shell.rs` (56 lines).
- **Depends on (engine/client):** none.
- **zgx today:** not applicable. This fixed GPUI view invalidation. zgx updates nodes in place and measures this itself (`apps/zgx/src/scroll_script_tests.rs`: "a steady scroll's frames should run none").
- **Port size:** none.
- **Notes:** GPUI-only fix.

### `sidebar-perf`
- **User sees:** Nothing directly; a large archive (1,116 chats) no longer cost frame time while the Archived section was collapsed.
- **Old code (`bc422ebff`):** `crates/ui/src/shell/spaces.rs` (7 lines: row data built only for the shown page of Archived).
- **Depends on (engine/client):** none.
- **zgx today:** not applicable. The list is virtualized and the Archived shelf is only built when Show → Archived is on (`ui/ds/sidebar.luau` line 3051; `shelf()` in `ui/screens/shell/sidebar.luau` line 320).
- **Port size:** none.
- **Notes:** Worth one manual check with the real account's archive size once zgx is in daily use.

### `draft-chats`
- **User sees:** Leaving the new-chat page with something typed (text, attachments, appshots, project/machine pick) parks it as a row in the session list; clicking the row reopens the new-chat page with it. Several drafts can be parked. A blank page parks nothing.
- **Old code (`bc422ebff`):** `crates/ui/src/shell/draft_chats.rs` (`DraftChats`, `park_canvas_draft`, `open_draft_chat`, `sidebar_draft_chats`, `draft_as_chat`), `composer/parked_drafts.rs` (`park_canvas_draft`, `unpark_draft`, `discard_parked_draft`), `state/canvas_pick.rs` (`canvas_pick`, `apply_canvas_pick`, `submitted_home`); hooks in `shell.rs`, `shell/tabs.rs`, `shell/spaces.rs`.
- **Depends on (engine/client):** none; drafts are local to the window and not saved across launches.
- **zgx today:** ported (port group 16). `ui/screens/shell/forge_draft_chats.luau` parks the new chat's draft (the composer's `""` draft in `chat.composer.drafts`) under a key of its own, `forge-draft:<n>`, with the page's project and device, and lists the parked ones as rows. It parks when the new-chat page is left for a session or a plugin page, and when a new chat is asked for from the new-chat page (⌘N, a sidebar "+", the palette), which then starts blank. Settings over the page parks nothing. Hooks: `route.forge_row` (in `route.open_session`, so a click, ⌘1–9, next/previous session and the row an archive lands on all reopen a draft), `route.forge_new_chat` (in `route.new_chat`), a `carry` argument on `route.new_chat` for callers that show the page as it stands (an Appshot landing, a project added, a plugin's "open home"), `route.forge_new_chat_device` (set by `ui/screens/chat/composer.luau` next to `route.new_chat_project`), and four hunks in `ui/screens/shell/sidebar.luau` (rows into `grouped`, the row's menu, `M.archive` discarding, the selection cleared after a draft opens). `ds.Sidebar`'s `Session` has a `draft` flag (`ui/ds/sidebar.luau` and its `zeron-v2` copy): a pen for its lead, the corner is "Discard draft", no rename, drag or hover card. Strings are `shell.forge_draft_chats.*` and `ds.sidebar.discard_draft`.
- **Port size:** done.
- **Notes:** A row is titled by the draft's first non-blank line, "Attachments" when it has no words, and stands in its project's group as a chat sent when it was parked. Reopening parks whatever the page holds first, then restores the draft with its project and device picks. The corner, a middle click and the menu's Discard all go through `M.archive`, which discards a draft without calling the engine or showing the archive toast. Differences from the old app: parked drafts are kept across launches (`ui.persist` `forge_draft_chats_saved`), because zgx already keeps the new-chat page's draft across launches and parking would otherwise lose it; a draft restored at launch while a session is open stays on the new-chat page as before, with no row, until that page is visited and left; Back does not skip the blank new-chat entry. Under the `zeron-v2` template the composer copy sets neither `route.new_chat_project` nor the device, so a parked draft lists under Chats and reopens in the route's default project. Tests: `ui/tests/forge_draft_chats.test.luau` (run by `a_new_chat_typed_and_left_is_parked_as_a_row_that_opens_it_again` in `apps/zgx/src/shortcut_tests.rs`) and `a_middle_click_on_a_parked_drafts_row_discards_it` there. Old test `new_chat_parks_a_typed_draft_and_its_row_reopens_it` in `draft_chats.rs`. No iOS equivalent.

### `archive-undo`
- **User sees:** Archiving a chat shows a 5-second 'Archived "title"' toast with Undo; a newer archive replaces it. Middle-clicking a sidebar row archives it.
- **Old code (`bc422ebff`):** `crates/ui/src/shell/archive_undo.rs` (`ArchiveUndo`, `note_chat_archived`, `archive_on_middle_click`, `undo_archive`, `render_archive_undo`); one hook in `shell.rs` `set_chat_archived`.
- **Depends on (engine/client):** `Mutate {op: setChatArchived}` (present, `crates/engine/src/rpc.rs`).
- **zgx today:** ported (port group 5). `ui/screens/shell/archive_undo.luau` holds the toast: `M.archive` in `ui/screens/shell/sidebar.luau` calls `archive_undo.archived(id)` before `sessions.archive`, so the row's corner, its menu, the palette, the shortcut and a middle click all arm it. Middle click is a new `on_session_aux_click` prop on `ds.Sidebar` (`ui/ds/sidebar.luau` and its `zeron-v2` copy); the mouse's back and forward buttons over a row still step the route. Strings are `shell.archive_undo.*`.
- **Port size:** done.
- **Notes:** Same rules as the old tests: 5 seconds, title trimmed and cut at 28 characters, blank is "New session", a newer archive takes the toast over, Undo unarchives without reopening, a chat unarchived elsewhere retires only its own toast, sessions Zeron archives itself (Settings → Activity) say nothing. Tests: `ui/tests/archive_undo.test.luau` (run by `archive_undo_offers_each_archive_back` in `apps/zgx/src/shortcut_tests.rs`) and `a_middle_click_on_a_sessions_row_archives_it` there. Left: rows on the Archived shelf and in the rail's flyouts take no middle click; `draft-chats` rows discard rather than archive (`forge_draft_chats.discard` at the top of `M.archive`).

### `archive-cmd-w`
- **User sees:** Cmd+W archives the open session and Shift+Cmd+W closes the window. After archiving the open chat, the next sidebar row opens (the one above if it was last).
- **Old code (`bc422ebff`):** `crates/ui/src/settings/archive_shortcut.rs` (`move_archive_to_mod_w`, one-time keymap migration), `settings.rs`, `app_menus.rs`, `shell/tabs.rs` (`archive_successor`), `shell.rs`.
- **Depends on (engine/client):** none beyond archive itself.
- **zgx today:** ported (port group 5). Defaults in `ui/screens/shell/keys.luau`: Archive session is ⌘W, Close is ⇧⌘W (rebinds are stored as differences from the defaults, so no migration; a default that an existing rebind already holds yields to it). The rules are `ui/screens/shell/archive_shortcut.luau` (`target`, `successor`), run by `runs["shell.archive"]` in `ui/screens/shell/init.luau`; `M.archive(id, land)` in `ui/screens/shell/sidebar.luau` opens the row to land on. ⌘W archives from any focus, the panel's editor and terminal included; the panel's tab menu and × tooltip show the Close key (`ui/screens/panel/init.luau`).
- **Port size:** done.
- **Notes:** Old rules kept: only on a chat (not Settings, a plugin page or a new chat), never unarchives, a working session is archived like any other (upstream zgx's shortcut refused), then the row below opens, else the row above, else a new chat. Differences from the old app, for Dan to decide: ⇧⌘W is still zgx's Close (panel tab, then split pane, then chat tab, then the window) rather than closing the window outright; only the palette and New project count as "an overlay owns the keyboard" (zgx has no way to ask whether a menu or dialog is open); archiving from a row, its menu, a middle click or the palette still leaves a new chat, and the palette still does not offer a working session. Tests: `ui/tests/archive_shortcut.test.luau` (run by `the_archive_shortcut_follows_forges_rules`), `command_w_archives_…`, `shift_command_w_…` and `a_rebind_holding_a_moved_default_keeps_it` in `apps/zgx/src/shortcut_tests.rs`.

### `new-from-chat`
- **User sees:** Cmd+N from a chat opens the new-chat page on that chat's machine and project (or just its machine for a chat outside any project).
- **Old code (`bc422ebff`):** `crates/ui/src/shell/new_from_chat.rs` (`origin`), `shell/tabs.rs`, `shell.rs`.
- **Depends on (engine/client):** none.
- **zgx today:** already does this. `route.new_chat()` with no arguments uses the sidebar's project filter if one is set, else the last open chat's project and device (`ui/screens/shell/route.luau` lines 618–640, `last_chat`).
- **Port size:** none.
- **Notes:** One difference to be aware of: in zgx an active project filter wins over the open chat.

### `activation-focus`
- **User sees:** Switching back to the app puts the caret in the composer so typing works at once, unless a terminal, file editor, rename field, menu, Settings or the right pane holds focus.
- **Old code (`bc422ebff`):** `crates/ui/src/shell/activation_focus.rs` (`should_focus_composer`, `focus_composer_on_activate`); observer hook in `shell.rs`.
- **Depends on (engine/client):** none.
- **zgx today:** ported (port group 5). `ui/screens/shell/activation_focus.luau` follows `ui.window.active` and, as it turns true, bumps `shared.focus` when nothing holds focus (`ui.focus_snapshot() == nil`) and the composer is where the keys would go: a chat or a new chat, no palette or New project open, and the panel beside the chat not holding the keyboard (new `Panel.has_keyboard()` in `ui/screens/panel/init.luau`: last focus inside it, or its terminal's or browser page's own). Loaded from the preload list in `ui/screens/shell/init.luau`.
- **Port size:** done.
- **Notes:** One gap against the old rule: zgx tells a script whether anything has focus, not what, so a button clicked last (a title bar button, a sidebar group header) keeps focus where the old app's passive regions gave it up. Closing it needs a zgx script API that says whether the focused node takes typing. Tests: `coming_back_to_the_window_gives_the_composer_the_keys_from_nothing` in `apps/zgx/src/focus_tests.rs` (the window really sent back and brought forward) and `ui/tests/activation_focus.test.luau` (through the fixture's `fixture.window_activated`; a Luau test cannot change `ui.window.active`).

### `session-list-sync`
- **User sees:** The sidebar's View choices (Organize, Sort, the Show switches, Compact, Status dot, Title first) follow the account: change one on the desktop or phone and the other devices pick it up.
- **Old code (`bc422ebff`):** `crates/ui/src/session_list_sync.rs` (`local`, `apply_to`, `publish`, `install`, `follow`, `on_frame`); one line each in `lib.rs`, `shell.rs`.
- **Depends on (engine/client):** `SetSessionListDisplay`, `WatchSessionListDisplay` and types in `crates/proto/src/session_list.rs` (present); engine side `crates/engine/src/workspace_host/session_list.rs` (present); registry row `preferences/sessionList` in `crates/doc/src/registry/session_list.rs` (present); `crates/client/src/session_list.rs` (present, used by iOS).
- **zgx today:** ported (port group 7). The sidebar's view options follow the account and a change here is written to it, with the fork's rules: nothing is written before the first frame; an account holding nothing (its replica having heard) is seeded with this device's choices; a frame sets only what the account has written, the rest staying; a change here writes what the account lacks or holds otherwise.
  - *Host:* `apps/zgx/src/forge_session_list.rs`: the shared state `forge.session_list` (`{ frames, seed, display }`, from `WatchSessionListDisplay`) and the action `forge.session_list.set` (`SetSessionListDisplay` with `changed_from` the account as last heard or written). Refused in a preview (`plugins::preview` `BLOCKED`).
  - *Scripts:* `ui/account/forge_session_list.luau` (the wrapper), `ui/screens/shell/forge_session_list.luau` (`follow(shared)`, called from `screens/shell/sidebar.luau`: the options stay the sidebar's own `ui.persist` states, so the last known choices draw before the engine is up).
  - *Mapping:* `organization` is Organize's first level (`project` → `byProject`, `device`, `updated`, `created`, `status`; none → `inOneList`); a heard value changes the levels only when it names another first level, so "project, then device" survives `byProject`. `sort`; `showProjectLabel` / `showMachineLabel` → Workspace / Machine; `showActivity` → Last active; `statusDot`; `compact`; `showProjectIcon`, `showHarness`, `showBranch`, `showPullRequest` → Show's rows. `titleFirst`, `showRemoteIcon` and `showSideChats` have nothing in zgx: never written, ignored when heard.
  - *Tests:* `forge_session_list` unit tests in the host module (seed, first frame, partial frames, unknown values, preview); `ui/tests/forge_session_list.test.luau` on `shell_fixture` with `ui/forge_sidebar_stub.luau` answering as the host.
  - *Left:* zgx's own Organize default stays "project, then device" (the fork's was one list): a fresh zgx seeds an empty account with `byProject`. Not tried against a live engine with a phone on the same account.
- **Port size:** M. New Rust binding (a watch plus a set action, next to the places sync in `src/sessions.rs`) and Luau glue that mirrors the persisted states.
- **Notes:** The mapping is not one-to-one: zgx Organize is an ordered list of levels (project then device is its default), the synced enum has single values (`byProject`, `byDevice`, `inOneList`, `byLastUpdated`, `byCreated`, `byStatus`); zgx has one `location` switch where the row has two. Port `sidebar-buckets` and `sidebar-location` first or decide the mapping. Engine test: `crates/engine/tests/it/session_list_sync.rs`. iOS reference: `apps/ios/Zeron/SessionList/`.

### `project-icons`
- **User sees:** Projects show their real icon (an Xcode app icon, Android launcher icon, Tauri/Electron icon, or the favicon a nested frontend declares) instead of a monogram, the same pick on every device.
- **Old code (`bc422ebff`):** `crates/ui/src/shell/space_icon_search.rs` (`fetch` calling `GetSpaceIcon`, `decode`, `local`), `shell/project_icon.rs` (`ProjectIcon`, falls back to fixed `ICON_PATHS` for old engines).
- **Depends on (engine/client):** `GetSpaceIcon` (`zeron_proto::space_icon::methods::GET_SPACE_ICON`, types `SpaceIcon`, `SpaceIconReply`; present), engine walker `crates/engine/src/space_icons.rs` and `space_icons/raster.rs` (present).
- **zgx today:** ported (port group 16). `files.artwork` (`apps/zgx/src/files.rs`) asks the project's device `GetSpaceIcon {spaceId, raster: true, known?}` first, through `apps/zgx/src/forge_space_icons.rs`. The icon is written to `<data>/project-icon-cache/<project>.<fingerprint>.<ext>` and that path is what Luau draws; the fingerprint in the file name is sent back as `known` on the next ask (also after a relaunch), and `unchanged` keeps the file. The engine's answer is final: a project it finds no icon for shows its monogram. `ARTWORK_PATHS` is only used when the engine does not know the method, or cannot be reached and nothing is cached.
- **Port size:** done.
- **Notes:** No Luau change: `ui/screens/shell/project_look.luau` still asks once per repository per run, and a user-chosen emoji or uploaded picture still wins there. `raster: true` only turns SVG into PNG; a small ICO, WebP or JPEG comes back as it is and zgx draws it (the `image` crate decodes by content). Bytes zgx cannot draw are not remembered, so they are asked for again. Tests: `forge_space_icons::tests` (asked as raster and kept, `known`/`unchanged` including a second launch, a changed icon replaces the file, no icon, old engine falls back, undrawable bytes). Left: an icon that changes while the app is open shows after the next launch (the old app re-asked every five minutes); not checked against a live engine in this worktree. Engine test `crates/engine/tests/it/space_icon.rs`; iOS reference `apps/ios/Zeron/SpaceIcons/SpaceIconStore.swift`.

### `agent-row-sleep`
- **User sees:** In the Agents list, an idle or paused Agent that is sleeping shows "Sleeping · wakes in …" with a moon, the same wording as the transcript trailer.
- **Old code (`bc422ebff`):** `crates/ui/src/agent_sleep.rs` (`row_label`), `agents.rs` (`AgentStatus::row_line`, `shows_sleep`), `shell/agents_sidebar.rs`.
- **Depends on (engine/client):** `zeron_rpc::methods::WATCH_SLEEPS` (present, `crates/rpc/src/agent_methods.rs`), `zeron_proto::sleep::SleepRecord`, `describe_gap` (present), the Agents rows (`WATCH_AGENTS`, present).
- **zgx today:** not there, and its two prerequisites are missing too: zgx has no Agents list (no `WatchAgents` in `apps/zgx`) and does not follow the fork's agent-sleep channel (no `WatchSleeps`). zgx does have upstream's separate chat sleep (the Asleep shelf, `sleep_until`, `ui/screens/shell/activity.luau`), which is a different feature.
- **Port size:** S once the `agents` and `sleep` patches are ported (other lists); nothing to do before that.
- **Notes:** Old test in `agents.rs` (row_line cases). iOS reference: `apps/ios/Zeron/Sleep/AgentSleep.swift`, `Agents/AgentsHome.swift`.
- **Ported (group 21):** done, Luau only (commit trailer `agents`, which this patch is folded into). The rule is `row_line` / `shows_sleep` in `apps/zgx/ui/account/forge_agent_rules.luau`; the row (`ui/screens/shell/forge_agents.luau` `agent_row`) reads group 2's sleep follow (`fork.sleeps`, `@account/agent_tools` `sleeps`) for its coordinator chat and says the transcript trailer's own words (`chat.agent_tools.sleep.sleeping` / `.waking`, `Sleep.gap`) with a moon beside them. One clock for every row, moved only when some countdown's words turn (`sleep_turns_in`: each second under a minute and a half, each minute before), and not at all while nothing sleeps. Tests: `ui/tests/forge_agent_row_sleep.test.luau`. Nothing left. A sleep is known for chats this device hosts and for the open chat's host, so an Agent on another device shows its countdown once its chat has been opened.

### `machines`
- **User sees:** A Machines page (button beside Settings): the account's desktops, laptops and servers on the left; for the selected one, identity, live CPU / memory / storage / network / load / uptime charts with 5m / 1h / 24h ranges, session and agent mix, its projects (click starts a session there) and sessions. A tools column adds a screen thumbnail and Screen, Files and Terminal tabs bound to that machine.
- **Old code (`bc422ebff`):** `crates/ui/src/shell/machines.rs` (2,073 lines: `MachinesState`, list, page, poll every 2s), `shell/host_charts.rs` (`MetricsFeed`, `Series`, `chart_box`, `dash_panel`), `shell/machine_tools.rs` (`MachineTools`, Screen/Files/Terminal), `machine_scope.rs` (`machine:{device}` and `machine-space:{space}` keys), small hooks in `files/client.rs`, `terminal/panel.rs`, `shell/screen_surface.rs`, `shell/navigation_focus.rs`, `state.rs`.
- **Depends on (engine/client):** `GetHostMetrics`, `GetHostMetricsHistory` (`zeron_proto::host_metrics`, engine `crates/engine/src/host_metrics.rs`; present), devices/spaces/chats rows (present), screen RPCs in `crates/proto/src/screen.rs` (present), workspace file and terminal RPCs (present). `crates/client/src/machines.rs` (present) is the phone's version of the same page and a good spec for the data shaping.
- **zgx today:** Ported (port group 13).
  The page: `ui/screens/machines/` (`init.luau` the page, `vitals.luau` the charts over `ui/ds/chart.luau`, `tools.luau` the tools column, `button.luau` the sidebar button, `rules.luau` the ui-free rules: machine order, session counts, project rows, agent mix, the feed and its series with gaps). It is a route of its own, `/machines/:device` (`route.machines(device?)` in `ui/screens/shell/route.luau`), standing where settings do: the button beside Settings at the sidebar's foot (`forge_foot` hook in `ui/ds/sidebar.luau` and its zeron-v2 copy) opens it on the machine shown last; Esc, "Back to chats" and a step back leave it; another machine, or settings from it, replaces it in the history, so one step back is always the chats. One hunk each in `ui/screens/shell/init.luau` and its zeron-v2 copy; `ds/settings.luau`'s `Nav` gained a row `note` / `key` and a `label`.
  Vitals: `apps/zgx/src/forge_machines.rs` binds `GetHostMetrics` / `GetHostMetricsHistory` as `forge.machines.metrics` / `forge.machines.history` (reads only, so not in `BLOCKED`; an engine without the method answers `unsupported`), wrapped by `ui/account/forge_machines.luau` (a feed per machine, seeded by its history and extended by each reading). The page asks the machine it shows every 2 s and stops when hidden or when the machine is offline; 5m / 1h / 24h restart the chart on that range's history. CPU, memory, storage (plus the projects' volume when it is another one), network, load and uptime; session counts, agent mix and host facts under them.
  Projects and sessions: a project row starts a new chat in that project on that machine (`route.new_chat(project, device)`: it opens the composer, nothing is sent), a session row opens it.
  Tools column (440 wide, hides by its button, state kept): Screen reuses group 14's tab (`forge_screen_pane.Tab` with a new `held` prop: the page holds one view per machine, `tab:machine:{device}:screen`, so the identity row's thumbnail and the Screen tool share one grab; leaving the tool stops live video and keeps the still); Files is `screens/files` `Pane` on the machine's project (picked per machine, else its first); Terminal is `screens/panel/terminal` under the panel key `machine:{device}`, opened only by a click (the Terminal tab with none open, or "New terminal"), in the project Files shows, else on the machine with no folder named.
  Fixture stub `ui/forge_machines_stub.luau` (required by `ui/settings_stub.luau`); tests `ui/tests/forge_machines.test.luau` (rules and page) and the unit tests in `src/forge_machines.rs`.
  Left: the old window's keyboard focus zones for the page (`navigation_focus.rs`) are not carried over (Tab and the arrows are zgx's own), and the button is not on the collapsed sidebar's rail.
- **Port size:** L. New Rust binding for the two metrics RPCs, a new routed page in Luau, and the tools column. Splits cleanly: page with charts (M), Files and Terminal tabs (M), Screen tab (blocked on the `screen-share` port).
- **Notes:** Upstream now has its own one-shot `DeviceStats` RPC (`crates/rpc/src/lib.rs` line 195, `crates/engine/src/device_stats.rs`); it has no history, so the charts still need the fork's RPCs. Engine test `crates/engine/tests/it/host_metrics.rs`. iOS reference: `apps/ios/Zeron/Machines/` (`MachineViewController.swift`, `DevicesSheet.swift`).

### `device-daemon`
- **User sees:** When `zeron daemon` (a launchd agent or systemd user unit) is installed for this data dir, the desktop app attaches to that engine instead of running its own: it stops an app-started engine holding the lock, starts the installed job if nothing is listening, and waits up to 90s for it.
- **Old code (`bc422ebff`):** `crates/ui/src/state.rs` only (~940 lines from line ~335): `startup_step`, `StartupStep`, `LockHolder`, `device_daemon_installed_for`, `daemon_unit_covers`, `plist_string_value`, `systemd_environment_value`, `classify_lock_holder`, `process_environ_is_managed`, launchctl kickstart, plus unit tests in the same file.
- **Depends on (engine/client):** nothing over RPC. Reads `{data_dir}/engine.lock`, `~/Library/LaunchAgents/sh.zeron.app.plist`, `~/.config/systemd/user/zeron.service`, env `ZERON_MANAGED_ENGINE`, `ZERON_DATA_DIR`. `zeron_launch::data_dir_held` (present, `crates/launch`).
- **zgx today:** partly, by construction. zgx never embeds an engine; it uses whatever already serves the port and will not start one while another process holds the data dir (`apps/zgx/src/engine/manager.rs` `Spawner::start_if_due`, test `no_engine_starts_while_one_holds_the_data_dir`). Missing: any knowledge of the daemon unit (searched `launchd`, `systemd`, `plist`, `daemon` in `apps/zgx/src/engine`: none), so with nothing listening it starts its own managed engine, and it never stops a managed engine in favour of the daemon.
- **Port size:** M. Rust only, in `src/engine/manager.rs`. The unit-file parsing and lock-holder functions are pure and can move across with their tests.
- **Notes:** Only matters for the packaged build (`beta` feature, production data dir); dev builds use a staging engine on another port and data dir.
- **Ported (group 21):** done, Rust only. `apps/zgx/src/engine/device_daemon.rs` holds the pure helpers and the hand-off (`Handoff::look`): an app-started engine holding the lock is stopped, the installed job is started once per 90 s if nothing listens, and a device engine already holding the lock is left to come up. The real `System` is `#[cfg(not(test))]`; tests use a fake machine. Left: it has never run against a real installed daemon from zgx (tested against fakes only).

### `device-remove`
- **User sees:** Settings → Devices can remove another device from the account.
- **Old code (`bc422ebff`):** `crates/ui/src/settings/devices.rs` (`RemoveDialog`, `submit_remove`, `render_remove_dialog`).
- **Depends on (engine/client):** `Mutate {op: "removeDevice", deviceId}` (present in `crates/engine/src/rpc.rs`, `MutateParams::RemoveDevice`).
- **zgx today:** already there, from upstream. Upstream commit `91d8a0104` ("zgx: Settings → Devices removes a device") added both the engine op and the UI: `apps/zgx/ui/screens/settings/devices.luau` (row menu → Remove, confirm dialog) calling `sessions.remove_device` in `apps/zgx/src/sessions.rs` line 912. It refuses this device, an online device and Cloud machines, and says why.
- **Port size:** none.
- **Notes:** Upstream is stricter than the fork was (will not remove a device that is online now).

### `desktop-perf`
- **User sees:** Nothing directly; an idle window with a working session stopped rebuilding every sidebar row on each spinner tick, and spinners no longer froze in an inactive window.
- **Old code (`bc422ebff`):** `crates/ui/src/shell/sidebar_cull.rs` (`SidebarCull`, off-screen rows keep their slot but are not built), `motion.rs` (pulse leases), `loaders.rs` (spinner rate), `shell/spaces.rs`, `state.rs`; three of the five commits are test fixes (`attachments.rs`, `pull_requests.rs`, `typography.rs`).
- **Depends on (engine/client):** none.
- **zgx today:** not applicable. All of it works around GPUI's rebuild-on-animate model. zgx's sidebar is a virtualized keyed list whose rows update in place, and upstream measures idle and scroll cost itself (`apps/zgx/src/activity_cost_tests.rs`, `slide_bench_tests.rs`, `scroll_script_tests.rs`).
- **Port size:** none.
- **Notes:** If zgx shows idle CPU with many working sessions, start from those upstream benches rather than this patch.

### `bench-scroll`
- **User sees:** Developer knob: `ZERON_BENCH_SCROLL=<chat id>[:events[:px[:ms]]]` opens a chat, scrolls it up and down in the real window, and logs frame intervals.
- **Old code (`bc422ebff`):** `crates/ui/src/shell/bench_scroll.rs` (`start`), hooks in `shell.rs` (~line 2743) and `transcript.rs`.
- **Depends on (engine/client):** none.
- **zgx today:** no in-app equivalent, but upstream has headless ones: `apps/zgx/src/scroll_script_tests.rs` (script cost per scrolled frame), `long_thread_tests.rs`, `slide_bench_tests.rs`, and env knobs `ZERON_ZGX_TRACE_TRANSCRIPT`, `ZERON_ZGX_HEAP_STATS`, `ZERON_ZGX_REPLAY`.
- **Port size:** none (S if an in-window run against a real chat is wanted again).
- **Notes:** Dev tool only.

### `open-chat-trace`
- **User sees:** Developer knob: `ZERON_TRACE_OPEN_CHAT=1` logs the phases of opening a chat (select, rpc_subscribe, model_prepared, ui_applied, first_paint) with milliseconds since the click.
- **Old code (`bc422ebff`):** `crates/ui/src/state.rs` (lines ~45–105: `trace_open_*` helpers) and one call in `transcript.rs`.
- **Depends on (engine/client):** none.
- **zgx today:** none found for chat open (searched `trace`, `elapsed_ms` in `apps/zgx/src/chat.rs`, `main.rs`, `sessions.rs`; only `ZERON_ZGX_TRACE_TRANSCRIPT` and `ZERON_ZGX_COMPOSER_TRACE` exist).
- **Port size:** S. Rust in `apps/zgx/src/chat.rs` where a session is opened and its first messages are published, if open-chat latency becomes a question again.
- **Ported (group 21):** done. `apps/zgx/src/chat/open_trace.rs`: with `ZERON_TRACE_OPEN_CHAT=1` each phase is a line on stderr. Tests: `chat::open_trace::tests`, `ui/tests/forge_open_trace.test.luau`. Nothing left.
- **Notes:** Dev tool only; the old phase names assume the GPUI transcript pipeline.

### `pr-state-colors`
- **User sees:** Merged pull requests are always GitHub violet. Before, the merged colour followed the user's accent, so an orange accent made every merged PR orange.
- **Old code (`bc422ebff`):** `crates/ui/src/pr_ref.rs` (`merged_tint`: `#a371f7` dark, `#8250df` light), used by `change_requests.rs` and `pull_request_detail.rs`.
- **Depends on (engine/client):** none.
- **zgx today:** has the same bug. `ui/ds/tokens.luau` line 382: `pr = { open = "{success}", merged = "{accent}", closed = "{danger}", draft = "{text.tertiary}" }`; the badge reads `$zeron.pr.{state}` (`ui/ds/session_row.luau` `pr_badge`, `plugins-builtin/github/badge.luau`).
- **Port size:** S. One token value (`tokens.luau` already references `{palette.violet.500}` for a chart series; the fork used fixed `#a371f7` / `#8250df`), plus the v2 template's `ds/tokens.luau` copy.
- **Notes:** Old test `merged_stays_violet_whatever_the_accent` in `pr_ref.rs`.
- **Ported (group 4):** done. `apps/zgx/ui/ds/palettes.luau` writes `zeron.pr.merged` as the fork's fixed violet (`M.PR_MERGED`: `#a371f7` dark, `#8250df` light) for every palette theme, moved only as far as 4.5:1 on that theme's surfaces needs (it was the accent's ink, the real site of the bug: Zeron's own two themes already set a violet step). The fallback in `ui/ds/tokens.luau` and v2's copy is `{palette.violet.500}` instead of `{accent}` (`.base.json` re-blessed). Test: `themes::tests::merged_stays_violet_whatever_the_accent` (every built-in theme, each worn again with an orange and a green accent). Nothing left.

### `forge-prs`
- **User sees:** Chats hosted by a Forge engine show their PR badge. Forge hosts stamp the PR URL on the chat row instead of answering the checkout watch, so without this they showed no PR.
- **Old code (`bc422ebff`):** `crates/ui/src/forge_prs.rs` (`install`: follows `WatchForgePullRequests`, stores `state.change_requests.forge`, then reconciles watches), `change_requests.rs` (the `forge` map, used only where no host watch answered).
- **Depends on (engine/client):** `WatchForgePullRequests` and `ForgePullRequest`, `ForgePullRequestsFrame` in `crates/proto/src/forge_prs.rs` (present); engine resolver `crates/engine/src/workspace_host/forge_prs.rs` (present); registry row `preferences/forgePullRequests`, `crates/doc/src/registry/forge_prs.rs` (present); `crates/client/src/forge_prs.rs` (present, iOS).
- **zgx today:** not there (searched `ForgePullRequests`, `forge_prs` in `apps/zgx`). PR badges come from the GitHub plugin: its own `gh` lookups by repository and branch (`plugins-builtin/github/watch.luau`) plus the engine's per-session watch (`apps/zgx/src/plugins/mod.rs` `github_watch`, `pr_watch`).
- **Port size:** S–M. New Rust binding: one account-wide watch whose entries are merged into the map the plugin already reads (`gh.prs` / `zeron.github.heard`) for sessions with no answer of their own.
- **Notes:** Do together with `pr-watch-load`: the stamped URL is also the `prUrl` to pass to the checkout watch. Old test in `forge_prs.rs`.
- **Ported (group 4):** done in the host, no Luau.
  - `apps/zgx/src/forge_prs.rs` (new): `summaries` (a `WatchForgePullRequests` frame in the shape the plugin already reads; the title is `owner/repo#N` since the registry keeps none; a draft is kept as `draft`, where the GPUI badge read it as open), `laid_over` (a stamped pull request fills in only where no checkout watch answered with one) and `url`.
  - `apps/zgx/src/plugins/mod.rs`: `connect` follows `WatchForgePullRequests` on each engine connection (`watch_set_up`, with the plugin watches); `Bridge::forge_heard` keeps the map, republishes `plugin.<id>.github` for every plugin granted `github` (`gh_value` lays it under what the watches heard) and re-asks the watches, whose `prUrl` is the stamp first (`github_wanted`). A plugin that loads after the map arrived gets it on its first `watch_pr`.
  - Fixture stub: `apps/zgx/ui/github_capture_fixture.luau` plays the host's map with a stamped draft (and an Origin one). Tests: `forge_prs::tests` (the old `a_forge_pr_fills_in_only_where_no_host_answered`), `plugins::examples_tests::github_shows_the_pull_request_a_forge_host_stamped_on_its_chat` (the real plugin's badge in the shell: merged and draft on a remote device's chats, the host's own answer winning, gone with the stamp), `pr_watch_load::tests::a_watch_names_the_stamped_pull_request_then_the_transcript_s`.
  - Left: nothing for the badge. A watch that ends for a reason other than setup is not retried until the engine reconnects (the GPUI app looped every 2 s); the engine is local, so an end means it went away.

### `origin-prs`
- **User sees:** Pull requests on Cursor-hosted repos (`origin.cursor.com`, links like `cursor.com/codebase/{org}/{repo}/pull/{n}`) get the same state as GitHub ones: the sidebar badge, and the state-tinted glyph before PR links in agent replies.
- **Old code (`bc422ebff`):** only 35 lines in `crates/ui`: `pr_ref.rs` (`request_state` picks the RPC with `methods::for_forge(pr.forge)`), `markdown/chips.rs` (test for an Origin link). The rest is engine and proto.
- **Depends on (engine/client):** `PullRequestState` / `OriginPullRequestState` and `PrForge`, `parse_pr_url` in `crates/proto/src/pr.rs` (present); `crates/engine/src/source_control/origin.rs`, `pr_state.rs` (present).
- **zgx today:** not there, and the surface it extended is missing too: zgx draws no PR-state glyph on links in replies (no `PullRequestState` call anywhere in `apps/zgx`). Its PR handling is GitHub-only: `ui/screens/shell/plugin_links.luau` line 32 matches `https://github.com/…/pull/N`, and the plugin's viewer, board and lookups all go through `gh`.
- **Port size:** S for the part that still makes sense alone (an Origin PR the engine's checkout watch reports can already reach the badge through `github::summary`; verify with an Origin checkout). The link glyphs belong to the `markdown-chips` port (another list); add Origin there.
- **Notes:** Opening an Origin PR in the plugin's viewer would be new work, not a port.
- **Ported (group 4), the badge half:** an Origin pull request stamped on a chat reaches the badge through the Forge map (`apps/zgx/src/forge_prs.rs`; the engine's resolver asks either forge), in its state's colour, and `pr_watch_load` reads `cursor.com/codebase/…/pull/N` links out of a transcript as it does GitHub's (`pr_urls_in`, via `parse_pr_url`). A click on a badge or the panel home's row whose address isn't GitHub's opens the link (`zeron.open_url`) instead of the `gh` viewer: `plugins-builtin/github/watch.luau` `on_github`, used in `init.luau` and `panel_row.luau`. Fixture: an Origin entry in `ui/github_capture_fixture.luau`. Test: `plugins::examples_tests::github_shows_an_origin_pull_request_s_badge_and_opens_its_page`.
  - Left, engine: `resolve_known_url` in `crates/engine/src/change_requests.rs` asks `gh` only, so a detected Origin URL handed to the checkout watch as `prUrl` resolves to nothing. An ordinary (not Forge-stamped) chat on an Origin checkout therefore still has no badge, as in the GPUI app. Closing that needs an Origin `pr view` path in the engine, not UI work.
  - **Ported (group 17), the link half:** an Origin pull request's link in a reply carries its state's glyph as GitHub's does (`markdown-chips`: `apps/zgx/src/forge_pr_links.rs` asks `OriginPullRequestState` through `methods::for_forge`; test `each_forge_is_asked_by_its_own_method`, and the Origin link in `ui/tests/forge_pr_links.test.luau`).
  - Left, UI: `ui/screens/shell/plugin_links.luau` still matches GitHub links only.

### `pr-watch-load`
- **User sees:** PR badges keep working while the app asks GitHub far less: only the open chat and chats active in the last 48 hours are watched, and GitHub is asked only when a PR URL for the chat is already known (stamped by a Forge host, or seen in the chat's transcript, such as `gh pr create` output).
- **Old code (`bc422ebff`):** `crates/ui/src/change_requests.rs`: `recent_pr_chats` (open chat + last 48h, not an Agent's coordinator chat), `ChangeRequestClientState::note_transcript_pr` and `detected_pr_url` (the URL detector; helpers `latest_pr_url_in_message`, `pr_urls_in`, `repo_allowed`), `ChangeRequestWatchKey.pr_url`, `desired_watch_targets(…, pr_url)`, `watch_params` (adds `"prUrl"`). `crates/ui/src/state.rs`: `remember_open_transcript_pr`, `chat_github_repo`, `reconcile_change_request_watches`, `spawn_change_request_watch` (retry 2s doubling to 60s). `crates/ui/src/forge_prs.rs` (reconcile after each frame).
- **Depends on (engine/client):** `WatchCheckoutChangeRequest` with optional `prUrl` (`CheckoutChangeRequestParams.pr_url` in `crates/engine/src/rpc.rs` line 271; `watch_known_pull_request` in `crates/engine/src/change_requests.rs`; present). `zeron_proto::pr::parse_pr_url` (present). `Space.github_repo` (present). Engine test `crates/engine/tests/it/device_routing.rs`.
- **zgx today:** the engine watch is called without `prUrl`: `apps/zgx/src/plugins/github.rs` `watch_params` sends `{cwd, branch, targetDeviceId}` and `watch_key` is built from those three. With the fork's engine that watch therefore never asks GitHub and reports no PR. Badges still appear for sessions whose repository can be resolved on this Mac, because the plugin runs its own batched `gh` GraphQL lookups by repository and branch (`plugins-builtin/github/watch.luau`: on-screen or working sessions every 30s, sessions touched in the last 14 days every 12 min) and falls back to them when the engine says nothing. Sessions whose checkout is on another device get no badge. Which sessions are watched is already bounded differently: only rows the plugin shows, at most 200 (`MAX_WATCHED`, `src/plugins/mod.rs`).
- **Port size:** M. New Rust in the host (URL detection, a per-session URL map, `prUrl` in `watch_params` and in `watch_key`); no Luau needed.
- **Notes:** What the old UI did, exactly, for the port:
  1. Detection lived in `crates/ui/src/change_requests.rs` `note_transcript_pr(chat_id, entries, github_repo)`. It ran on the open chat only, from `AppState::remember_open_transcript_pr` in `state.rs`, called after the transcript's initial replay, after every applied transcript frame, and when a cached transcript was restored.
  2. It scanned message parts in order: assistant `Text` and `Reasoning` text and `Tool` output. Each `http(s)://` token was trimmed of trailing punctuation and markdown closers and parsed with `zeron_proto::pr::parse_pr_url`. A URL counted only if its `owner/repo` equalled the chat's project `Space.github_repo` (case-insensitive); with no known repo, any PR URL counted. The latest match won. A URL in a user message was kept separately and used only when no assistant or tool URL existed.
  3. The scan was incremental: per chat it stored the message count and last message id, and rescanned only the new tail when the prefix was unchanged.
  4. The URL reached the engine as the `prUrl` string field of the `WatchCheckoutChangeRequest` params, added in `watch_params` beside `cwd`, `branch` and `targetDeviceId`. Because `pr_url` was part of `ChangeRequestWatchKey`, learning a URL ended the old watch and started a new one on the next reconcile.
  5. Precedence in `reconcile_change_request_watches`: a Forge stamp (`change_requests.forge[chat].url`, from `forge-prs`) first, else the detected URL.
  6. The engine drops a URL for another repository or whose head branch is not the checkout's, then asks `gh pr view` once, again every four minutes while open, and never again once merged or closed.
  In zgx the open chat's messages are in `apps/zgx/src/chat.rs`; the detector can run there (or over what `src/plugins/records.rs` exposes) and feed `github::watch_params`. Old tests to carry over, all in `change_requests.rs`: `detects_gh_pr_create_output_and_ignores_other_repo`, `most_recent_matching_url_wins_and_forge_is_separate`, `user_quote_is_only_a_fallback`, `no_url_detects_nothing`. Also worth deciding: the plugin's own `gh` polling is the kind of load this patch removed from the engine, though it is batched (one GraphQL ask covers up to 50 repositories) and backs off on quota.
- **Ported (group 4):** done in the host, no Luau.
  - `apps/zgx/src/pr_watch_load.rs` (new): `pr_urls_in` and `Scan` (the detector: agent text, thinking and tool output over your own links, latest wins, per repository so the project's `github` is applied when asked, any pull request when the project has none), `note_frame` (reads each `WatchDocMessages` frame as it arrives: `reset` entries, upserted entries, part patches; not `append`, a finished reply comes whole), `recent` (open in a window, or active within 48 h) and `wanted` (which of a plugin's sessions to watch, each with its `prUrl`).
  - `apps/zgx/src/plugins/github.rs`: `with_pr_url`, and `prUrl` in `watch_key` (a pull request found since is another watch). `apps/zgx/src/plugins/mod.rs`: `github_watch` and `github_wake` go through `github_wanted`; sessions no longer worth a watch have their kept answer dropped; `github_refresh` asks each plugin's last list again when a chat opens or names a pull request. `apps/zgx/src/chat.rs`: one hook at the top of `View::heard_frame`, one in `open_chat`, and `open_ids()`.
  - Differences from the GPUI app: the scan is merge-only rather than count/last-id incremental (zgx drops settled entries' JSON, so the tail can't be compared), which also keeps a pull request found earlier in the run when a chat reopens to its newest few entries. A watch that fails keeps upstream's retry (2 s doubling to 5 min, set aside when the folder or device isn't there) instead of the old `mark_unsupported`.
  - Tests: `pr_watch_load::tests` (the four old ones, plus frames, recency and precedence), `plugins::github::tests::a_watch_names_the_pull_request_it_s_told_of`, `chat::stream_tests::a_pull_request_the_transcript_names_is_found_as_its_frames_come`.
  - Joined with group 1: an Agent's coordinator chat is out of the recent set, watched only while it is open (`forge_agents::coordinates`, the registry's `agent_for_chat`; `recent`'s `coordinator`). A chat that becomes a coordinator keeps its watch until the set is next re-evaluated (below).
  - Left: the plugin's own `gh` polling is unchanged; whether to cut it back is still Dan's call. The set is re-evaluated when the plugin re-asks, a chat opens, a transcript names a pull request or the stamped map changes, not on a timer, so a shown chat that ages past 48 h keeps its watch until one of those happens.

---

## Agents, MCP, agent tools, screen sharing, settings (22 patches)

Old code is read at `bc422ebff` (`crates/ui/...`); "present" means the symbol exists in the rebased tree's
`crates/`. Fork RPC constants live in `crates/rpc/src/agent_methods.rs` (re-exported as `zeron_rpc::methods`),
`crates/proto/src/{mcp,screen}.rs` (`methods` modules) and a few engine modules named below.

Three facts that apply to every entry:

- zgx has no generic engine bridge for scripts. Luau reaches the engine only through host actions and shared
  states that Rust registers (`apps/zgx/src/*.rs`, e.g. `src/updates.rs`, `src/previews.rs`), which call
  `engine::get().call("Method", json)` / `rpc.watch(...)` with string method names
  (`apps/zgx/src/engine/mod.rs`, `engine/rpc.rs`). So every port below needs a small Rust binding plus Luau;
  none is pure Luau.
- zgx links `zeron-proto` but not `zeron-engine`, `zeron-client`, `zeron-rpc` or `zeron-doc`
  (`apps/zgx/Cargo.toml`). Types the old UI took from those crates (`zeron_engine::transcript_import::*`,
  `zeron_engine::screen::ScreenViews`, `zeron_client::sleep::trailer_label`, `zeron_doc::OPUS_SAFETY_FILTER_NOTICE`)
  are read as JSON, re-declared, or need a new dependency.
- zgx searched for each feature with `rg` over `apps/zgx/{src,ui,plugins-builtin,plugins-sdk}`; the search terms
  are given where the answer is "none".

---

### `agents`
- **User sees:** Long-lived named Agents in their own sidebar section above Sessions. Each has a coordinator
  chat that plans tasks, starts worker chats and reports; the user creates one from a sheet, watches its task
  board and memory in a right-pane tab, answers its decisions on a card in the chat, and can Refresh it onto a
  new coordinator chat.
- **Old code (`bc422ebff`), by sub-feature (each is a port task):**
  1. *Registry follow and Sessions filter.* `crates/ui/src/agents.rs` (`install` follows `WATCH_AGENTS`,
     `visible_agents`, `agent_status`/`AgentStatus`, `host_target`/`with_target`); `state.rs`
     (`AppState::agents`, `agent_for_chat`, the Sessions filter near line 4084 that drops coordinator chats).
  2. *Sidebar Agents section.* `shell/agents_sidebar.rs` (`render_agents_section`, `render_agent_row`,
     `agent_row_status`, `agent_name_line`, `agent_tile`; statuses Needs you / Working / New reply / Idle;
     `running_agent_side_chats` + `render_running_agent_side_chat` list a coordinator's direct side chats while
     Working); `shell/spaces.rs`, `shell/session_lanes.rs` (small hooks).
  3. *New Agent sheet.* `shell/agent_sheet.rs` (`NewAgentSheet`, `open_new_agent_sheet`, `submit_new_agent`;
     name, projects, coordinator harness/model, autonomy, optional first directive that grows then scrolls);
     form rules in `agents.rs` (`project_selectable`, `toggle_project`, `draft_host`, `draft_problem`,
     `create_agent_params`).
  4. *Agent pane (right-pane tab: Board, Memory, Settings).* `shell/agent_pane.rs` (`AgentPane`, `AgentTab`,
     `sync_agent_detail_watch`, `render_agent_board`/`render_task_card` with Cancel, `render_agent_memory`
     (read-only), `render_agent_settings`: Name, Icon and colour, Autonomy, Limits, State with Pause/Resume and
     Archive-with-confirm); board rules in `agents.rs` (`board_columns`, `BoardColumn`, `latest_check`,
     `worker_chat`, `step_limit`). Opening a coordinator chat does not open the pane; the session menu does.
  5. *Decision card (`ask_human`).* `transcript/ask_card.rs` (`AskCards`, `follow_prompts`, `answer_prompt`,
     `render_ask_card`: question, a button per option, "Other…" typed answer; open/answered state comes from
     the host's `InboxItem`), hooked in `transcript.rs`.
  6. *Refresh.* `shell/agent_pane.rs::refresh_agent_coordinator`; callers: header button in `shell/tabs.rs`
     (~685-751), Refresh row in the Agent row's menu `shell/sidebar_sections.rs`, session-card row
     `shell/session_lanes.rs` (~374-420), `shell.rs` (~11649-11743), `shell/side_chats.rs`.
  7. *Rename.* `shell.rs` (`open_rename_chat` routes a coordinator to `ChatRenameSurface::AgentRow`,
     `open_rename_agent_in_pane`), `shell/agents_sidebar.rs` (double-click, menu offers Rename and Copy only),
     `shell/agent_pane.rs` (double-click name, Settings → Name), `/rename`.
  8. *"Started worker / Started chat" line.* `transcript.rs` (`RowKind::StartedChat`, ~1105, 1615, 8457): each
     `start_worker`/`create_chat(s)` call is one clickable line instead of folding into the tool group.
- **Depends on (engine/client):** `WATCH_AGENTS`, `CREATE_AGENT`, `UPDATE_AGENT`, `AGENT_DETAIL`,
  `WATCH_AGENT_DETAIL`, `AGENT_LEDGER`, `AGENT_ANSWER`, `REFRESH_AGENT`, `READ_AGENT_MEMORY`, `LIST_HARNESSES`,
  `LIST_MODELS`, and `Mutate { op: "renameChat" }` (the engine's `rename_chat_with_agent` renames Agent and
  chat in one write, `crates/engine/src/rpc.rs` ~2247): all present. Proto:
  `zeron_proto::agents::{AgentRow, AgentPatch, AgentState, Autonomy, AgentLimits, AgentDetail, InboxItem,
  agent_for_chat, validate_name}`, `agent_ledger::{Ledger, Task, TaskStatus, CheckResult, LedgerOp}`,
  `agent_messages::started_chats`: all present. `AGENT_DIRECTIVE` and `WRITE_AGENT_MEMORY` exist but the
  desktop never called them.
- **zgx today:** All eight sub-features are ported: 1, 2, 5, 6, 7 and 8 in port group 1 (core), 3 and 4 in
  group 8 (management); all under the `forge_agents` name so they stay clear of zgx's harness "agents",
  `src/agents.rs`.
  - *Host:* `apps/zgx/src/forge_agents.rs` follows `WatchAgents` and publishes shared `forge.agents`
    (`{ ready, agents }`: archived dropped, oldest first, each with its tile's glyph and tint) and
    `forge.agents.inbox` (the prompts of each Agent a card follows: `AgentDetail` then `WatchAgentDetail`,
    refcounted by `forge.agents.follow`/`unfollow`, restarted on reconnect, no polling). Actions
    `forge.agents.answer` (`AgentAnswer`), `forge.agents.refresh` (`RefreshAgent`), `forge.agents.rename`
    (`validate_name`, then `Mutate renameChat`); host-owned calls carry `targetDeviceId` for another device.
    It also turns a reply's `ask_human` part into a `forge_ask` block and `start_worker`/`create_chat(s)` parts
    into `forge_started` blocks (four small hunks in `src/chat.rs`; compact mode keeps the card and folds the
    lines).
  - *Wrapper:* `ui/account/forge_agents.luau` (`now`, `inbox`, `for_chat`, `workers`, `status`, `card`, and the
    calls). Fixture stub: `ui/forge_agents_stub.luau`, required by `shell_fixture` and `chat_fixture`.
  - *Sidebar and title bar:* `ui/screens/shell/forge_agents.luau`: the Agents section over the sessions (tile,
    name, Needs you / Working · N workers / New reply / Paused / Error / Idle, the coordinator's working side
    chats under it), inline rename (double-click or menu; the 60-character rule), the row menu (Rename,
    Refresh, copies) and the title bar's Refresh on a coordinator chat. `screens/shell/sidebar.luau` gains the
    section and drops coordinator chats from Sessions; `title_bar.luau` gains the button (a few lines each).
  - *Transcript:* `ui/ds/forge_blocks.luau` is a small registry of block builders the transcript asks before
    its own kinds (one dispatch in `ds/transcript.luau`); `ui/screens/chat/forge_agent_blocks.luau` registers
    the `ask_human` card (option buttons, "Other…", waiting / open / answered / closed and why) and the
    Started worker / Started chat lines. Other ports that need their own transcript block can register the
    same way.
  - *Management host (group 8):* `src/forge_agents/manage.rs` holds the rules (what a row says of its
    settings, the Board a ledger makes, what the form sends, what a settings change patches, which harnesses
    and models a coordinator is offered); `src/forge_agents.rs` makes the calls. Each registry row also carries
    `autonomy`, `width`, `attempts`, `home`, `icon`, `tint_key` and `projects`, and `forge.agents` says `here`.
    New shared values: `forge.agents.detail` (per followed Agent `{ read, reachable, board, memory }`, from the
    same `AgentDetail`/`WatchAgentDetail` follow as the inbox) and `forge.agents.look` (the picker's icons and
    tints, the limits' bounds). New actions: `forge.agents.create` (`CreateAgent`, forwarded to the form's
    host), `forge.agents.update` (`UpdateAgent`: look, autonomy, limits, state), `forge.agents.cancel_task`
    (`AgentLedger` update to cancelled), `forge.agents.memory` (`ReadAgentMemory`), `forge.agents.harnesses`
    and `forge.agents.models` (`ListHarnesses`/`ListModels` on the would-be host). Everything that acts for the
    person (create, update, cancel_task, and group 1's answer, refresh and rename) is refused in a plugin or
    template preview (`plugins::preview::BLOCKED`).
  - *New Agent sheet (group 8):* `ui/screens/shell/forge_agent_sheet.luau`, a `ds.Dialog` opened from the "+"
    in the Agents section's header (the section now shows as soon as the registry is read, even with no
    Agent): name with its tile (the tile opens the icon and colour picker), projects
    (one host: once one is picked only that device's can join), the would-be host's harnesses (first offered
    picked) and the harness's models (its default picked; a `ds.Select` where the old desktop had chips),
    autonomy with its hint, optional first directive. Create Agent makes it on its host and opens its
    coordinator chat; a refusal is said under the form. Form rules: `ui/account/forge_agent_rules.luau`.
  - *Agent pane (group 8):* `ui/screens/panel/forge_agent_pane.luau`, a tab of the coordinator chat's panel. It
    is kept as a plugin-kind tab under the reserved plugin id `forge.agent` (so `screens/panel/state.luau` is
    untouched) and drawn by the app: `screens/panel/init.luau` asks the module for the tab's title and body
    (four small hunks, mirrored in `ui/templates/zeron-v2/screens/panel/init.luau`). Opened from the title
    bar's board button on a coordinator chat, the Agent row's menu (Open Board, Agent Settings) and an "Agent"
    row (letter A) on the panel's home in a coordinator chat; opening the chat alone does not open it. Head:
    tile, name (double-click renames), "Autonomy · on Device · Paused". Board: the ledger's tasks in Running,
    Verifying / Review, Pending, Blocked, Done, Cancelled (only columns with a task), each card with its
    attempt count, newest check, worker link (opens as a panel tab) and a hover Cancel while open. Memory:
    the home folder's files, read-only, markdown. Settings: Name, Icon and colour, Autonomy, Limits, Pause /
    Resume, Archive with a confirm, and the home path. The host is followed only while the pane shows.
  - *Tests:* `src/forge_agents.rs`, `src/forge_agents/manage.rs` and `src/chat.rs` unit tests;
    `ui/tests/forge_agents_sidebar.test.luau`, `ui/tests/forge_agents_blocks.test.luau`,
    `ui/tests/forge_agent_sheet.test.luau`, `ui/tests/forge_agent_pane.test.luau`.
  - *Left:* Agents on the collapsed rail (it has no
    section, so it keeps listing a coordinator chat as a session); the `agent-row-sleep` line (group 21);
    `/rename` in a coordinator chat goes through the session rename, which already renames both; no Refresh
    row on the session card. The card was checked against fixtures and `AgentAnswer` against a real engine,
    not yet against a harness that calls `ask_human` live. The sheet and pane were checked against fixtures
    and against a real engine on the mock harness (created with a directive, memory read, look / autonomy /
    limits / pause / archive written, a seeded task cancelled from the Board), not yet with a live coordinator
    filling the Board itself. Memory stays read-only
    (`WriteAgentMemory` and `AgentDirective` are still uncalled, as on the old desktop). The sheet does not
    offer worker defaults or connectors (nor did the old one).
  Reusable pieces still unused: the composer's question pill (`ui/ds/composer_ask.luau`,
  `screens/chat/asks.luau`). Side-chat lanes exist but are off (`chat_lanes_enabled` false,
  `ui/screens/chat/lanes.luau`), so a Started line opens its chat as a panel tab.
- **Port size:** L overall. (1) S: one Rust watch + filter in `src/sessions.rs`. (2) M. (3) M. (4) L: three
  tabs, a host-forwarded watch, settings writes. (5) M. (6) S. (7) S: the write exists; add the gestures on the
  Agent row and the 60-character `validate_name` message. (8) S: needs `started_chats` in `src/chat.rs`'s
  tool-row builder.
- **Notes:** Do (1) first; until then zgx shows coordinators as sessions with no way to answer a decision, so
  (5) is the most urgent visible gap. Host-only calls must carry `targetDeviceId` when the Agent's host is
  another device (`agents.rs::with_target`). Tests that describe the behaviour: `agents.rs` (mod tests),
  `shell/agent_rename_tests.rs`, `shell/chat_rename_tests.rs`, `shell/agents_sidebar.rs` (tests),
  `transcript/ask_card.rs` (`the_card_answers_through_the_host_and_then_reads_answered`), `state.rs`
  (`agent_coordinators_leave_sessions_for_the_agents_section`), `shell/sidebar_sections.rs`
  (`a_coordinator_chat_header_offers_refresh_and_other_chats_do_not`). Docs: `docs/agents.md`,
  `docs/plans/2026-10-24-agents.md` (in the rebased tree). iOS has all of it: `apps/ios/Zeron/Agents/*`
  (`AgentsHome`, `NewAgentViewController`, `AgentViewController`, `AgentPrompt`, `AgentDetailFollow`,
  `AgentMemoryViewController`), `Session/AgentSessionChrome.swift`. Related patches outside this list:
  `agent-row-sleep`, `agent-message-lines`, `side-chats`, `running-subagents-card`.

### `agent-icons`
- **User sees:** Each Agent has an icon (one of 60) and a tint (one of 11), picked from a tile beside the name
  in the New Agent sheet or under Settings → Icon and colour; rows and the Agent header draw the icon over a
  wash of the tint.
- **Old code (`bc422ebff`):** `crates/ui/assets/agent-icons/*.svg` (60 Solar Linear icons);
  `crates/ui/src/agents/look.rs` (`BUNDLED`, `path`, `load`: serves them to the SVG renderer);
  `shell/agent_look.rs` (`look_tile`, `look_picker`, `LookPick`); call sites in `shell/agent_sheet.rs`,
  `shell/agent_pane.rs`, `shell/agents_sidebar.rs` (`agent_tile`); `icons.rs`.
- **Depends on (engine/client):** `zeron_proto::agents::look::{ICONS, TINTS}` present; `AgentRow.icon`/`tint`
  and `AgentPatch` via `UPDATE_AGENT`/`CREATE_AGENT` present.
- **zgx today:** The tile is ported (port group 1): the 60 SVGs are in `apps/zgx/ui/assets/agent-icons/`, and
  `ui/ds/agent_tile.luau` draws an Agent's icon, emoji or initial over an 18% wash of its tint (neutral without
  one), used by the sidebar's Agents rows. The host resolves the glyph and tint
  (`src/forge_agents.rs` `agents_value`, from `look::glyph`/`look::tint`), and a test there holds the bundled
  files to `look::ICONS`. The picker is ported too (port group 8): `ui/ds/agent_picker.luau` is a row of tint
  swatches (none first, the chosen one ringed) over a scrolling grid of the icons (none first, showing the
  initial; the chosen one washed in the tint), fed by the host's `forge.agents.look` (`look::ICONS`/`TINTS`).
  The New Agent sheet opens it from the tile beside the name; the Agent pane's Settings shows it under Icon
  and colour and writes each pick through `forge.agents.update` (`UpdateAgent`; "none" clears the field).
  Tests: `ui/tests/forge_agent_sheet.test.luau`, `ui/tests/forge_agent_pane.test.luau` (picker cases),
  `src/forge_agents/manage.rs` (`the_pickers_offer_every_icon_and_tint`). As on the old desktop the picker offers no
  free-text emoji (one set elsewhere still draws), and tint names are the host's English.
  `ui/ds/agent_look.luau` is a harness's mark, not this.
- **Port size:** S. Copy 60 SVGs into `ui/assets`, one tile component, one picker grid; no new binding beyond
  the Agent ones.
- **Notes:** Only meaningful after `agents` sub-features 2-4. `icon` may also be free text (an emoji); clients
  fall back to the initial for a name they don't bundle. Old test: `agents/look.rs`
  (`every_offered_icon_is_bundled_and_parses`). iOS: `apps/ios/Zeron/Agents/AgentTile.swift`. Licence: Solar
  Icons, CC BY 4.0 (keep the notice).

### `mcp-servers`
- **User sees:** Settings → MCP lists the user's own MCP servers (stdio, HTTP/SSE, OAuth): add, edit, enable,
  refresh, remove, sign in/out in the browser, import from `~/.cursor/mcp.json` and `~/.claude.json`. The
  composer footer shows a chip with up to three server logos (+N, amber ring when one needs sign-in) whose
  popover lists the servers with Login.
- **Old code (`bc422ebff`):** `crates/ui/src/settings/mcp.rs` (`McpPage`, `Editor`, `render_row`,
  `render_editor`, `start_oauth`/`spawn_oauth_poll`, `status_label`, `import_notice`); `composer_tools.rs`
  (`tools_rows`, `tools_stack`, `server_needs_auth`, `enabled_tools_count`: pure model for the chip);
  `pickers.rs` (`ensure_mcp`, `begin_mcp_login`, `footer_tools_chip`, `render_tools_popover`);
  `settings.rs`/`settings/search.rs`/`shell.rs` (nav entry, search row, Escape arm).
- **Depends on (engine/client):** `zeron_proto::mcp::methods::{LIST_MCP_SERVERS, UPSERT_MCP_SERVER,
  DELETE_MCP_SERVER, SET_MCP_SERVER_ENABLED, TEST_MCP_SERVER, START_MCP_OAUTH, POLL_MCP_OAUTH,
  REVOKE_MCP_OAUTH, IMPORT_MCP_SERVERS}`: present (`crates/proto/src/mcp.rs`, served by
  `crates/engine/src/mcp_servers/`). Types `McpServerView`, `McpServerPublic`, `McpSecretPatch`,
  `McpConnectionKind`, `McpRuntimeStatus`, `McpOAuthPresence`, `McpIconData`: present.
- **zgx today:** Ported (settings page). Rust `apps/zgx/src/mcp_servers.rs`: actions `fork.mcp.list`,
  `.save`, `.set_enabled`, `.remove`, `.refresh`, `.sign_in`, `.sign_out`, `.import` over the nine calls (the
  OAuth poll, its 700 ms × 90 tries and the 500 ms refresh floor live there; server icons are written to
  `<engine data>/fork-mcp-icons/` since `ui.image` takes files). Luau: store `ui/account/mcp.luau`, page
  `ui/screens/settings/mcp.luau` (Settings → Devices → MCP servers: list, kind picker, editor, remove
  confirm), registered in `ui/screens/settings/init.luau`. Stub `ui/mcp_stub.luau`, fixture
  `ui/mcp_fixture.luau`, tests `ui/tests/settings_mcp.test.luau` and the module's own.
- **Port size:** Settings page done. Left: the composer chip and popover (M). It needs a slot in the composer
  footer (`ui/screens/chat/composer.luau`, a zeron-v2 copy) and `tools_rows`/`tools_stack` in Luau over
  `account/mcp` `servers`; nothing else is missing for it.
- **Notes:** The chip is optional polish. Page subtitle must keep saying which agents get
  the servers (ACP agents and Cursor runs; native drivers keep their own MCP config). OAuth/bearer servers are
  proxied by the engine (`mcp_servers/proxy.rs`), so the UI never handles tokens beyond the editor's secret
  fields: those are the editor's anonymous `ui.use_state`, sent once as `fork.mcp.save`'s argument, never a
  named, shared or persisted state or a log line, and an engine error that quotes a typed value has it struck
  out (`scrubbed`). A server only ever names its saved secrets. Every action but `list` is refused to a
  template in preview (`plugins/preview.rs` `BLOCKED`). Differences from GPUI, on purpose: editing a server
  that is off leaves it off (GPUI's `to_upsert` re-enabled it); a server just saved or turned on is probed
  at once so its row does not read "Off" until a session uses it; row actions are in a ⋯ menu, Remove asks
  in a dialog, and notices ("Signed in", "Imported 2 servers") are toasts.
  Old tests: `settings/mcp.rs` (tests, incl. `every_page_state_renders`), `composer_tools.rs` (tests).
  Docs: `docs/mcp.md`, `docs/mcp-oauth-session-proxy.md`. No iOS equivalent.

### `secure-input`
- **User sees:** When an agent calls `secure_input`, the chat shows a masked field with the label, the reason
  and what Zeron will do with the value, plus Provide / Decline; a banner and sound announce it. It also works
  for chats hosted on another device.
- **Old code (`bc422ebff`):** `crates/ui/src/secure_input.rs` (`install`, `SecureInputs` global, `with_panel`/
  `panel` under the last transcript row, `SecretField`: own key handler, zeroizing buffer, no undo/draft/copy,
  `submit`); `host_follow.rs` (`remote_hosts`, `install`/`follow`: follows a watch on the open chat's host and
  on hosts running a turn); `transcript.rs` hook; `Cargo.toml` (`zeroize`).
- **Depends on (engine/client):** `WATCH_SECURE_INPUT`, `SUBMIT_SECURE_INPUT` (with `targetDeviceId`): present.
  `zeron_proto::secure_input::{SecureInputPrompt, SecureInputRequest}`: present.
- **zgx today:** Ported (core). Rust `src/agent_tools/secure_input.rs` (shared `fork.secure_input`, action
  `fork.secure_input.answer`) over `src/agent_tools/follow.rs` (the port of `host_follow`: this engine always,
  plus the open chat's host and hosts running a turn, named by `ui/screens/agent_tools.luau` `remote_hosts`).
  Luau: wrapper `ui/account/agent_tools.luau`; the card `ui/screens/chat/tools/secure_input.luau` in the tray
  over the composer (`ui/screens/chat/tool_tray.luau`, mounted by `session.luau`); banner + request chime once
  per request (`ui/screens/agent_tools.luau`). Stub `ui/agent_tools_stub.luau`, fixture
  `ui/agent_tools_fixture.luau`, tests `ui/tests/agent_tools_secure_input.test.luau` and the module's own.
- **Port size:** Done. Left: the tray is on the chat page only, not in split panes or side-chat lane tabs
  (`lane_tab.luau` is a zeron-v2 copy); a request for those chats is still announced and answerable by opening
  the chat.
- **Notes:** The secret leaves the app only as `secret` of one `SubmitSecureInput`. It is held in the card's
  anonymous `ui.use_state` (never `ui.state`/`ui.shared`/`ui.persist`, never a draft), cleared before the call
  is made, and nothing logs it or puts it in an error; the fixture logs its length only. Unlike GPUI's
  zeroizing buffer, the Luau string and the RPC frame live until collected: moving the buffer into the host
  needs a native secure field that hands its value straight to Rust, which zgx does not have. The answer
  action is refused to a template in preview (`plugins/preview.rs` `BLOCKED`).
  `follow.rs` is shared with `sleep`. Tests: `secure_input.rs`
  (`a_request_on_another_host_shows_for_its_chat_and_is_answered_there`), `host_follow.rs`
  (`only_reachable_hosts_of_open_or_running_chats_are_followed`), engine `crates/engine/tests/it/secure_input.rs`.
  iOS: `apps/ios/Zeron/SecureInput/SecureInput.swift`.

### `sleep`
- **User sees:** A chat whose agent called `sleep` shows "Sleeping · wakes in …" with the reason and a Wake now
  button where the working indicator goes; when the wake arrives, the long wake prompt is drawn as a
  "Woke after …" pill instead of a page of text.
- **Old code (`bc422ebff`):** `crates/ui/src/agent_sleep.rs` (`install`, `SleepingChats` global, `trailer`,
  `row_label`, `wake_now`, `extract_wake_badge`); `badges.rs` (extractor list); `transcript.rs` hook;
  `host_follow.rs` for other hosts.
- **Depends on (engine/client):** `WATCH_SLEEPS`, `WAKE_NOW` (relay-forwardable): present.
  `zeron_proto::sleep::{SleepRecord, SleepResult, wake_prompt}`: present. Labels:
  `zeron_client::sleep::{trailer_label, wake_badge_label}` present, but zgx does not link `zeron-client`.
- **zgx today:** Ported (core). Rust `src/agent_tools/sleep.rs` (shared `fork.sleeps`, action
  `fork.sleep.wake` → `WakeNow` on the engine that holds the sleep, `wake_chip`); `src/chat.rs` `message()`
  draws a delivered wake prompt as its chip ("Woke after …", the reason beside it; Copy still gives the
  prompt). Luau: `ui/screens/chat/tools/sleep.luau` ("Sleeping · wakes in …", the reason, Wake now) in the
  tray over the composer. Tests `ui/tests/agent_tools_sleep.test.luau` and the module's own. Upstream's own
  "chat sleep" (the person snoozing a chat) and Cloud machine sleep are untouched and separate.
- **Port size:** Done. Left: the line sits over the composer rather than where the working indicator goes
  (the transcript's trailer is upstream's, and a zeron-v2 copy); not shown in split panes or lane tabs.
- **Notes:** Shares `follow.rs` with `secure-input`. Labels are re-implemented in Luau (`Sleep.gap`, mirroring
  `zeron_client::sleep::describe_gap`) since zgx does not link `zeron-client`; the wake chip's words come from
  `zeron_proto::sleep::wake_message`. Wake now is refused to a template in preview. The
  sidebar row label is the separate `agent-row-sleep` patch (group 21): `fork.sleeps` is there for it. Tests: `agent_sleep.rs`
  (`a_delivered_wake_becomes_a_badge`, `a_sleep_on_another_host_shows_for_its_chat_and_is_woken_there`),
  `crates/client/src/sleep.rs`, engine `tests/it/sleep.rs`. iOS: `apps/ios/Zeron/Sleep/AgentSleep.swift`,
  `SleepDirectory.swift`.

### `notify-user`
- **User sees:** An agent's `notify_user` ping appears as a desktop banner (also relayed from other devices);
  clicking it opens the chat; high urgency also plays the input sound.
- **Old code (`bc422ebff`):** `crates/ui/src/agent_notify.rs` (`install`, `follow`, `should_show`: relayed
  pings skip this device's own echo and anything older than two minutes, `show` → `crate::notify::post`).
- **Depends on (engine/client):** `WATCH_NOTIFY_USER`, `WATCH_AGENT_NOTIFY`: present.
  `zeron_proto::notify_user::NotifyUserEvent`: present.
- **zgx today:** Ported (core), as the zgx watcher. Rust `src/agent_tools/notify_user.rs` follows
  `WatchNotifyUser` and `WatchAgentNotify` (`follow::local`, re-asked with back-off while signed out) and
  posts each ping with `zeron_notify::post` (a click opens the chat, `src/links.rs`), under the banners switch
  (`settings::desktop_banners`, `notificationsEnabled` in `ui-settings.json`). It publishes
  `fork.notify_user` `{ seq, urgency, chat }` (never the words), and `ui/screens/agent_tools.luau` rings the
  request chime once for a high one. Tests: the module's own (the GPUI rules, plus the opening frame and an
  unknown device id), `ui/tests/agent_tools_notify_user.test.luau`.
- **Port size:** Done.
- **Notes:** Banners need the app running (as in GPUI). Having the engine post through
  `desktop_notify::post_for` instead would keep them with the app closed; that is an engine change and still
  open, and if taken this watcher should go, or pings show twice. `ask_human` relies on this banner. Tests:
  `agent_notify.rs` (`local_pings_always_show`, `relayed_pings_skip_this_device_and_stale_ones`), engine
  `tests/it/notify_user.rs`. iOS: `apps/ios/Zeron/AgentNotify/AgentNotifyCenter.swift`.

### `open-url`
- **User sees:** When an agent calls `open_url`, the page opens in the session's in-app browser tab or the
  system browser, following the agent's target or the "Open links in Zeron" setting; once across windows.
- **Old code (`bc422ebff`):** `crates/ui/src/shell/agent_open_url.rs` (`install`, `claim`/`rebase` by
  generation so each request opens once, `in_app`, `Shell::open_agent_url`); wiring in `shell.rs`, `lib.rs`.
- **Depends on (engine/client):** `WATCH_OPEN_URL`: present. `zeron_proto::open_url::{OpenUrlEvent,
  OpenUrlTarget}`: present.
- **zgx today:** Ported (core). Rust `src/agent_tools/open_url.rs` follows `WatchOpenUrl` (one watch for the
  app, `follow::local`) and publishes each new request as `fork.open_url` `{ seq, url, target, chat }`;
  `ui/screens/agent_tools.luau` `open` takes a `seq` once across windows and reloads
  (`fork.agent_tools.fresh`) and opens it in the browser tab beside what's open (`Links.panel`) when the agent
  said "internal", or said nothing and "Open links in" is Zeron (`Links.in_app`), else through the existing
  `open_url` host action. Tests: the module's own, `ui/tests/agent_tools_open_url.test.luau`.
- **Port size:** Done.
- **Notes:** First frame is the latest past request (generation 0 before any); it is not reopened on reconnect
  or after an engine restart. The in-app tab opens beside whatever chat or page the window shows, as GPUI did,
  not necessarily the chat that asked (`chat` is published for whoever wants that). In a template preview the
  system-browser path is refused like any link (`open_url` action).
  Tests: `agent_open_url.rs` (`in_app_needs_an_internal_target_an_embedding_platform_and_a_session`,
  `each_generation_is_claimed_once_and_a_restart_rebases`), engine `tests/it/open_url.rs`. No iOS equivalent.

### `computer-use`
- **User sees:** When an agent asks to control the desktop, the chat on the host's own machine shows an
  Approve / Deny panel (with banner and sound); an approved chat shows a quiet "Computer use approved" line
  with a mouse badge and Revoke.
- **Old code (`bc422ebff`):** `crates/ui/src/computer_use.rs` (`install`, `ComputerUse` global, `with_panel`,
  `request_panel`, `approved_line`, `answer_elsewhere`); `computer_badge.rs` (`indicator`);
  `assets/icons/mouse.svg`; `transcript.rs` hook.
- **Depends on (engine/client):** `WATCH_COMPUTER_USE`: present. Approval is deliberately not an RPC:
  `zeron_engine::computer_use::{approve,deny,revoke}_from_desktop` in-process, or
  `computer_use::desktop_socket::send` to `{data_dir}/computer-use.sock`: present. Proto
  `computer_use::{ComputerUseState, ComputerApprovalRequest}`: present. Capture/input stay in
  `crates/computer`, `crates/capture`, `crates/engine/src/computer_use*`.
- **zgx today:** Ported (core). Rust `src/agent_tools/computer_use.rs`: `WatchComputerUse` → shared
  `fork.computer_use`, and a client for the engine's desktop socket (`send`, one JSON line). Luau: the
  request's card (Review… / Deny) and the approved line (Revoke) in the tray
  (`ui/screens/chat/tools/computer_use.luau`), banner + chime once per request. Approve is in a consent window
  of its own (`ui/computer_use_consent.luau`, sheet `ui/screens/chat/tools/computer_use_consent.luau`), opened
  by Review…: in zgx the app's process also runs the main window's scripts, which plugins and templates can
  stand in for, so the main window holds only deny/revoke (`fork.computer_use.answer`, refused in a template
  preview) and the consent window's host (no plugins, no templates) alone holds `fork.computer_use.decide`.
  Tests: the module's own (incl. the socket line, and that the main window's action has no approve),
  `ui/tests/agent_tools_computer_use.test.luau`, `ui/tests/agent_tools_computer_use_consent.test.luau`.
- **Port size:** Done. Left: the mouse badge (`computer_badge.rs` `indicator`) on the sidebar row is not
  ported; the approved line uses the `cursor` icon.
- **Notes:** zgx always runs the engine in another process, so only the socket path applies. The socket
  accepts a peer only if its executable sits beside the engine's (`desktop_socket.rs` `same_bundle`) and it is
  not a descendant of the engine. A packaged Zeron.app passes (`Contents/MacOS/zeron` beside
  `Contents/MacOS/Zeron Engine`); a dev zgx (`apps/zgx/target/...` vs `target/debug/zeron-engine`) is refused,
  so dev builds cannot approve without relaxing that check (left as is; to try it in development copy the
  engine beside the zgx binary and point `ZERON_ZGX_ENGINE_BIN` at it; `ZERON_ZGX_COMPUTER_USE_REVIEW=1` serves
  devtools on the consent window, development builds only). Only shown for chats this device hosts. Engine
  tests: `tests/it/computer_use.rs`. Doc: `docs/agent-mcp.md`. No iOS equivalent (approval is host-desktop only).

### `screen-share`
- **User sees:** A Screen tab in the right pane shows the display of the machine hosting the chat: one still on
  open, "Go live" for video with pointer and keyboard control. Settings → Devices → This device has "Allow
  screen sharing from my other devices" (off by default).
- **Old code (`bc422ebff`):** `crates/ui/src/shell/screen_surface.rs` (`ScreenSurface`, `ScreenSurfaceState`,
  `grab_still`, `toggle_live`, `Shell::add_screen_surface`/`suspend_screens`, `decode_screen_frame`);
  `shell/screen_input.rs` (`content_rect`, `normalize`, `keycode_for`, `modifier_transitions`: gpui events →
  `zeron_screen_wire::InputEvent`); `settings/screen_share.rs` (`ScreenShareRow`); `settings/devices.rs`;
  `Cargo.toml` (`zeron-capture`, `zeron-screen-wire`, `core-video`). The live half later moved to
  `shell/screen_live.rs` (see `desktop-remote-control`).
- **Depends on (engine/client):** `zeron_proto::screen::methods::{GET_SCREEN_CAPABILITY, CAPTURE_SCREEN_FRAME,
  START_SCREEN_SHARE, STOP_SCREEN_SHARE, GET_SCREEN_SHARE_SETTINGS, SET_SCREEN_SHARE_SETTINGS}`: present.
  `zeron_engine::screen::{ScreenViews, ViewSession, ViewStatus, LinkStats}` (viewer dial, linked into the UI
  process): present. `zeron_capture` (decode), `zeron_screen_wire::InputEvent`: present.
- **Desktop's role:** Both. As host, everything is in the engine and stays there: `crates/engine/src/screen/`
  (`host.rs`, `media.rs`, `quic.rs`, `stun.rs`, the opt-in store), `crates/capture` (capture, encode, virtual
  displays), `crates/screen-wire` (wire format), `crates/computer` (input injection). The only host-side UI is
  the opt-in switch. As viewer, the old window dialled the host peer-to-peer from the UI process
  (`screen/view.rs` `ScreenViews`), decoded with `zeron_capture` and painted frames.
- **zgx today:** Ported, both halves.
  The host opt-in switch: Settings → Devices → This device, "Allow screen sharing from my other devices", off
  until turned on. Actions `fork.screen.sharing`, `fork.screen.set_sharing` (this window's own engine only),
  the row `ui/screens/settings/screen_share.luau` (one hunk in `devices.luau`, found by Settings' search),
  tests `ui/tests/screen_share_settings.test.luau`. So iOS can view a zgx desktop.
  The Screen tab: the panel's empty page offers "Screen" (`screens/panel/home.luau`, one line), a plugin-kind
  tab under the reserved id `forge.screen` drawn by `ui/screens/panel/forge_screen_pane.luau` (two small hunks
  in `screens/panel/init.luau` and its zeron-v2 copy). One still on open, "Go live" (or a click on the still),
  a Live badge, pointer, wheel and keys to the host while live over a link that carries input; leaving the tab
  stops it. The viewer core is `apps/zgx/src/screen_share/`: `surface.rs` (the old state machine and notes),
  `live.rs` (one worker thread a share, on a connection of its own to the engine: `StartScreenShare` →
  `ConnectScreen` → `WatchScreen`, input and feedback out, `DisconnectScreen` + `StopScreenShare` on the way
  out, and at quit), `decode.rs` (VideoToolbox → `CVPixelBuffer` → zgx `NativeSurface`, shown by
  `ui.image { src = "host:fork.screen.<key>" }`), `input.rs` (the old `screen_input.rs`), `conn.rs`, and
  `mod.rs` (a window's views: actions `fork.screen.open`/`close`/`live`/`input`, shared `fork.screen.views`;
  open, live and input are refused to a template in preview, `plugins/preview.rs` `BLOCKED`). Luau wrapper
  `ui/account/screen.luau`, stub `ui/screen_stub.luau`, tests `ui/tests/screen_tab.test.luau` and each module's
  own (the share and a whole view run against a fake engine).
  Route taken: the engine's local view RPCs, not `zeron-engine` linked into the window. For control over them
  the engine gained two local-only calls (`crates/proto/src/screen.rs`, `crates/engine/src/screen/mod.rs`,
  refused over the relay): `SendScreenInput {sessionId, events}` and `ScreenViewFeedback {sessionId, keyframe,
  decodeDropped, renderDropped, decodeLatencyMicros}`; `WatchScreen` items now also carry `frameId`, `input`
  and `link`. macOS only (the decoder); elsewhere a view says it is unavailable.
- **zgx gaps (worked around):** the secondary and middle buttons reach a script as whole clicks only
  (`context_menu`, `on_aux_click`), so they go to the host as down+up where clicked: no right or middle drag.
  `on_key_up` gives a key's name, not its `code` (a table of what went down stands in). A modifier pressed
  alone reaches no `on_key` (`ui.modifiers` stands in: no fn or caps lock, left and right not told apart).
- **Notes:** Do the opt-in switch on its own, early: it unblocks the iOS viewer against zgx desktops. The
  setter is local only (never relay-forwarded). Nothing may capture while the tab is hidden (old rule:
  `suspend_screens`). Tests: `screen_surface.rs` (state machine tests), `screen_input.rs`,
  `settings/screen_share.rs` (`the_switch_mirrors_this_engine_and_reverts_a_failed_save`). Doc:
  `docs/screen-share.md`. iOS viewer reference: `apps/ios/Zeron/Screen/*`.

### `desktop-remote-control`
- **User sees:** "Remote control" opens any account device's desktop in its own resizable window, from
  Settings → Devices, the Screen tab or the command palette: choose mirror or a new display sized to the
  window (remembered per device, "Forget display" in Devices), full pointer/scroll/keyboard passthrough with a
  capture-keys toggle, and a toolbar with link quality.
- **Old code (`bc422ebff`):** `crates/ui/src/shell/remote_control.rs` (`open`, `RemoteControlWindow`,
  `RemoteSession`, `plan_display`/`DisplayPlan`, `display_choices`, `ViewportTracker` (350 ms resize debounce),
  `link_quality`); `shell/screen_live.rs` (`LiveScreen`, `ShareTarget`, `start_share`, `dial`,
  `decode_view_frames`, `wire_remote_stage`: shared by the Screen tab and the window); `shell/screen_input.rs`;
  `shell/screen_surface.rs` (`open_remote_control`); `settings.rs` (`ScreenDisplayChoice`,
  `screen_display_choices`); `settings/devices.rs` (Remote control / Forget display actions);
  `shell/command_palette.rs`; `shell/machine_tools.rs` (one line).
- **Depends on (engine/client):** `screen::methods::{LIST_DISPLAYS, START_SCREEN_SHARE, STOP_SCREEN_SHARE,
  RESIZE_SCREEN_DISPLAY}`: present. `zeron_proto::screen::{ListDisplaysResult, ScreenViewport,
  ScreenVirtualDisplay, ScreenStart}`: present. `zeron_engine::screen::{ScreenViews, LinkStats}`: present.
  `ScreenDisplayChoice` was a `crates/ui` settings type: gone, re-declare.
- **Desktop's role:** Viewer only in this patch (the window). The device being controlled is the host, served
  entirely by the engine crates listed under `screen-share`.
- **zgx today:** Ported. "Remote control" opens a device's desktop in a window of its own (one a device, a
  second ask brings it forward), from a computer's ⋯ in Settings → Devices
  (`ui/screens/settings/forge_remote_rows.luau`, one hunk in `devices.luau`), the Screen tab's header
  (stopping the tab's stream first) and the command palette ("Remote control…", one row that opens a page of your computers:
  `ui/screens/shell/forge_remote_palette.luau`, one hunk in `palette.luau`; the old palette listed a row a
  device once a search matched, which zgx's ranked list would put above chats and files). The window asks the host what it
  has (`ListDisplays`), then mirrors or makes a display by the iOS rule, asking where both are possible
  ("Remember for this device"; "Forget display" in Devices once one is). Its toolbar: a dot, the device, one
  line about the link (quality, round trip, a made display's size), Mirror / New display, Next display,
  Reconnect, Capture keys (on until turned off), Full screen, Disconnect. A made display follows the stage
  once its size has held 350 ms (`ResizeScreenDisplay`); closing the window ends the share on the host.
  Code: `apps/zgx/src/screen_share/remote.rs` (`plan_display`, `RemoteSession`, `ViewportTracker`,
  `link_quality`, `Choices`: `screenDisplayChoices` in the engine's `ui-settings.json`, the old key and
  values; the window: a standard-titlebar `WindowOptions`, a host of its own on `ui/remote_control.luau`, so
  no plugin or template runs where a display is chosen and a host is driven). The share is one of `mod.rs`'s
  views, live from its start (`Views::start`); the stage is the Screen tab's
  (`ui/screens/panel/forge_screen_stage.luau`). Main-window actions `fork.remote.open`, `fork.remote.forget`
  (refused to a template in preview, `BLOCKED`), shared `fork.remote.choices`; the window's own
  `fork.remote.{choose,switch,next_display,reconnect,stage,fit,disconnect}`, shared `fork.remote`. Luau
  `ui/account/remote.luau`, `ui/screens/remote/init.luau`; stub `ui/remote_stub.luau`, fixture
  `ui/remote_control_fixture.luau`; tests `ui/tests/remote_control.test.luau` and `remote.rs`'s own (the old
  unit tests, and the window's share end to end against a fake engine). macOS only, as the Screen tab.
  Not carried over: the toolbar's "Offline" line (the window's host has no device list; an offline host says
  so where its picture would be).
- **zgx gaps (worked around):** `capture_keys` is fixed when a node is made, so the stage is built again as
  Capture keys turns. Those under `screen-share` apply to this stage too. A second native window, a video
  surface and raw key capture are all there (`WindowFactory::open`, `ScriptHost::surface`, `capture_keys`).
- **Port size:** L. Same viewer core as `screen-share` (build once), plus a new window type in
  `src/main.rs`, the display prompt, resize-follow and palette/Devices entries.
- **Notes:** Build the shared live view first; this window and the Screen tab are thin shells over it. The
  display rule must match iOS (`remote_screen_display_plan_matches_the_ios_rule` in `remote_control.rs`). Tests:
  `remote_control.rs`, `screen_live.rs` (`screen_share_targets_ask_for_what_they_name`,
  `only_an_explicit_screen_ask_restarts_a_joined_share`). iOS reference: `ScreenDisplayPrompt*.swift`,
  `ScreenDisplayChoice.swift`, `ScreenShareSession.swift`.

### `ios-screen-share-overhaul`
- **User sees (desktop part):** The remote-control window's display prompt gains a third option, "Mirror,
  fitted": the host mirrors its real monitor onto a virtual display shaped like the window. Everything else in
  the patch is iOS and engine.
- **Old code (`bc422ebff`):** `crates/ui/src/shell/remote_control.rs` (fitted choice in `display_choices`,
  `RemoteSession::target`), `shell/screen_live.rs` (`ShareTarget` fitted variant, `start_params`),
  `settings.rs` (third `ScreenDisplayChoice` value). 213 lines in all, from commit `e14874079`.
- **Depends on (engine/client):** `START_SCREEN_SHARE` with `viewport` and `fitPhysical`,
  `RESIZE_SCREEN_DISPLAY`, `LIST_DISPLAYS` reporting `virtualDisplays`/`fittedMirror`: present
  (`crates/proto/src/screen.rs`, `crates/engine/src/screen/host.rs`, `crates/capture/src/virtual_display.rs`).
- **Desktop's role:** Host for the iOS work (virtual displays, fitted mirror: all engine and `crates/capture`,
  nothing to port). Viewer for the one desktop option above.
- **zgx today:** Ported (the desktop part). Where the host's `ListDisplays` says `fittedMirror`, the Remote
  control window's prompt offers "Mirror, fitted to this window" between the other two and its toolbar a
  "Mirror, fitted" segment; chosen, the share starts with the stage's `viewport`, `fitPhysical` and the
  monitor's `displayId`, and follows the stage as a made display does. Remembered as `mirrorFitted`; a host
  that no longer can is asked about again. `apps/zgx/src/screen_share/remote.rs` (`DisplayChoice::MirrorFitted`,
  `display_choices`, `RemoteSession::target`), `live.rs` (`ShareTarget::FittedMirror`),
  `ui/screens/remote/init.luau`; tests in `remote.rs` (the old four) and `ui/tests/remote_control.test.luau`.
- **Port size:** S, as part of `desktop-remote-control` (one more choice in the prompt and one start flag). Not
  a task of its own.
- **Notes:** Offer the option only where the host says it can (`remote_screen_offers_a_fitted_mirror_only_where_the_host_can`,
  `remote_screen_fitted_mirror_targets_the_chosen_monitor` in `remote_control.rs`). iOS reference:
  `ScreenDisplayPromptModel.swift`.

### `selfhost`
- **User sees:** On a self-hosted (`AUTH_MODE=none`) edge, Settings → Devices shows a "Pair a phone" card: a QR
  code and a copyable link the iPhone's self-hosted sign-in scans. A loopback origin shows a `PUBLIC_ORIGIN`
  hint instead; hosted edges show nothing.
- **Old code (`bc422ebff`):** `crates/ui/src/settings/pairing.rs` (`PairingCard`, `view_for`, `qr_image`);
  one field and one child in `settings/devices.rs`; `settings.rs` mod line; `Cargo.toml` (`qrcode`, SVG
  renderer). That card is the whole `crates/ui` part; the rest of the patch is edge, engine, scripts and iOS.
- **Depends on (engine/client):** `zeron_rpc::methods::SELFHOST_PAIRING_INFO` → `PairingInfo`
  (`crates/engine/src/auth/pairing.rs`, error `PAIRING_UNAVAILABLE`): present.
- **zgx today:** Ported (group 0). `apps/zgx/src/pairing.rs` asks the engine (`account.pairing`, refused in a
  template preview) and draws the QR as SVG (`qrcode`); `ui/screens/settings/pairing.luau` is the card, a child
  of `ui/screens/settings/devices.luau`: QR, the address and Copy URL; the `PUBLIC_ORIGIN` hint on a loopback
  origin; nothing on an edge that doesn't pair; a line and Try again when the engine can't be asked. Tests:
  `pairing.rs` (`qr_encodes_the_payload`, `a_loopback_origin_gets_no_code`,
  `edges_that_do_not_pair_hide_the_card`, `a_preview_cannot_ask_how_to_pair`), `ui/tests/selfhost.test.luau`.
- **Port size:** done.
- **Notes (as written before the port; kept for the history):** The larger problem is outside the old `crates/ui` diff: zgx cannot yet talk to a self-hosted edge
  in a packaged build. `apps/zgx/src/auth.rs` hard-wires the `beta` feature to production
  (`endpoint_with` ignores every variable; `a_beta_build_is_production_only`), dev builds default to staging
  (`ZERON_ZGX_EDGE` overrides there), and its sign-in and setup screens are written for the hosted flow
  (browser sign-in, username, card, orgs: `auth.rs` header). The engine itself handles `auth: "none"`
  (`crates/engine/src/auth.rs` ~574-648); whether zgx's account screens get through against such an edge was
  not tested here. The GPUI app got its edge from `ZERON_EDGE_URL` with an empty `ZERON_WORKOS_CLIENT_ID`
  (`scripts/selfhost-install-macos.sh`, which also still copies from `crates/ui/assets`). A fleet build of zgx
  needs at least an edge override in the packaged build; size that separately (M, more if setup needs a
  self-host path). Tests: `pairing.rs` (`qr_encodes_the_payload`,
  `a_loopback_origin_gets_no_code`, `edges_that_do_not_pair_hide_the_card`). Doc: `docs/SELFHOST.md`. iOS
  side: `apps/ios/Zeron/SelfHost/*`.

### `fleet-update`
- **User sees:** A desktop left idle with the app open installs a downloaded update by itself after 15 minutes
  without keyboard or pointer input, instead of waiting for a quit or "Restart to update". It holds off while
  a file has unsaved changes.
- **Old code (`bc422ebff`):** `crates/ui/src/shell/idle_update.rs` (`Shell::start_idle_update`: 60 s poll;
  `install_update_if_away`: needs `zeron_update::desktop_auto_update_enabled()`, a staged update from
  `app_update::AppUpdate`, no unsaved file surfaces; `user_idle` via
  `CGEventSourceSecondsSinceLastEventType`); two lines in `shell.rs`.
- **Depends on (engine/client):** `zeron_update::desktop_auto_update_enabled` (`ZERON_AUTO_UPDATE`): present.
  The release feed and stamping are scripts (`scripts/publish-fleet.sh`, `scripts/package-linux.sh`).
- **zgx today:** Partly. zgx has upstream's updater but no idle install. `apps/zgx/src/about.rs`: in a bundled
  install `Desktop::start` runs `zeron_update::Updater::spawn_desktop(edge)`, downloads in the background
  (`download_if_needed`), installs on "Restart to update" (`install_for_restart`, action `about.apply`) and on
  quit (`install_on_quit`); a dev build only shows the engine's updater. `src/updates.rs` covers other
  devices' Zeron (`UpdateStatus`/`ApplyUpdate`) and every device's agents (`WatchHarnessUpdates`).
  `src/engine_update.rs` restarts a stale engine that this app started (`engine.update`, `engine.restart`) and
  checks the `zgx-interface-v1` capability; the bundled engine follows its bundle on its own.
- **Ported (group 0):** `about.rs` `Desktop::install_when_away`: once an update is staged it waits until
  nobody has touched the Mac for 15 minutes (`user_idle`, the same CoreGraphics read; no poll: it sleeps
  until the earliest moment that could be true), then `install_for_restart` and quit, and the app comes back
  on the new bundle. Different from the old app in two ways: the engine is left running (its chats carry on;
  it follows the new bundle once quiet), and the quit asks nothing (`main.rs`, `installing_while_away`).
  Unsaved edits hold it: `ui/screens/files/workspace.luau` `unsaved` tells the host through
  `api.unsaved` → `about.unsaved`, per window. Needs `ZERON_AUTO_UPDATE` on, as before. Tests: `about.rs`
  (`a_staged_update_installs_once_nobody_is_here`, `unsaved_edits_are_each_window_s_while_it_s_open`,
  `idle_time_reads_from_the_window_server`), `ui/tests/files_in_place.test.luau` ("the host is told while a
  file has unsaved edits").
- **Port size:** done.
- **Notes (as written before the port):** "Unsaved" in zgx means the files pane's dirty tabs (`ui/screens/files/workspace.luau`), so the
  check needs a host-visible flag. The feed comes from `auth::endpoint().edge` (production in a `beta` build),
  so the fleet feed needs the same edge override as `selfhost`, or `ZERON_RELEASES_URL`
  (`crates/update/src/lib.rs` `release_base`). `publish-fleet.sh` still builds its desktop bundle with
  `selfhost-install-macos.sh --package-only` (`cargo build -p zeron`, the GPUI-era bundle). Test:
  `idle_update.rs` (`idle_time_reads_from_the_window_server`).

### `cursor-auth-errors`
- **User sees:** A run refused because its agent is signed out shows a sign-in card instead of a raw error: the
  agent's mark, which device lacks the login, and Sign in, which starts the login on the chat's device, opens
  the page here and waits until it lands. Covers Cursor's "Invalid User API Key" and ACP "Authentication
  required"; an agent's stderr tail or a timeout never counts as signed out.
- **Old code (`bc422ebff`):** `crates/ui/src/transcript/sign_in_card.rs` (`sign_in_subject`,
  `shows_sign_in_card`, `start_sign_in`, poll loop, `cancel_sign_in`, `render_sign_in_card`, `login_target`);
  four lines in `transcript.rs`.
- **Depends on (engine/client):** `zeron_rpc::methods::{START_AGENT_LOGIN, POLL_AGENT_LOGIN,
  CANCEL_AGENT_LOGIN}`: present (upstream). `zeron_proto::run_errors::{provider_problem, ProviderProblem}`
  (the fork's classification lives here), `zeron_proto::providers::login_options`: present.
- **zgx today:** Ported. `src/forge_sign_in.rs` classifies an error part with `provider_problem` and
  `src/chat.rs` (`blocks_of`, `compact_blocks`) puts a `forge_sign_in` block where the quoted line was; any
  other error is still its words. `ui/screens/chat/forge_sign_in.luau` draws the card (a builder registered
  with `ds/forge_blocks`, as the Agents' blocks are; it reads its chat from the `session` context) on the chat
  page and in lanes: the agent's mark, "Sign in to <agent>", this
  Mac / the device / Cloud, then Sign in, Open again, Cancel, a check once it lands, Try again. The login runs
  on the chat's device (`StartAgentLogin` / `PollAgentLogin` / `CancelAgentLogin`, addressed as
  `src/agents.rs` addresses them); the page opens here; a device code the page asks to check is shown on the
  card. A login that wants a pasted code is cancelled and sent to Settings → Providers.
- **Port size:** done.
- **Notes:** The login's page address and its engine id stay in Rust: scripts see `forge.sign_in` as
  `{ step, page = bool, code?, why? }` per chat, and a failure is an outcome word (`start`, `lost`, `offline`,
  `timeout`, `failed`), never the engine's text (the GPUI card appended it). `forge.sign_in_start` and
  `forge.sign_in_reopen` are refused in plugin/template preview. Still no general run-error card in zgx. Tests:
  `src/forge_sign_in.rs` (`the_login_runs_where_the_chat_does` and eight more),
  `ui/tests/forge_sign_in.test.luau`.

### `cursor-cli-login`
- **User sees:** Settings → Agents → Cursor has a "CLI sign-in" row for the device the page targets: signed in
  or not, and Sign in, which runs `cursor-agent login` on that device and opens its cursor.com link here.
- **Old code (`bc422ebff`):** `crates/ui/src/settings/cursor_cli_login.rs` (`CursorCliLoginRow`,
  `reload_cursor_cli_login`, `start_cursor_cli_login` with a 2 s poll for 10 min, `render_cursor_cli_login`);
  six lines in `settings/harnesses.rs`.
- **Depends on (engine/client):** `zeron_engine::cursor_cli_login::methods::{GET_CURSOR_CLI_LOGIN,
  START_CURSOR_CLI_LOGIN}` (relay-forwardable): present. Types `CliLoginStatus`, `CliLoginStarted` now in
  `crates/harness/src/cursor_cli_login.rs`: present.
- **zgx today:** Ported. Cursor's settings dialog on Settings → Providers (the gear on its card) has a "CLI
  sign-in" section for the device the page shows: `cursor-agent`, Signed in and the address (private text) or
  why not (not installed, not signed in), and Sign in / Sign in again / Reopen link. A device whose engine
  doesn't answer the calls (an older host) shows neither section.
  `src/forge_cursor.rs` (`forge.cursor_cli`, `forge.cursor_cli_sign_in`), `ui/account/forge_cursor.luau`
  (the 2 s poll, 10 min), `ui/screens/settings/forge_cursor.luau`.
- **Port size:** done.
- **Notes:** The link is opened by the host only when it is an https page on cursor.com, and never reaches a
  script or a log; "Reopen link" starts the login again, as the GPUI row did. A failure is an outcome word
  (`outdated`, `not_installed`, `no_link`, `offline`, `failed`), not the engine's text.
  `forge.cursor_cli_sign_in` is refused in plugin/template preview. Tests: `src/forge_cursor.rs`,
  `ui/tests/forge_cursor_settings.test.luau`.

### `cursor-source`
- **User sees:** Settings → Agents → Cursor has a Source row: start new Cursor chats on the Cursor SDK or on
  the `cursor-agent` CLI, per device.
- **Old code (`bc422ebff`):** `crates/ui/src/settings/cursor_source.rs` (`CursorSourceRow`,
  `reload_cursor_source`, `call_cursor_source`, `render_cursor_source`, `description`); six lines in
  `settings/harnesses.rs`.
- **Depends on (engine/client):** `zeron_engine::cursor_source::methods::{GET_CURSOR_SOURCE,
  SET_CURSOR_SOURCE}` (relay-forwardable; `ZERON_CURSOR_SOURCE` overrides): present (old path was
  `zeron_engine::registry::cursor_source`). `CursorSource` now in `crates/harness/src/cursor_source.rs`: present.
- **zgx today:** Ported, in the same dialog: a "Source" section with "Run new chats with" (Cursor SDK /
  cursor-agent CLI) for the device the page shows, a line saying what the choice does, and the select disabled
  with a note while `ZERON_CURSOR_SOURCE` holds it. A save that fails puts the select back and toasts.
  `src/forge_cursor.rs` (`forge.cursor_source`, `forge.cursor_source_set`), `ui/account/forge_cursor.luau`,
  `ui/screens/settings/forge_cursor.luau`; both rows are in Settings search.
- **Port size:** done.
- **Notes:** The engine's reply gained `overridden` (`crates/engine/src/cursor_source.rs`,
  `zeron_harness::cursor_source::forced`), so the page can say when the environment decides; an older host
  leaves it out and the select stays live. `forge.cursor_source_set` is refused in plugin/template preview.
  Tests: `src/forge_cursor.rs`, `crates/engine/src/cursor_source.rs` (`an_environment_override_is_said`),
  `ui/tests/forge_cursor_settings.test.luau`.

### `voice-providers`
- **User sees:** Nothing new. Codex is still the only voice provider; labels that said "Codex" are built from
  the provider's name.
- **Old code (`bc422ebff`):** Plumbing only: `crates/ui/src/voice.rs` (`check_provider`,
  `provider_reason_text`), `voice/remote.rs`, `shell/voice_stage.rs`, `dictation/model.rs`, `settings.rs`
  (`voice_provider`, `voice_style`, `set_voice_style`), `shell.rs`.
- **Depends on (engine/client):** `zeron_proto::voice::{VoiceProviderId, VoiceRejection}`, engine
  `voice/driver.rs`, `voice/providers`: present. `provider` is optional on the wire (implied by the harness).
- **zgx today:** zgx has no voice calls at all, only dictation (`src/dictation.rs`,
  `ui/screens/settings/voice.luau`); it hides the orchestrator chats (`src/sessions.rs` `ORCHESTRATOR`).
- **Port size:** none. The `crates/ui` part was a refactor for the engine-side driver.
- **Notes:** When upstream adds voice calls to zgx, pass `provider` (or leave it implied) and take failure
  texts per provider.

### `sound-pack`
- **User sees:** Settings → Notifications → Sounds has two switches, both on by default: "Cuelume sounds" swaps
  the done / request / attention chimes for Cuelume's success / ready / error, and "Interface sounds" adds a
  throttled hover tick on menu rows, press and release on primary and danger buttons, a toggle sound on
  switches and an arrival cue for a new session.
- **Old code (`bc422ebff`):** `crates/ui/assets/sounds/cuelume/*.wav` (17 files; 8 used: tick, press, release,
  toggle, arrival, success, ready, error), rendered by `scripts/render-cuelume-sounds.mjs` from Cuelume 0.2.2
  (MIT); `crates/ui/src/cuelume.rs` (`configure`, `play_session`, `Cue`, 150 ms hover throttle,
  `ZERON_DISABLE_SOUND`, macOS retained `NSSound`); `settings/notifications/sound_pack.rs`
  (`SoundCuesChanged`); `shell/sound_cues.rs`; hooks in `popover.rs`, `settings/widgets.rs`, `shell/tabs.rs`,
  `sound.rs`; settings keys `cuelumeSounds`, `interfaceSounds`.
- **Depends on (engine/client):** None; local to the app. The script and WAVs are no longer in the working
  tree (the script's deletion is staged); take them from `bc422ebff`.
- **zgx today:** Partly. The three session chimes exist with their own files and switches
  (`apps/zgx/sounds/{done,request,attention}.wav`, `src/settings.rs` action `sound.play`,
  `ui/screens/settings/chimes.luau`, `prefs.sounds`/`prefs.sound(kind)`, rows in
  `ui/screens/settings/notifications.luau`). No Cuelume files, no interface cues.
- **Port size:** S for swapping the three chimes behind a switch (three WAVs, one pref, one more branch in
  `sound.play`). M with interface cues (hooks in `ui/ds/button.luau`, `switch.luau`, `menu.luau`, plus a
  low-latency play path).
- **Notes:** Do not carry over the in-process `NSSound` player. `apps/zgx/src/system_sound.rs` explains why zgx
  plays through the System Sound server: an in-app audio assertion can deadlock macOS 27.2 against an agent's
  `exec`. Interface cues must go through that path and stay cheap per hover. Keep the Cuelume MIT notice
  (`THIRD_PARTY_NOTICES.md`). Settings search listed both rows.
- **Ported (group 21):** done, chimes and interface cues (`apps/zgx/src/forge_sounds.rs`, `ui/ds/cues.luau`, eight WAVs in `apps/zgx/sounds/cuelume/`). Left: Linux and Windows play a cue the chimes' way and have not been listened to; on a Mac the cues were registered with the sound server in tests but not listened to in a running window.

### `transcript-import`
- **User sees:** Settings → Import: for each local store (Cursor IDE, Cursor Glass, Cursor CLI, Claude Code,
  Codex), grouped by provider, pick a time window, then Scan (counts), Import, or Clear imported.
- **Old code (`bc422ebff`):** `crates/ui/src/settings/import.rs` (`ImportPage`, `SourceCard`, `Provider`,
  `scan`/`import`/`clear`, `request_params`, `window_label`, `render_row`); nav entry in `settings.rs`, search
  row in `settings/search.rs`, 19 lines in `shell.rs`.
- **Depends on (engine/client):** `zeron_engine::transcript_import::rpc::methods::{PREVIEW_IMPORT,
  IMPORT_CHATS, CLEAR_IMPORTED}` (local IPC only): present. `ImportSource`, `ImportRange`, `ImportPreview`,
  `ImportResult`, `ClearImportedResult` are engine types (`crates/engine/src/transcript_import/mod.rs`):
  present, but zgx does not link the engine, so use the JSON (`{ source, range }`).
- **zgx today:** Ported. `src/forge_transcript_import.rs` has three actions over the local IPC:
  `forge.transcript_import.scan` (`PreviewImport`), `.import` (`ImportChats`) and `.clear` (`ClearImported`).
  It checks the source and window against its own lists, sends `{ source, range }`, and answers
  `{ found, chats, last_at, note }`, `{ imported, skipped, failed }` or `{ cleared }`; a failure is `offline`,
  `outdated` (an engine without the method), `failed`, or the engine's own words. Import and Clear are
  refused in a plugin or template preview (`BLOCKED`); Scan only counts and is not. The page is
  `ui/screens/settings/forge_transcript_import.luau`, added with `settings.add` under Workspace after
  Archived: a section per provider (Cursor, then Anthropic, OpenAI), a row per store with its window select
  and Scan, Import and Clear imported buttons, the row's line saying how it stands ("Not scanned",
  "Scanning…", "12 chats · last active 3h ago", "imported 12 · skipped 0 · failed 0", "cleared 12") and an
  error line beneath. Nothing is asked until a button is pressed; picking another window scans a scanned row
  again; a row asks one thing at a time; what a row heard is kept while the app runs
  (`ui/account/forge_transcript_import.luau`, state `forge_transcript_import_cards`). Which store sits under
  which provider, the request shape and the row's line are `ui/account/forge_transcript_import_rules.luau`.
- **Port size:** Done (M).
- **Notes:** Imports are this machine's stores only; there is no device target. Tests:
  `ui/tests/forge_transcript_import.test.luau` (the old `every_source_lands_in_exactly_one_provider_section`
  as "Import rules: every source lands in exactly one provider section", and the page on
  `ui/forge_transcript_import_fixture.luau`, whose stub `ui/forge_transcript_import_stub.luau` makes the
  stores up: no test asks a real engine), `src/forge_transcript_import.rs`
  (`requests_use_the_engine_wire_shape`, and `the_pages_sources_and_windows_are_the_hosts`, which holds the
  Luau lists to the host's), `src/plugins/preview.rs`. Left: Clear imported asks no confirmation (the old page
  asked none either); an import's per-chat `errors` are counted, not listed; the engine's `storePaths` and
  `comingSoon` are not shown (its `note` is, when a store is not found); `sinceDate`/`sinceMs` (a custom
  start) are not offered. The separate `forge-import` patch (`PreviewForgeImport`) is not this page. No iOS
  equivalent.

### `opus-lock`
- **User sees:** After Cursor permanently downgrades a flagged conversation to Opus 4.8, that chat's model
  picker shows Opus 4.8, ignores other picks, fades the other rows and tints the chip with a tooltip saying why.
- **Old code (`bc422ebff`):** `crates/ui/src/state/opus_lock.rs` (`LockProbe`, `note_opus_lock`,
  `note_opus_lock_frame`: sticky flag derived from transcript frames); `pickers/opus_lock.rs`
  (`model_locked_by_safety_filter`, `render_lock_aware_model_row`, `LOCKED_TOOLTIP`); hooks in `pickers.rs`,
  `state.rs`.
- **Depends on (engine/client):** `zeron_doc::{OPUS_SAFETY_FILTER_NOTICE, OPUS_SAFETY_FALLBACK_MODEL_ID,
  has_opus_safety_filter_lock}` (`crates/doc/src/model_lock.rs`) and the engine's re-pin
  (`crates/engine/src/sessions/opus_safety.rs`): present. zgx does not link `zeron-doc`.
- **zgx today:** Ported. `src/forge_opus_lock.rs` reads the notice from the transcript frames a view hears
  (`View::heard_frame`: a reset whole, a delta only for the entries it changed; assistant text only, adjacent
  text parts as one run) and keeps the chat locked for as long as the app runs. `session_value` then says
  `forge_opus_locked`, with `model` the fallback and `model_label` "Opus 4.8" whatever the config holds, and a
  config or message leaving the app for that chat takes the fallback (`pinned`). `ds.ModelPicker`'s `lock`
  (`ui/screens/chat/forge_opus_lock.luau`, the chat page's and lanes' composers, zeron-v2's copies too) shows
  that model, drops a pick of any other, dims the other rows and tints the chip's label under the tooltip
  "Safety filter fallback — this chat is locked to Opus 4.8".
- **Port size:** done.
- **Notes:** The constants are re-declared (zgx does not link `zeron-doc`); `the_words_are_the_doc_s` reads
  `crates/doc/src/model_lock.rs` and fails if they drift. Other rows use `ds.Dropdown`'s `disabled` (0.45, not
  the GPUI 0.35). The chip's tint and tooltip are `ds.Dropdown`'s new `flag`. Tests:
  `src/forge_opus_lock.rs`, `src/forge_opus_lock_tests.rs` (`a_locked_chat_shows_and_keeps_opus_4_8`),
  `ui/tests/forge_opus_lock.test.luau`.

### `forge-compat`
- **User sees:** A host that offers a harness this build does not know (Forge's `grok-bot`) no longer breaks
  the whole harness list with a decode error; the unknown one is skipped.
- **Old code (`bc422ebff`):** Eight changed lines: `crates/ui/src/pickers.rs` and `settings/harnesses.rs` call
  `zeron_proto::harness_list::known_harnesses` instead of decoding `Vec<HarnessDescriptor>`.
- **Depends on (engine/client):** `zeron_proto::harness_list::known_harnesses`: present. The rest of the patch
  (reading Forge-hosted transcripts) is `crates/doc` and engine and is kept.
- **zgx today:** Already tolerant. `src/agents.rs` (~969) and `src/chat.rs` (~1547, 1754, 1848) keep
  `ListHarnesses` as raw JSON rows and map ids with `harness_id(id) -> Option<HarnessId>`, so one unknown id
  cannot fail the list.
- **Port size:** none.
- **Notes:** Worth one manual check against a Forge host: that an unknown harness row is hidden or drawn
  sanely in the model picker rather than offered as selectable.

### `canvas`
- **User sees:** Nothing. Canvas pages (synced notes with a web editor, a sidebar section and agent tools) were
  removed from the desktop on 2026-11-17 by later commits in the same patch.
- **Old code (`bc422ebff`):** None left. `6fad7959c` deleted `crates/ui/src/canvas.rs`, `canvas_preview.rs`,
  `shell/canvas_sidebar.rs`, `browser/web_host.rs` and cut `Route::Canvas`, the `zeron-canvas:` link handling
  and the palette's Pages section. `git grep -il canvas bc422ebff -- crates/ui` still lists 67 files, but every
  hit is unrelated: `gpui::canvas` painters, the "new-chat canvas" (`CanvasTarget`, `state/canvas_pick.rs`,
  from the `draft-chats` work) and HTML `<canvas>` in a browser fixture. No hit for `canvas_list`,
  `zeron-canvas`, `CanvasPage`, `NativeWebHost` or `canvas_sidebar`.
- **Depends on (engine/client):** Nothing for the desktop. Kept on purpose: the `canvas/` doc-id guards in
  `crates/sync`, so chat sync keeps skipping rows that existing stores still hold.
- **zgx today:** Nothing to match.
- **Port size:** none.
- **Notes:** Dead at `bc422ebff`. If Canvas is ever wanted again it is a new feature, not a port.

---

## Composer, transcript, turn handling (24 patches)

Old code read at `bc422ebff` (`crates/ui`); "present / missing" is against the rebased tree.
Nothing in this list is dead at `bc422ebff`: every patch's `crates/ui` code was still live there.

Two facts that shape most ports:

- `apps/zgx` links `zeron-proto` but not `zeron-doc` or `zeron-client`. Helpers in `zeron_proto::*` can be called from the zgx host as they are; helpers in `zeron_doc::*` (`turn_outcome`, `plan::plan_awaiting_build`) and `zeron_client::*` (`turn_recovery`, `session_list`, `set_session_next_config`) need a new dependency or a small re-implementation over the JSON entries `apps/zgx/src/chat.rs` already holds.
- Settings pages in zgx reach the engine only through the `ENGINE_METHODS` allowlist in `apps/zgx/src/settings.rs`; every new settings RPC needs a row there.

### `composer-pills`
- **User sees:** A pill row above the composer: the collapsed todo list as "1/4 todos", the queue as "N queued", and the chat's pull request as "PR #N · State" with a state-coloured icon (click opens the PR, hover shows its title).
- **Old code (`bc422ebff`):** `crates/ui/src/composer_pills.rs` (`PillKind`, `ComposerPill`, `todos_label`, `queue_label`, `pull_request_label`, `Composer::todo_pill/queue_pill/pull_request_pill`); call sites in `composer.rs`, `todo_panel.rs`, `queue.rs`, `pickers.rs`, `change_requests.rs`.
- **Depends on (engine/client):** nothing new. Upstream todos, `WatchQueue`, `WatchCheckoutChangeRequest` / `ChangeRequestSummary`: all present.
- **zgx today:** partly. Todos and queue pills already exist as the composer deck's folded pill with glyph and count per tab (`apps/zgx/ui/ds/composer_dock.luau` `deck()`, `apps/zgx/ui/screens/chat/composer.luau`). The PR is not at the composer: it shows as a sidebar badge, hover card, panel-home row and `github-pr` panel tab from the built-in GitHub plugin (`apps/zgx/plugins-builtin/github/init.luau`, `badge.luau`, `watch.luau`; host `apps/zgx/src/plugins/github.rs`).
- **Port size:** S. Only the PR pill is missing; the plugin already has the PR state, so it is one more placement at `#chat-composer` / `#composer-toolbar` (`apps/zgx/src/plugins/elements.rs`).
- **Notes:** 4 inline tests in `composer_pills.rs`. iOS: `apps/ios/Zeron/Composer/ComposerPills.swift`, `ComposerCountPills.swift`. `slack-pills` builds on this row.
- **Ported (group 15):** the pull request pill, as one more placement of the GitHub plugin's, in a slot of the composer's.
  - `apps/zgx/ui/ds/forge_composer_pills.luau` (new): `Pill` (the "Scroll to end" pill's glass and height, a glyph and a few words, a link) and `Row`, which floats over the composer's left end at the height of the deck's folded pill, out of the layout, and ends short of what floats over the composer's middle (the deck's pill and "Jump to latest"). The todo and queue pills stay the deck's own, centred.
  - `apps/zgx/ui/ds/composer.luau`: one optional prop, `forge_pills`. `apps/zgx/ui/screens/chat/forge_pills.luau` (new) builds the row with the slot `zeron.composer.pills` in it; one line in `screens/chat/composer.luau` and in `zeron-v2`'s copy (`.base.json` re-blessed). The slot is in `apps/zgx/docs/plugins.md`.
  - `apps/zgx/plugins-builtin/github/composer_pill.luau` (new), placed at `slot:zeron.composer.pills` from `init.luau`: "PR #N · State" (`composer_pill.*` in the plugin's locales), led by the state's glyph in `$zeron.pr.<state>` (group 4's: merged is violet whatever the accent), the title under the pointer, a click as the sidebar's badge has it (GitHub's in the chat's panel, an Origin one on its page). It reads `watch.pr(session)`, so Forge-stamped and Origin pull requests show too, and it follows the chat shown.
  - Test: `plugins::examples_tests::github_puts_the_chat_s_pull_request_over_its_composer` (the real plugin in the shell: label and state, place, hover, click for GitHub's and Origin's, a state change, switching chats, gone with the pull request). The old file's `todos_label` and `queue_label` tests are the deck's (`ui/tests/composer_deck.test.luau`).
  - Left: the pills on the window's composer only, not a split pane's or a lane tab's (`screens/chat/lane_tab.luau`).

### `slack-pills`
- **User sees:** Up to three pills with the Slack mark beside the PR pill, one per Slack thread linked anywhere in the chat; labelled `#channel` (or "Slack thread"), tooltip shows the first message and URL, click opens the thread.
- **Old code (`bc422ebff`):** `crates/ui/src/slack_pills.rs` (`slack_threads`, `threads_cached`, `slack_pill`, `pill_text`, `MAX_PILLS = 3`), `link_unfurl.rs` (`slack_preview_for`), `composer_pills.rs`, `icons.rs`, `assets/icons/slack-mark.svg`.
- **Depends on (engine/client):** RPC `UnfurlSlackLink` and `zeron_proto::slack_link::{UnfurlSlackLinkParams, SlackLinkPreview, parse_slack_permalink}`: present (engine `crates/engine/src/mcp_servers/slack_unfurl.rs`).
- **zgx today:** not at all. None found (searched `slack` in `apps/zgx/ui` and `apps/zgx/src`); no Slack mark in `apps/zgx/ui/assets/icons`.
- **Port size:** M. Needs a transcript scan in the host (`apps/zgx/src/chat.rs` has the entries), a new host action that calls `UnfurlSlackLink`, the icon, and the pill.
- **Notes:** builds on the `composer-pills` PR-pill row and shares the Slack lookup with `link-previews`. 4 inline tests in `slack_pills.rs`. iOS: `apps/ios/Zeron/Transcript/SlackPermalink.swift`, `Composer/ComposerPills.swift`.
- **Ported (group 15):** the pills, beside the pull request pill in the same row. Since: one "Links" pill for all of a chat's threads (the Slack mark, "Links", their count, a chevron) in place of a pill a thread, opening their list over it, the thread linked last first.
  - `apps/zgx/src/chat/forge_slack_threads.rs` (new, a child of `chat.rs`, which gains its `install`, `opened` and `heard` lines): the scan and the lookup. A chat's threads are read from its `WatchDocMessages` frames as they come (a settled entry keeps no JSON), from the text parts of prompts and replies only (not thinking or tool output), deduplicated by workspace, channel and parent message (`parse_slack_permalink` / `lookup_ts`, so a reply's link and its parent's are one thread), kept per chat for the run in the order they were last linked (linked again, a thread is the newest; the newest `MOST_THREADS = 32` kept, the oldest going first). Text still streaming is not read: a finished reply arrives whole. `forge.slack_threads` (per window) is the open chat's, all that are kept, newest first (there is no `MAX_PILLS` cap). `forge.slack.unfurl(url)` calls the local engine's `UnfurlSlackLink` and returns `{ channel?, message? }` (`SlackLinkPreview::channel_label` and `label`); kept per thread (the old `threads_cached` and `slack_preview_for` in one), a miss asked again after five minutes, an unreachable engine not remembered.
  - `forge.slack.unfurl` is in `plugins::preview::BLOCKED` and refused in a template preview: it reads Slack through the person's connected Slack MCP server. Opening a thread is `open_url`, which a preview already holds back.
  - Luau: `apps/zgx/ui/account/forge_slack.luau` (new wrapper: `urls`, `ask`, `preview`; answers kept across a reload), `ui/screens/chat/forge_pills.luau` (the Links pill, `ds/forge_composer_pills`' `MenuPill`, and its list, a `ui.popover` of the menus' glass over the pill: a row a thread, the Slack mark, `#channel` or "Slack thread", under it the first message or else the address, a click opening it outside rather than in the panel's browser and shutting the list, Open and Copy link on right click; each thread asked about as it's found), `ui/assets/icons/slack-mark.svg`, `chat.forge_slack.*` in `ui/locales`.
  - Fixture stub: `apps/zgx/ui/forge_slack_stub.luau` (required by `ui/chat_fixture.luau`); `ui/forge_pills_capture_fixture.luau` shows the row in the shell, the pull request pill with it. Tests: `chat::forge_slack_threads::tests` (the old `finds_threads_in_prose_markdown_and_slack_markup`, `a_reply_and_its_parent_are_one_thread_and_none_is_cut` (once `…_and_the_row_is_capped`) and `no_permalinks_no_pills`, plus a thread linked again, the oldest going past the most kept, frames, a window's shared following its chat, the answer's shape, the cache, the preview refusal), `ui/tests/forge_slack_pills.test.luau` (the one pill and its count, the list's order and rows, label fallback, asked once, opening and shutting, click, keys, the row's menu, eight threads scrolling; the old `pill_names_the_channel_and_tooltips_the_message`).
  - Left: not run against a live Slack MCP server from zgx. With none connected every row reads "Slack thread" over its address. A chat opened down to its newest entries shows the threads in those until its whole transcript arrives. The pill is on the window's composer only, as the pull request pill.

### `chat-mentions`
- **User sees:** Typing `@` offers up to five chats above files, under "Chats" and "Files" headings; picking one inserts `[Title](zeron-chat:<id>)`, drawn as a chip in the draft and the sent bubble.
- **Old code (`bc422ebff`):** `crates/ui/src/composer/chat_mentions.rs` (`ChatMention`, `rank`, `match_rank`, `add_section_headings`, `LIMIT = 5`), wiring in `composer.rs`.
- **Depends on (engine/client):** `zeron_proto::chat_mentions::{chat_mention_link, CHAT_MENTION_SCHEME, chat_mention_prompt}`: present.
- **zgx today:** already. `apps/zgx/ui/screens/chat/completions.luau` (sections files / chats / attachments, `chats()`), `screens/chat/chat_links.luau`, `ds/mention_launcher.luau`; chip in `ds/markdown.luau` (`mention_chip`), attached-chat card in `ds/user_message.luau`.
- **Port size:** none. Only difference seen: zgx lists every other chat rather than the fork's five ranked by title match, then current space, then recency. Ranking polish would be S if wanted.
- **Notes:** 3 inline tests in `chat_mentions.rs`. iOS: `apps/ios/Zeron/Composer/ChatMentions.swift`.

### `chat-links`
- **User sees:** A `zeron-chat:` link in a transcript opens that chat; its link menu says "Open chat" and "Copy link address" instead of the browser rows.
- **Old code (`bc422ebff`):** `crates/ui/src/links.rs` (`InAppChatLink`, `parse_in_app_chat_link`), `markdown/link_interaction.rs`, `shell.rs`, `state.rs` (`open_in_app_chat_link`), `transcript.rs` (`TranscriptEvent::OpenChat`).
- **Depends on (engine/client):** `zeron_proto::chat_mentions::is_plain_chat_id`, `zeron_notify::links`: present.
- **zgx today:** already. `apps/zgx/ui/screens/chat/session.luau` and `lane_tab.luau` (`open_link` matches `^zeron%-chat:` and opens the session), `screens/chat/link_menu.luau` (Open / Copy link), `apps/zgx/src/links.rs` (`zeron://open/chat/<id>?workspace=`).
- **Port size:** none.
- **Notes:** old test `a_chat_link_in_the_transcript_opens_that_chat` in `shell.rs`. The patch's non-UI half (agent tool policy in `crates/mcp`, `docs/agent-mcp.md`) is outside this inventory.

### `user-links`
- **User sees:** Bare URLs in the user's own sent messages are underlined and clickable.
- **Old code (`bc422ebff`):** `crates/ui/src/transcript.rs` (`user_bubble_urls`, `user_bubble_links`, `restyle_runs`).
- **Depends on (engine/client):** `crates/markdown` `bare_urls`: present.
- **zgx today:** already. `apps/zgx/ui/ds/user_message.luau` draws the bubble through `Markdown { breaks = true, open, link_menu }`, and `ds/markdown.luau` `autolinked()` links bare http(s) URLs.
- **Port size:** none.
- **Notes:** old test `bubble_urls_are_underlined_links` in `transcript.rs`.

### `link-previews`
- **User sees:** Opt-in (Settings → General → Link previews, off by default): bare URLs in the draft show as chips with the page title, or a compact host/path, a globe icon and the full URL on hover. The draft text itself is unchanged.
- **Old code (`bc422ebff`):** `crates/ui/src/link_unfurl.rs` (1,090 lines: `LinkMeta`, cache, `compact_url_label`, `host_is_blocked`, `url_is_fetch_allowed`, `parse_html_meta`, `parse_oembed_json`; fetch with no cookies, 4 s timeout, 3 redirects, 256 KiB cap, private hosts refused), `composer/link_chips.rs` (`link_chips`, `url_spans`), `composer/chip.rs` (`ChipKind::Link`), `settings/link_previews_row.rs`, `settings.rs`, `markdown/link_destination.rs`.
- **Depends on (engine/client):** `UnfurlSlackLink` for Slack permalinks: present. The page fetch ran in the app, not the engine, so there is no engine piece to reuse.
- **zgx today:** ported (port group 17), below.
- **Port size:** L. New Rust host fetcher carrying the old safety policy, a chip projection in the composer editor (`ds/mention_tokens.luau`, `ds/composer_mentions.luau`), and a settings row.
- **Notes:** 13 inline tests in `link_unfurl.rs`, 5 in `link_chips.rs`; the fetch-policy tests are worth carrying over with the code. No iOS equivalent found.
- **Ported (group 17):** Settings → General has "Link previews", off by default, with the old words; whoever had it on in the old app keeps it on (`linkPreviews` in `ui-settings.json`, carried by `src/carried_settings.rs`). On, a finished bare `http(s)://` address in the composer's draft (the chat page, a side chat, a queued message being edited: every `ds.Composer`) shows as a chip: a globe, then the page's title, or the address made short (host and path, credentials and query values left out) until the title is known and when the page can't be read. The full address is the chip's tooltip. The draft's text is the address still, and that is what is sent. An address still being typed (at the end of the line the caret is on), one in code (inline or fenced) and one in Markdown link syntax stay text. A Slack permalink's chip says its message, else its channel, read through the engine's `UnfurlSlackLink` (group 15's cache in `src/chat/forge_slack_threads.rs`); its page is never fetched.
  - *Host:* `apps/zgx/src/forge_link_previews.rs`, the old `link_unfurl.rs` with its policy as it was: a blocking `ureq` agent off the UI thread, no cookie store, no proxy from the environment, 4 s for the whole lookup, redirects followed by hand so each hop is checked (three followed, a fourth refused), 256 KiB read at most, `http` and `https` only, and no host that is or resolves to a loopback, private, link-local, unspecified, broadcast, carrier (100.64/10) or unique-local address, an IPv6 address mapping one of those, `localhost`, `.local` or the cloud metadata name (`host_is_blocked`, `url_is_fetch_allowed`, and a resolver that refuses a name with any such address, so DNS can't point a public name inward). YouTube is asked for its oEmbed first, then the page; an image's address is its file name. Titles are kept by address for the run (512 at most), a failure too, so each address is fetched once. Shared `forge.link.titles` (address → the chip's words, every window); `forge.link.want(url)` (async; answers "off" and fetches nothing while the setting is off) and `forge.link.enable(on)`, both refused in a preview (`plugins::preview` `BLOCKED`); `forge.link.compact(url)` and `forge.link.chip(look)`, which read nothing. The HTTP client is behind a trait (`Http`), and every test uses a table of replies: none touches the network.
  - *The chip:* zgx's text area has no inline nodes, so a chip is the editor's atoms over the address, shown as a picture. The host draws it (`draw_chip`: the wash, the globe and the words as outlines, through `usvg` with the interface's font, in the theme's colours the script reads from `$zeron.chip.*` and `$text.primary`) and keeps each by its words and colours. An atom's picture over several characters is drawn twice by zgx at the pin (`apps/zgx/zgx-asks/atom-picture-over-text`), so each chip is two atoms: the picture over the address's first character and next to nothing over the rest. `ui/ds/forge_link_chips.luau` makes them one to the keys: an arrow crosses the chip in one step, Backspace after it or Delete before it takes the whole address, a press on it puts the caret after it.
  - *Scripts:* `ui/ds/forge_link_urls.luau` (ui-free: the old `url_spans` and what it's built from, the atoms, the two rules above), `ui/ds/forge_link_chips.luau` (the composer's hook; `bind` gives the design system the setting and the picture, and unbound or off it does nothing at a key), `ui/account/forge_link_previews.luau` (the wrapper), `ui/screens/settings/forge_link_previews.luau` (the setting, kept as `forge_link_previews`; said to the host; the row), required from `screens/chat/shared.luau`; hunks in `ds/composer.luau` (the text area's `atoms` and their handlers, the caret told on, the tooltip's cover) and `screens/settings/general.luau` (the row and its search entry). No file tracked by `ui/templates/zeron-v2/.base.json` is touched.
  - *Tests:* Rust, in `forge_link_previews.rs`: the old thirteen by name (labels, redaction, `host_blocks_private_and_localhost`, the two HTML parsers, oEmbed, the cache, the GitHub kinds) and twelve more on the fake client (an address that may not be fetched is never asked for; a redirect to a private host, to another scheme, or a fourth one is refused; a body over the cap, a failure and a non-page say nothing; YouTube's order; a name resolving inward; once per address; nothing fetched while off; the preview refusal; the chip's box and colours); `carried_settings::tests::link_previews_come_across_as_they_were_set`. UI: `ui/tests/forge_link_urls.test.luau` (the old `link_chips.rs` tests by name, its fifth, off while the setting is off, on the fixture; and the atoms' rules) and `ui/tests/forge_link_previews.test.luau` on `ui/forge_link_previews_stub.luau` (off: nothing asked; on: asked once an address, the draft and what is sent unchanged, the chip's words; typing waits; code and link syntax skipped; the keys, a click past the line's end, the tooltip, the Settings row).
  - *Left:* the two-atom chip, until zgx draws an atom's picture once: undoing a deleted chip takes two undos. The first chip of a run takes a moment (the fonts are read once, off the UI thread); until a chip is drawn its address shows as text. A draft over 32 KiB shows no chips. The old code refused the third redirect although its comment said three were allowed; this follows three. Sent messages and the transcript are untouched (the old patch was the draft only). Not run against the network or a live engine.

### `markdown-chips`
- **User sees:** GitHub (and Cursor Origin) pull-request links in agent replies carry a pull-request glyph tinted open, draft, merged or closed.
- **Old code (`bc422ebff`):** `crates/ui/src/markdown/chips.rs` (`decorate`, `Chips`, `Painter`), `pr_ref.rs` (`request_state`; cache: merged/closed kept, open/draft 5 min, misses 15 min, rate-limit park, 60 s refresh), `markdown/render.rs`, `link_presentation.rs`.
- **Depends on (engine/client):** RPCs `PullRequestState` / `OriginPullRequestState`, `zeron_proto::pr::{parse_pr_url, PrRef, PrState, PrStateReply}`: present (engine `source_control/pr_state.rs`).
- **zgx today:** not at all. The transcript's `link_chip` hook (`apps/zgx/ui/screens/chat/link_chips.luau`, typed in `ds/markdown.luau` as `{ file?, skill? }`) only does file and skill chips. PR icons (`assets/icons/ui/pull-request*.svg`) and `$zeron.pr.*` tokens exist.
- **Port size:** M. New host action for `PullRequestState` with the cache, and a third `link_chip` result that puts a tinted icon in the span.
- **Notes:** 6 inline tests in `chips.rs`, 5 in `pr_ref.rs`. iOS: `crates/mobile/src/layout/pr_marks.rs`.
- **Ported (group 17):** a link to a GitHub or Cursor Origin pull request in a reply (a markdown link or a bare address; the chat page, lane tabs and split panes alike) has a glyph before its words in its state's colour: open, draft, merged (the merge mark, violet whatever the accent) or closed, the glyphs and `$zeron.pr.*` tokens the composer's PR pill uses. It stays a link. Until the state is known, and when it can't be read (no `gh`, a private repository), the link is plain and no room is held; the glyph appears in place when the answer comes.
  - *Host:* `apps/zgx/src/forge_pr_links.rs`. Shared `forge.pr.states` (address → state, every window) and `forge.pr.tick`; async action `forge.pr.want(url)`, refused in a preview (`plugins::preview` `BLOCKED`). The old cache rules, in `Book`: merged and closed kept for the run, open and draft asked again after 5 min, a miss after 15 min, a rate limit parks every lookup for the wait the host names (30 min at most), a lookup in flight holds its pull request for 60 s. A 60 s tick moves `forge.pr.tick` only when an open or draft answer has aged or a lookup found no engine; scripts then ask again for what is drawn, so a link scrolled away or in a closed chat costs nothing. An answer that changes nothing publishes nothing.
  - *No double poll:* before the engine is asked, `plugins::pr_state_heard` reads what the app already holds for its chats' own pull requests (each checkout watch's answer in the plugin bridge, then the Forge stamps; `forge_prs::state_in`). A chat's link to its own PR therefore reads the badge's state and makes no `PullRequestState` call. A checkout watch can't tell a draft from open (the engine's `ChangeRequestState` has no draft), so such a link shows open where the badge does.
  - *Scripts:* `ui/ds/forge_pr_glyph.luau` (ui-free: which addresses could be a pull request's, the glyph by state), `ui/account/forge_pr_links.luau` (the wrapper: `state(url)` asks once a tick, after the turn), `ui/screens/chat/link_chips.luau` (the third result, `{ pr = state }`); hunks in `ds/markdown.luau` (`link_chip` is now asked about web links that could be a pull request's, the glyph goes on the link's first run only, and the paragraph is rebuilt when the state changes) and `ds/transcript.luau` (the type).
  - *Tests:* Rust, in `forge_pr_links.rs`: the old `pr_ref.rs` four (`refresh_policy_only_re_asks_what_can_change`, `confirming_an_unchanged_state_publishes_nothing`, `host_replies_settle_into_state_miss_or_park`, `rate_limiting_parks_every_lookup`; its fifth, merged is violet, is group 4's `themes::tests`) and five more (an offline lookup, states by address, the method per forge, the tick, the preview refusal); `forge_prs::tests::a_pull_request_already_heard_of_is_found_by_what_names_it`. UI, `ui/tests/forge_pr_links.test.luau` on `ui/forge_pr_links_stub.luau`: the old `chips.rs` cases (a glyph before a known link, Origin's, an unknown one asked once and given no room, a label in several runs gets one glyph) plus the glyph arriving in place, once-a-tick asking, and the glyph and token per state. The old "relabelled file links" and "later stages" tests covered GPUI's layout pipeline and have no zgx counterpart.
  - *Left:* a reply's link to the chat's own draft PR shows open when only the checkout watch knows it (above). Not run against a live engine.

### `transcript-density`
- **User sees:** Appearance → Transcript → "Tool calls and thinking" with four levels: Summary (one "Worked for…" line per turn), In progress (groups closed, the running or last tool shown under the trailing group), Full (groups fold, latest open), Expanded (everything open). The choice follows the account across devices.
- **Old code (`bc422ebff`):** `crates/ui/src/density.rs` (`TranscriptDensity`, `install`, `follow`, `seed_or_apply`), `transcript/levels.rs` (`shown_tool`, `latest_tool_group`, `trailing_tool_group`), `settings/density_row.rs`, `settings/appearance.rs`, `settings/search.rs`, `transcript.rs`.
- **Depends on (engine/client):** RPCs `SetDensity` / `WatchDensity`, `zeron_proto::density::{DENSITY_KEYS, DensitySettings, SetDensityParams}`, registry row `preferences/transcript` (`crates/doc/src/registry/transcript_density.rs`): all present.
- **zgx today:** ported (port group 11). Settings → Appearance → Transcript has the row "Tool calls and thinking", a select of Summary, In progress, Full (the default) and Expanded with the old helper line under it; General's Compact mode switch is gone, and a device that had it on is on Summary. The level follows the account, with the fork's rules (`seed_or_apply`): a frame naming another level becomes this device's; nothing is written before the first frame; an account holding none (its replica having heard) is given this device's level once a connection, unless that's the default, so an old Compact mode seeds Summary; a change here is written.
  - *Levels:* Summary is upstream's `compact` layout, untouched (one "Worked for…" line a turn). In progress keeps every group closed, and the conversation's last row, when it is a group, shows one call under its line: the latest still running, else the last (`shown_tool`). Full folds groups and keeps the conversation's latest group open after it settles (`latest_tool_group`; upstream zgx alone opens a group only while it works). Expanded opens every group and every call and thought in it. A group or call its reader opened or folded stays as they left it at every level.
  - *Host:* `apps/zgx/src/chat/density.rs`, a child module of `chat.rs` (three small hunks there): the shared state `forge.density` (`{ frames, seed, density? }`, from `WatchDensity`), the action `forge.density.set` (`SetDensity`; one of the four keys, refused in a preview: `plugins::preview` `BLOCKED`), the call `chat.forge_last_group` (a long settled reply's last group, from the blocks the host set aside), and `forge_shown` on a group's block when the call In progress shows isn't its last (calls made together, an earlier one still running: only the host knows `resolved`).
  - *Scripts:* `ui/ds/forge_density.luau` (the levels and their rules, ui-free; `bind` gives the design system the app's level), `ui/account/forge_density.luau` (the wrapper), `ui/screens/settings/forge_density.luau` (the level, the follow, the row) with `forge_density_rules.luau` (ui-free), required from `screens/chat/shared.luau`; hunks in `ds/activity.luau` (a `forge` prop: which group is the latest, the call to show; `call_open`) and `ds/transcript.luau` (`latest_group`, `forge_shown`), `screens/settings/appearance.luau` and `general.luau`.
  - *Kept as:* upstream's `prefs.compact_transcript` (`settings_compact_transcript`: Summary, on or off) and `forge_transcript_density` (which of the other three while it's off). So what read the old switch (`screens/chat/session.luau`, `lane_tab.luau`, the host's `chat.compact`) is unchanged, and no file tracked by `ui/templates/zeron-v2/.base.json` is touched.
  - *Tests:* host unit tests in `density.rs` (frames, the seed once a connection, set's keys, preview, the last group of a set-aside reply, `forge_shown`); `ui/tests/forge_density.test.luau` on `chat_fixture` and `shell_fixture` with `ui/forge_density_stub.luau` answering as the host: the old four rule tests, one test a level over a turn with groups, the account applying and being written, the seed from the old switch, the Appearance row.
  - *Left:* Full looks back at most 24 messages for the latest group (`REACH`): a conversation ending on more than that with no tool call shows none open. Lane tabs and split panes follow the level through the same `ds.Transcript`; a `ds.Activity` used outside a transcript (no `forge` prop) keeps upstream's rule for its group, open only while it works. The locale keys `settings.general.compact_mode.*` are left in place (upstream's). Not tried against a live engine with a second device.
- **Port size:** M–L. Two new layouts across `ds/transcript.luau` and `ds/activity.luau`, a select replacing the switch, and a host watch/set so the level syncs.
- **Notes:** the 4 inline tests in `density.rs` are ported in `ui/tests/forge_density.test.luau`; engine test `crates/engine/tests/it/density_sync.rs` present. Compact maps onto Summary (coordinator's decision). iOS does not have it.

### `running-subagents-card`
- **User sees:** Under the latest message of a top-level chat, a card "N running" listing its child chats that are working: spinner, `t-NN` tag, title, coarse elapsed time, and a line of live activity or "Starting…". Click opens the child. Hidden while the parent itself is working.
- **Old code (`bc422ebff`):** `crates/ui/src/running_children.rs` (`RunningChild`, `running_children`, `rows_for`, `trailer`, `subline`, `elapsed_label`, `activity_line`), `transcript.rs`. About a dozen other files only gained `last_message_author: None` in `Chat` literals.
- **Depends on (engine/client):** `zeron_proto::view::{live_activity, shows_running_children, split_task_tag, display_status}`, `Chat.last_message_author`: present.
- **zgx today:** Ported (core). The card is under the last transcript row of the chat page: `apps/zgx/ui/screens/chat/forge_running_children.luau` (`tail`), given to `ds/transcript.luau` through a new `tail` prop by `screens/chat/session.luau`. Which chats, their order and words are the pure `ui/screens/chat/forge_running_rules.luau` (`rows`, `heading`, `elapsed`, `subline`). The host says what each working side chat is doing: `apps/zgx/src/forge_running_children.rs` (`Running`: turn start, `live_activity` clipped to 96, `split_task_tag`), put on the child's row as `forge_running` by `src/sessions.rs` `child_row`. A row opens the chat as a panel tab (`lanes.open`). Hidden for side chats and while the chat's own turn is on (its row says working, or a reply or a send is under way in this window). Fixture commands `forge_children_run`, `forge_child_moves`, `forge_children_rest`, `forge_parent_works`/`_rests` (`ui/forge_subagents_stub.luau`); tests `ui/tests/forge_running_children.test.luau`, the Rust module's own, `sessions.rs` `a_working_side_chat_says_what_it_is_doing`.
- **Port size:** Done. Left: (1) a chat shown in a panel tab (`lane_tab.luau`, a zeron-v2 tracked file) has no card; (2) a child's live terminal line (`Session.terminal_activity`) reaches the card with the next sessions publish, not the moment it changes: `sessions.rs` `Live` decides what is worth publishing and was left alone; reply text and status are live; (3) the composer deck's running tab still lists the same chats (upstream's surface), so a coordinator at rest shows both.
- **Notes:** The 6 old tests are ported: selection, order, hiding and the remote device in the Luau rules test, `activity_is_never_the_prompt` and the clip in Rust. iOS: `apps/ios/Zeron/Session/RunningSubagents.swift`. `ds/transcript.luau` `row()` is now a column (the message, then `tail` on the last row) so the card is outside the message's measured height. Meets group 2 here: its tool tray floats over the composer, the card is in the transcript above it.

### `subagent-wait`
- **User sees:** When a live turn is only waiting on subagents it spawned, the working line becomes a quiet "Waiting for N subagents…" with no flavour word, spinner or timer.
- **Old code (`bc422ebff`):** `crates/ui/src/transcript/waiting.rs` (`waiting_label`, `waiting_for_subagents`, `waiting_trailer`), hook in `transcript.rs`.
- **Depends on (engine/client):** nothing new. Transcript part fields `subagentStatus` and the subagent-spawn call kind: present.
- **zgx today:** Ported (core). The host counts the subagents a streaming reply waits on where it builds the reply's row: `apps/zgx/src/forge_subagent_wait.rs` `waiting_on` (the GPUI rule: the reply ends on a spawn or its narration, no other tool runs), published as `forge_waiting` on the row by `src/chat.rs` `message()`. The line is `apps/zgx/ui/screens/chat/forge_subagent_wait.luau` (pure), said by `screens/chat/turn_glue.luau` when `turn_state` has nothing to say, so the chat page and side-chat tabs both show it. Fixture commands `forge_wait_2`, `forge_wait_1`, `forge_wait_none`; tests `ui/tests/forge_subagent_wait.test.luau` and the Rust module's own.
- **Port size:** Done. Left: a reply patched in place while it streams (`chat.rs` `LiveRow`) never carries the count, which is right today because a patched row always ends on a plain call or thought; if `plain_part` ever admits agent calls, `forge_waiting` has to be patched too.
- **Notes:** The 2 old tests are ported in `forge_subagent_wait.rs`. No iOS equivalent found. An interrupted or Cloud-asleep turn keeps its own line (`turn_state` wins).

### `side-chats`
- **User sees:** In the sidebar, side chats sit as single indented title lines with a tree guide under their parent (also in the archive). A "Side chats" toggle in the sidebar's View menu turns them off, and the choice follows the account.
- **Old code (`bc422ebff`):** `crates/ui/src/shell/spaces.rs` (`sidebar_side_chats`, `side_chat_block_extra`, `render_indented_side_chat`, `with_side_chats`, `SidebarViewRow::ShowSideChats`), `settings.rs` (`sidebar_show_side_chats`), `session_list_sync.rs`, `state.rs`.
- **Depends on (engine/client):** `SetSessionListDisplay` / `WatchSessionListDisplay` and `show_side_chats` in `zeron_proto::session_list`: present (engine `crates/engine/src/workspace_host/session_list.rs`). `zeron_client::session_list::side_chats`: present but not usable from zgx (no `zeron-client` dependency).
- **zgx today:** not in the sidebar, by design: children are published as `sessions.children[parent]` (`apps/zgx/src/sessions.rs`, `apps/zgx/ui/account/sessions.luau`) and shown in the panel home, as panel tabs (`screens/chat/lanes.luau`) and as the parent's "● N" pill. The View menu's Show list in `ds/sidebar.luau` has no side-chats row, and zgx does not watch `WatchSessionListDisplay`.
- **Port size:** M. Nested rows in a virtualised list with drag and drop (`ds/sidebar.luau`), the View toggle, and the synced flag.
- **Notes:** old test `side_chats_follow_the_parent_shelf_and_the_sidebar_sort` in `spaces.rs`. iOS: `apps/ios/Zeron/SessionList/SessionListSettingsViewController.swift`, `Machines/MachineViewController.swift`. This goes against how upstream zgx chose to place children, so confirm it is still wanted.

### `plan-view`
- **User sees:** A Plan tab in the right pane showing the agent's plan write-up; it appears once a write-up exists and comes forward when a new one arrives. A Build button, shown while the plan is waiting and no turn runs, leaves plan mode and sends the build prompt.
- **Old code (`bc422ebff`):** `crates/ui/src/plan.rs` (`Plan`, `latest_plan`, `plan_arrived`, `build_prompt`, `render_plan`), `shell/plan_surface.rs` (`PlanPane`, `RightSurface::Plan`, `track_plan_arrival`), `composer/plan_build.rs`, `pickers/plan_mode.rs`, `shell.rs`, `pickers.rs`.
- **Depends on (engine/client):** `zeron_proto::plan::{plan_markdown, plan_document_write, is_plan_document}`: present and callable from zgx. `zeron_doc::plan::plan_awaiting_build`: present but `zeron-doc` is not a zgx dependency. Engine `sessions/mode_mirror.rs`: present.
- **zgx today:** ported (group 12). Host: `apps/zgx/src/chat/plan_view.rs`, a child module of `chat.rs`, notes each entry's plan facts (write-up, plan document revised, tree write, todos) as its frame lands in `heard_frame`, because settled entries drop their JSON, and publishes `forge.plan` (`{ id, whole, markdown?, awaiting, todos }`) per window; the call `forge.plan.build` leaves plan mode (chat config `plan = false`, a plan `modelOptions.mode` dropped) and sends the build prompt through `View::send`, a no-op while a turn runs, refused in plugin and template preview. `plan_awaiting_build` is re-implemented there over those facts (no `zeron-doc` dependency), with its tests ported. UI: `ui/screens/panel/plan.luau` (tab kind `plan`, `ds.Markdown`, Build, the arrival rule) and `plan_api.luau`; the panel home offers a Plan row (letter P) once a write-up exists; small hunks in `screens/panel/init.luau` (and the zeron-v2 copy), `state.luau`, `home.luau`.
- **Port size:** M. Host pulls the plan markdown out of the entries, a new panel tab kind renders it with `ds.Markdown`, plus the Build action and the arrival rule.
- **Notes:** the old `plan.rs` tests are ported in `plan_view.rs` and `ui/tests/plan_view.test.luau` (fixture `ui/plan_fixture.luau`); `crates/doc/tests/plan_pending.rs` cases are ported beside them. Differences from the old app: zgx opens a chat on its newest entries and loads the rest after, so the first look seeds only once the whole transcript is read (`whole`); Build carries the composer's unsent model and effort pick, as a typed message would. `crates/engine/tests/it/mode_mirror.rs` present. iOS: `apps/ios/Zeron/Plan/PlanSheet.swift`, `Session/ModelPickerPlan.swift`.

### `turn-recovery`
- **User sees:** A prompt whose turn ended without showing anything is put back in the empty composer, with a caption, after a 1.5 s grace. A turn the user stopped part-way through an answer shows "Stopped. Continue", which sends "Continue where you left off." on the same session.
- **Old code (`bc422ebff`):** `crates/ui/src/composer/turn_recovery.rs` (`TurnRecovery`, `AwaitedSend`, `HandedBack`, `settle_action`, `run_settled`, `RESUME_PROMPT`), wiring in `composer.rs`.
- **Depends on (engine/client):** `zeron_doc::turn_outcome::{produced_output, interrupted_tail, is_output, RECOVERY_GRACE_MS}`: present. `zeron_client::turn_recovery` (the shared state machine iOS uses): present. Neither crate is a zgx dependency.
- **zgx today:** ported (group 3), for the window's chat composer. Host: `apps/zgx/src/chat/turn_recovery.rs`, a child module of `chat.rs`. The two `turn_outcome` rules are written again there over the entries' JSON (no `zeron-doc` dependency: zgx links only `zeron-proto`, and the rules are a dozen lines), with that module's tests ported. A prompt is watched from `chat.send` when it goes straight to the transcript (never one queued, never Continue's own); once the session row has moved and is no longer live it gets the 1.5 s grace, then `produced_output` decides. The host publishes `forge.turn` per window (`{ id, stopped?, silent? }`): `silent` carries the prompt's words until the script takes it (`forge.turn.taken`), `stopped` the id of the reply a Stop cut short while no turn runs. UI: `ui/screens/chat/forge_turn_recovery.luau` (rules in `forge_turn_rules.luau`, host half in `forge_turn_api.luau`) puts the words back if the composer is empty and says both lines under the conversation's last row (the transcript's `tail`, over the running side chats' card): "No reply came back, so your message is in the box again." (gone once the words are edited) and "Stopped." with Continue, which sends "Continue where you left off." through the composer's own send, and goes once something is typed or queued. Hunks in `screens/chat/composer.luau` (and the zeron-v2 copy) and `screens/chat/session.luau`.
- **Port size:** done for the chat page. Left: side chats and split panes (`lane_tab.luau`) have neither line; a new chat's first message is watched only if the page gave it an id; what the prompt carried (files) is not handed back, as in the old app. The lines sit under the transcript rather than over the composer as the old caption did (the composer's deck would have folded them into an "Alerts" pill).
- **Notes:** the 6 `turn_recovery.rs` tests are ported: the rule tests in `turn_recovery.rs` and `ui/tests/forge_turn_recovery.test.luau` (the empty-box half of the hand-back is the script's), the three behaviour tests as host tests over frames and session rows. Differences from the old app, both for group 3's other patches: a queued message sent now (`queue-send-now`) ends the watch on the prompt whose turn it stops, so an interrupted prompt is never handed back as if it failed; and the messages a Stop cancelled (`cancelled-send-marker`) are stepped over when looking for the stopped reply, and are never handed back themselves (they say "Not sent" in the transcript). iOS: `apps/ios/Zeron/TurnRecovery/TurnRecovery.swift`, `crates/mobile/src/client_ffi/turn_recovery.rs`. The old series folded the desktop halves of `archive-undo` and `resume-queue-thaw` into this patch; neither is ported here.

### `send-interrupts`
- **User sees:** While a turn runs, Send or Enter stops it and runs the new message now (tooltip "Send now (interrupt) · ⌥↩ queues"); Alt+Enter queues it for the next turn instead.
- **Old code (`bc422ebff`):** `crates/ui/src/composer.rs` (`SubmitRoute { Send, InterruptNow, Queue }`, `submit_route`, `SendButtonMode::Interrupt`, `QueueSubmit` on alt-enter, `send(text, queue, interrupt_now)`), call-site updates in `composer/plan_build.rs`, `turn_recovery.rs`, `files/mod.rs`, `pickers.rs`.
- **Depends on (engine/client):** RPCs `QueueMessage`, `SendQueuedMessageNow`: present.
- **zgx today:** superseded, not ported (group 3). Dan's rule of 2026-11-20 replaces it: "enter should queue, but on an empty input, it should interrupt the next item in the queue. this allows a double enter to \"force send\" a message". So zgx keeps what it did: `chat.send` queues while a turn runs (`apps/zgx/src/chat.rs`, the `QueueMessage` branch with `holdForTurnEnd`) and the button is labelled as queueing. The force-send is the second Enter, which is `queue-send-now` below. There is no Alt+Enter route.
- **Port size:** none. Folded into `queue-send-now`.
- **Notes:** `docs/forge-patches.md` at `bc422ebff` said this patch was "carried unchanged in its own patch, pending a decision on whether to fix or drop it"; the rule above is that decision. The send button's tooltip while a turn runs says what Enter does under it (`ds.composer.forge_queue_tip`). iOS: `apps/ios/Zeron/Session/CoreSessionSource.swift`.

### `queue-send-now`
- **User sees:** Every queued row has a "Send now (interrupt)" button that stops the turn and sends it. Enter on an empty composer with a queue sends the top row now.
- **Old code (`bc422ebff`):** `crates/ui/src/queue_pop.rs` (`pop_target`, `Composer::queue_pop_head`; gated on `MESSAGE_QUEUE_ACTIONS_V1`), the extra row action in `queue.rs`, the empty-Enter branch in `composer.rs`.
- **Depends on (engine/client):** RPC `SendQueuedMessageNow`, capability `MESSAGE_QUEUE_ACTIONS_V1`: present.
- **zgx today:** ported (group 3), under Dan's rule of 2026-11-20 (see `send-interrupts`): Enter queues, and Enter on an empty composer while a turn runs stops the turn and sends the next queued message, the top of the queue. Host: `apps/zgx/src/chat/queue_now.rs`, a child module of `chat.rs`. `chat.queue` takes `op = "now"`, always `SendQueuedMessageNow` (`op = "send"` keeps its Steer or Send next choice), refused in plugin and template preview with the rest of `chat.queue`. Each row of the session's `queue` carries `now = true` where it can be sent now: nothing holds it (`deliveryGate`) and its host runs queue actions (this device, or a device row advertising `MESSAGE_QUEUE_ACTIONS_V1`, or one whose Forge version implies it; `sessions::device_row`). UI: `ui/ds/forge_queue_now.luau` (the rule: the first row, if it can go), the empty-Enter branch and the send and Stop tooltips in `ds/composer.luau`, the row's "Send now (interrupt)" (a bolt beside Edit and Remove, while a turn runs) in `ds/composer_dock.luau`, `on_queue_now` in `screens/chat/asks.luau`, wired in `screens/chat/composer.luau` and `lane_tab.luau` (and the zeron-v2 copies), so the chat page, split panes and side chats all have it.
- **Port size:** done. Left: under the setting "⌘↩ sends" plain Enter breaks the line, so the empty-Enter force-send is not offered there (the row button is); ⌘Enter on an empty composer keeps zgx's own meaning in both settings, the newest row's Steer or Send next.
- **Notes:** the 3 `queue_pop.rs` tests are ported in `queue_now.rs`, beside tests for the capability check and the op's method; `ui/tests/forge_queue_now.test.luau` covers Enter with words, empty Enter (head, idle, empty queue, held head, host without the capability), ⌘Enter, and the row button (fixture `ui/forge_turns_stub.luau`). iOS: `apps/ios/Zeron/Session/CoreSessionSource.swift`.

### `cancelled-send-marker`
- **User sees:** A message that Stop cancelled before it ran stays in the transcript dimmed, captioned "Not sent: stopped before it ran", with a "Send again" action.
- **Old code (`bc422ebff`):** `crates/ui/src/transcript.rs` (`RowKind::User { not_sent }`, `NOT_SENT_CAPTION`, `TranscriptEvent::Resend`), `composer.rs` (`resend_text`), `shell.rs`.
- **Depends on (engine/client):** engine writes the cancelled user row with `MessageStatus::Aborted` (`crates/engine/src/doc_host.rs`): present.
- **zgx today:** ported (group 3). Host: `apps/zgx/src/chat/not_sent.rs`, a child module of `chat.rs`. A user entry with `status = "aborted"` gets `not_sent = true` on its row (`message`), and is never the prompt that waits on a reply (`publish_messages`). "Send again" is the existing `chat.retry`: for a row marked `not_sent` it sends the row's words as a new message through `View::send` (queued if a turn runs), refused in plugin and template preview with the rest of `chat.retry`; the cancelled row stays, marked. The words are read from the built row, so a cancelled message whose entry has settled still sends again. UI: `ui/ds/forge_not_sent.luau` (the words at 0.55 opacity through `UserMessage`'s `opacity`, the line "Not sent: stopped before it ran" and "Send again" under the bubble), two hunks in `ds/transcript.luau` (`Message.not_sent`, the line, `on_retry`), one prop in `ds/user_message.luau`. The chat page, lane tabs and zeron-v2 all pass `on_retry` already.
- **Port size:** done. Left: what the cancelled message carried (files, pictures) is not sent again, as in the old app; "Send again" can be pressed more than once, each a new message.
- **Notes:** `a_stopped_user_message_is_marked_not_sent` is ported in `not_sent.rs`, with tests for the waiting line, the resend and a settled entry; `ui/tests/forge_not_sent.test.luau` covers the marker and the resend (fixture `ui/forge_turns_stub.luau`). In zgx a cancelled send comes from a queued message steered into a turn (or a send that reached the engine mid-turn) and then stopped: the person's own queue rows stay in the queue, paused. iOS: `crates/mobile/src/layout/rows.rs`.

### `slash-space`
- **User sees:** `/space` on a new conversation opens the project picker and clears the command; it is not offered once the chat has started.
- **Old code (`bc422ebff`):** `crates/ui/src/composer.rs` (`WorkspaceCommand::Space`, catalog entry), `pickers.rs` (`PickerKind::Space`), `shell.rs`.
- **Depends on (engine/client):** none.
- **zgx today:** ported (port group 18). `CATALOG` in `apps/zgx/ui/screens/chat/zeron_commands.luau` has `space` (`new_chat = true`). `rows(taken, in_chat, where)` offers it only before the chat starts and only where the composer has its own Work-in panel: the chat page's composer passes `space = true` to `Completions.bind`, and v2's composer passes `true`. Side chats (`lane_tab.luau`) don't offer it. `run("space")` calls `shared.open_where_picker()`, which bumps `shared.open_where`. `ds.Composer`'s `open_where` prop opens the branch chip's panel (`open_with`) and then its Project submenu, which opens once per bump even though the panel builds it only after opening. Picked from the list or sent alone, the token goes and nothing is sent.
- **Port size:** done. Tests: `chat_invocations.test.luau` ("`/space` on a new chat opens Work in…", "a new chat's draft of only `/space`…").
- **Notes:** no iOS equivalent found. To offer it in a side chat before its first message, `lane_tab.luau` would set `space = true` and handle `"space"` in `run_command` with its own counter, as it already does for `model`.

### `slash-catalog-cache`
- **User sees:** The first `/` or `$` menu in a workspace opens at once instead of after a pause.
- **Old code (`bc422ebff`):** the patch is mostly engine. The UI part is `Composer::prefetch_slash_catalog` and `slash_prefetched` in `crates/ui/src/composer.rs`: once per workspace and harness, when the user types prose, it fires `ListCommands` and `ListSkills` to warm the host's cache.
- **Depends on (engine/client):** RPCs `ListCommands`, `ListSkills`; engine cache `crates/engine/src/invocation_cache.rs`: present.
- **zgx today:** ported (port group 18). `Invocations.warm(harness, target, text)` in `apps/zgx/ui/screens/chat/invocations.luau` calls `M.load` when the draft has words and no `/`, `$` or `@` token at its end, and only if that agent and place (`M.key`: harness, device, chat or project) has never been read. An effect in `screens/chat/completions.luau` calls it, which covers the chat page's composer and side chats; v2's composer has its own effect. Once the list is read, the effect returns before reading the draft, so it stops following keystrokes. A `/` still reads the list again as it opens, but its rows show at once.
- **Port size:** done. Test: `chat_invocations.test.luau` ("typing words reads the agent's list once for each place…").
- **Notes:** old test `typing_prose_warms_the_host_catalog_once_per_workspace` in `composer.rs`. The commit's trailer is `slash-commands`, the patch `slash-catalog-cache` was folded into (`docs/forge-patches.md`). zgx keys the list per chat and not per workspace, so each chat warms once.

### `agent-message-lines`
- **User sees:** A message from another chat, or a reply delivered when that chat's turn ended, folds to one muted line: "Reply from [mark] Chat", "Message from [mark] Chat", or "Message from Agent [tile] Name". Clicking the line shows or hides the body; the name opens that chat.
- **Old code (`bc422ebff`):** `crates/ui/src/transcript/agent_line.rs` (`render_agent_message`, `toggle_agent_line`, `render_agent_line`), `transcript.rs` (`AgentSender { chat_id, title, reply }`), `shell/agent_look.rs` (`look_tile`), `shell.rs`.
- **Depends on (engine/client):** `zeron_proto::agent_messages::agent_message_sender`: present. `zeron_proto::chat_wait::{parse_routed, RoutedKind}` for the reply flag: present. Agent identity for the tile comes from the agents patch (inventory elsewhere).
- **zgx today:** Ported (core), replacing upstream's `sender_line`. `apps/zgx/ui/ds/forge_agent_line.luau` draws the line (`Message from` / `Reply from` / `Message from Agent`, mark or tile, name, chevron), folded by default, open state by message id in `forge_agent_lines_open`; the name is a link that opens the chat when it is listed. `ds/transcript.luau` shows the bubble and its hover lane only while the line is open. `apps/zgx/src/chat.rs` `message()` adds `sender.reply` by `src/forge_agent_lines.rs` `is_reply` (`chat_wait::parse_routed`). Fixture `ui/forge_agent_line_fixture.luau`, command `forge_reply_from_chat`; tests `ui/tests/forge_agent_line.test.luau`, `ui/tests/chat_sender.test.luau` (updated for the fold), the Rust module's own.
- **Port size:** Done. Joined with group 1: `screens/chat/shared.luau` `chat_of` returns `agent = { name, tile }` (`ds/agent_tile` at 14) from `account/forge_agents` `for_chat(id)`, so a coordinator's message reads `Message from Agent [tile] Name` (test in `ui/tests/chat_sender.test.luau`, stub command `forge_agents_stub.coordinates`). Left: opening a line at the end of a chat lifts the line by the body's height, as any zgx row that grows there does; GPUI held the line still. Not ported: it needs the transcript's end-hold released, in `ds/transcript.luau`'s scroll code.
- **Notes:** Old test `replies_and_messages_tell_apart` is ported in `forge_agent_lines.rs`. iOS: `crates/mobile/src/layout/rows/agent_line.rs`. Meets group 1 in `ds/transcript.luau` (`row()` and `Props`; group 1 edits the `reply(...)` call two lines below this patch's last hunk and adds `View.chat_of`), `src/chat.rs` `message()`, `ui/chat_fixture.luau` requires and the locale files.

### `open-links-setting`
- **User sees:** Settings → General → "Open links in" (Zeron browser or default browser).
- **Old code (`bc422ebff`):** `crates/ui/src/settings/open_links_row.rs`, `settings/shortcuts.rs`; setting `open_web_links_in_zeron`.
- **Depends on (engine/client):** none.
- **zgx today:** already, under Settings → Browsing: `apps/zgx/ui/screens/settings/browser.luau`, `prefs.open_links` in `screens/settings/prefs.luau`, read by `ds/links.luau`.
- **Port size:** none.
- **Notes:** none.

### `chat-titles`
- **User sees:** Settings → General → Thread naming gains a "Rename threads" select: new chats only, every turn, or every few turns.
- **Old code (`bc422ebff`):** the patch is mostly engine. The UI part is `crates/ui/src/settings/title_frequency.rs` (`TitleFrequencyRow`, 124 lines) plus 8 lines in `settings/thread_naming.rs`.
- **Depends on (engine/client):** RPCs `GetTitleFrequency` / `SetTitleFrequency` (`crates/engine/src/title_frequency.rs`): present.
- **zgx today:** ported (port group 18). The row is `apps/zgx/ui/screens/settings/title_frequency.luau`: it is asked once a visit, a pick shows at once, and a refusal puts the old value back with a toast. The select offers `newChat`, `everyTurn` and `everyFewTurns`, and the description under it says what each does. `general.luau` adds only the require, the search entry, the load and the row under Thread naming. `GetTitleFrequency` / `SetTitleFrequency` are in `ENGINE_METHODS`, and `ui/settings_stub.luau` answers both.
- **Port size:** done. Tests: `ui/tests/title_frequency.test.luau`, and `the_title_frequency_is_one_of_settings_engine_methods` in `src/settings.rs`.
- **Notes:** engine tests `crates/engine/tests/it/title_frequency.rs`, `agent_titles.rs` present. Against an engine without the methods, the row says "outdated" (`settings.engine`'s word for an unknown method).

### `next-turn-config`
- **User sees:** nothing on desktop. The `crates/ui` part only added `next_config: None` to `Chat` literals in about fifteen test and fixture files; desktop never parked a mid-turn model pick.
- **Port size:** none.
- **Notes:** optional follow-up, not a port: the mid-turn picker exists on iOS only (`crates/mobile/src/client_ffi/mod.rs`, `apps/ios/Zeron/Session/CoreSessionSource.swift`). zgx writes config through `Mutate setChatConfig` (`apps/zgx/src/chat.rs`). The only write path for `nextConfig` is `zeron_client::Client::set_session_next_config`, which zgx cannot call, so offering it there needs a new RPC or dependency.

### `open-tail-prewarm`
- **User sees:** A long chat opens showing its latest messages at once, with older history filling in above without the view jumping.
- **Old code (`bc422ebff`):** `crates/ui/src/transcript.rs` (`TranscriptPreparation::prepare_limited`, `finish_rows`, `OPENING_VISIBLE_TAIL = 128`, `PreparedTranscript.partial`), `state.rs` (`spawn_transcript_watch` builds rows for the last 128 first, paints, then finishes the rest in the background; `opening_tail_filled` keeps the list pinned to the end).
- **Depends on (engine/client):** `WatchDocMessages` with `openingTail` and `historyPending` (upstream), the stored 128-message tail and boot prewarm (`doc_host.rs`, `crates/sync/src/store.rs`): present.
- **zgx today:** already, by its own means. `apps/zgx/src/chat.rs` `subscribe()` watches with `openingTail: true` plus `known` sums for chats whose rows it kept; `heard_frame` merges a `historyPending` tail; `build_in_steps` builds a large reset newest-first; `keep_let_go` / `take_let_go` keep recently left chats' rows so reopening is instant. `sessions.rs` is only the session list.
- **Port size:** none.
- **Notes:** old tests `opening_prepare_builds_only_the_tail_then_finish_fills_the_head`, `opening_tail_is_visible_but_never_replaces_or_caches_complete_history`. The engine half is what zgx benefits from, and it is carried.

### `bounded-open`
- **User sees:** Two small things: "Couldn't load this chat. {error}" with Retry when a transcript fails to open, and a sent-message echo that no longer lingers when it falls outside the opened window.
- **Old code (`bc422ebff`):** `crates/ui/src/state.rs` (`transcript_load_error`, `buried_before_window`), `transcript.rs` (the error row with Retry).
- **Depends on (engine/client):** the engine side (`bounded` flag, `ReadOlderDocMessages`) is missing in the rebased tree, dropped on purpose; upstream's windowed stream (`window` param on `WatchDocMessages`) is present.
- **zgx today:** covered differently. A missing or offline chat shows an empty state with Retry (`apps/zgx/ui/screens/chat/session.luau`, `session_value` in `chat.rs`). The echo rule is moot because zgx receives full history. One small gap: an engine error on open that is not "offline" leaves the skeleton up with no error text.
- **Port size:** none. Nothing user-visible is lost by dropping the patch. Optional S: surface the watch error (`rpc.watch_ending` in `apps/zgx/src/engine/rpc.rs` already reports why a watch ended).
- **Notes:** old test `an_echo_older_than_the_open_window_settles`.

## Appendix: zgx for porters

For an engineer who knows the GPUI app (`crates/ui` at `bc422ebff`) and has not seen `apps/zgx`. Read at
`origin/main` `17d777fa0` (workspace version `0.3.10`); line numbers drift. `src/…` and `ui/…` mean
`apps/zgx/src` and `apps/zgx/ui`; other paths are from the repo root. Written before the self-hosted edge
override (group 0), which is the only fork change in `apps/zgx`: where this says a `beta` build is
production-only, read "unless the bundle names `ZERON_EDGE_URL`".

In one line: the interface is Luau (`ui/`: 157 `ds/` modules, 137 screen modules) on the zgx framework; Rust
(`src/`) makes windows, talks to the engine over raw local IPC and publishes data to scripts; Luau can reach
neither the engine nor the OS without a Rust binding.

### 1. Process model

**Binaries.** `apps/zgx` is its own cargo workspace (`apps/zgx/Cargo.toml:9`), bin `zeron-zgx`. Packaged it is
`Zeron.app/Contents/MacOS/zeron`, with the engine as `Contents/MacOS/Zeron Engine` and the scripts in
`Contents/Resources/ui` and `plugins-builtin` (`scripts/package-zgx-macos.sh:13-14`; `src/main.rs:1352`
`ui_dir`). The engine is still the root workspace's `zeron-engine` (`apps/zeron`). A beta build, or any launch
without dev words (`intro | onboarding | main | gallery | fixture=<x>.luau | --inspect | --safe-mode`,
`src/main.rs:399`), runs the shared CLI `zeron_cli::run(APP_VERSION, Engines::Helper)` (`src/main.rs:260`);
engine subcommands `exec` the helper engine beside the app (`crates/cli/src/lib.rs:274-290`).

**Finding, starting, attaching** (`src/engine/manager.rs`, `src/engine/mod.rs`):

| | dev build | `beta` build |
|---|---|---|
| port | `ZERON_ZGX_ENGINE_PORT`, else 27871 | `ZERON_IPC_PORT`, else 27654 (`manager.rs:180`) |
| data dir | `ZERON_ZGX_ENGINE_DATA`, else `~/.zeron-staging` | `ZERON_DATA_DIR`, else `~/.zeron` |
| engine binary | `ZERON_ZGX_ENGINE_BIN`, else `target/debug/zeron-engine` | the bundle's `Zeron Engine` |
| edge / client | staging; `ZERON_ZGX_ENV`, `ZERON_ZGX_EDGE`, `ZERON_ZGX_WORKOS_CLIENT`, `ZERON_ZGX_CALLBACK_PORT` | production constants only (`src/auth.rs:92,136`) |
| refuses | 27654/27655, `~/.zeron`, `~/.comet-native` unless `ZERON_ZGX_ENGINE_PRODUCTION=1` | 27871, `~/.zeron-staging`, any edge but production (`manager.rs:176-190`) |

- `engine::start_ahead()` (`src/main.rs:342`) starts an engine at launch if nothing holds `<data>/engine.lock`.
- `Engine::supervise` (`src/engine/mod.rs:349`) loops: read `<data>/ipc-token`, dial `ws://127.0.0.1:<port>`
  with `Authorization: Bearer <token>` (`src/engine/rpc.rs:383`), start an engine if refused, back off 250 ms
  to 3 s. An engine already serving the port is used as it is, whoever started it.
- One connection per process, shared by all windows (`mod.rs:105`). On connect it calls `EngineInfo` and runs
  each `on_connect` listener; that is where modules start their watches.
- Dev start (`manager.rs:363-390`) sets `ZERON_DATA_DIR`, `ZERON_IPC_PORT`, `ZERON_EDGE_URL`,
  `ZERON_WORKOS_CLIENT_ID`, `ZERON_CALLBACK_PORT` and removes `ZERON_APP`, `ZERON_ORIGIN`, `ZERON_EDGE_TOKEN`,
  `ZERON_IPC_TOKEN(_FILE)`. Beta start is `zeron_launch::launch` (`crates/launch/src/lib.rs:103-124`): the
  same four plus `ZERON_MANAGED_ENGINE=1` and `ZERON_APP=<bundle>`.

**Environment the interface itself reads:**

- Any build: `ZERON_DATA_DIR`, `ZERON_IPC_PORT` (beta only); `ZERON_AUTO_UPDATE` (`0|false|no` = report only,
  `crates/update/src/lib.rs:1919`, read at `src/about.rs:157`); `ZERON_RELEASES_URL` (update feed base, HTTPS
  only in release builds, `crates/update/src/lib.rs:523-552`); `ZERON_SAFE_MODE` (`src/plugins/preview.rs:467`);
  `ZERON_INSTALLED_AT` (`crates/update/src/lib.rs:918`).
- Only set on the engine child, never read: `ZERON_EDGE_URL`, `ZERON_WORKOS_CLIENT_ID`, `ZERON_APP`,
  `ZERON_MANAGED_ENGINE`. Exporting `ZERON_EDGE_URL` before launching the app does nothing.
- Dev only: `ZERON_ZGX_ENGINE_{HOME,SPAWN}`, `ZERON_ZGX_MOCK`, `ZERON_ZGX_STEP`, `ZERON_ZGX_REPLAY`,
  `ZERON_ZGX_PRIVATE_SIGNIN`, and those `src/dev.rs` gates (`ZERON_ZGX_DEV_PLUGINS`, `ZGX_INSPECT_SOCKET`,
  `ZERON_ZGX_UI`, `ZERON_ZGX_NO_BROWSER`, …).

**`--features beta`** (`apps/zgx/Cargo.toml:22-28`; 26 `cfg` sites in `main.rs`, `auth.rs`,
`engine/manager.rs`, `engine_update.rs`, `terminal.rs`, `dev.rs`) makes this "the Zeron app": app id `zeron`
instead of `zeron-zgx` (`main.rs:161`), application id `sh.zeron.app` with `zeron://` links (`main.rs:353`),
always the `zeron` CLI, production endpoint only, the bundle's managed engine, an updater that follows channels
(`main.rs:246`), and the old app's sidebar settings carried once (`src/carried_settings.rs`).

**Version.** `apps/zgx/build.rs:44-56` exports `ZERON_APP_VERSION` = `ZERON_BETA_VERSION` (build-time env) if
set, else the workspace version. `about::APP_VERSION` (`src/about.rs:47`) goes to `zeron_update::set_app_version`
(`main.rs:242`) and to clap, so `zeron --version` prints `zeron <APP_VERSION>` (`crates/cli/src/lib.rs:257`).

**Updates: three modules, easy to confuse.**

- `src/about.rs` is the app's own updater, active only when `zeron_update::detect_install()` supports desktop
  updates. Unless `ZERON_AUTO_UPDATE` is off it stages in the background (`crates/update/src/desktop.rs:37`
  `stage_offer`, into `<data>/updates/<ver>/`). "Restart to update" calls `InstallKind::apply_desktop`, stops
  the managed engine and quits; a staged update also installs at quit (`about::install_on_quit`, `main.rs:391`).
- `src/updates.rs` is other things' updates: agent (harness) updates per device and Zeron on other devices
  (`WatchHarnessUpdates`, `UpdateStatus`, `ApplyUpdate`).
- `src/engine_update.rs` is the stale-engine check: dev compares `EngineInfo.build` with
  `zeron-engine --build-id`; beta checks capability `zgx-interface-v1` (`crates/proto/src/workspace.rs:43`).

**Does `0.2.138.202611182240` work?** In Rust yes; in the packaging scripts no.

- `build.rs:50-54` takes `ZERON_BETA_VERSION` verbatim (trimmed, non-empty), no format check.
- `parse_version` (`crates/update/src/lib.rs:249`) takes any number of dot-separated integers, an optional
  leading `v` and an optional `-prerelease`; `+build` is rejected. The 4-part string parses as
  `[0,2,138,202611182240]`: newer than `0.2.138`, older than `0.2.139` (`version_newer`, `lib.rs:284`), and
  Stable (`Channel::of_version`, `crates/update/src/channel.rs:69`, looks only for `-beta`).
- `scripts/package-zgx-macos.sh` refuses it four ways: line 43 requires
  `^([0-9]+\.[0-9]+\.[0-9]+)(-beta\.([0-9]+))?$`; line 47 requires the core to equal the workspace version;
  line 70 applies the 3-part regex to the engine's `--version`; line 96 requires `zeron --version` to equal
  `zeron $ZGX_VERSION`. It also uses `CFBundleVersion`'s fourth slot itself (`<x.y.z>.<beta n>` or `.9999`,
  lines 120-133). `scripts/package-linux.sh:33` and `.github/workflows/zgx-build.yml:114-132` assert the same.
- The fork's scripts still stamp 4 parts (`scripts/forge-deploy-macos.sh:52`) but build `-p zeron`, and
  `scripts/selfhost-install-macos.sh:72` copies from `crates/ui/assets`, which is gone. A fork zgx package
  needs those checks loosened or its own packaging script.

### 2. How the UI talks to the engine

**Raw IPC.** `apps/zgx/Cargo.toml` depends on `zeron-proto`, `zeron-cli`, `zeron-launch`, `zeron-update` and a
few leaf crates; not `zeron-client`, not `zeron-rpc`. `src/engine/rpc.rs` is a small client:
`{id, method, params}` → `{id, ok}` or `{id, err}`; watches stream `{id, item}` until `{id, done}`. Method
names are string literals that must match `zeron_rpc::methods` (`crates/rpc/src/lib.rs`) and params are
hand-built `json!`. Nothing checks either at compile time, so a renamed or reshaped fork RPC fails at run time.

**From Rust:**

- `engine::get().call("Method", json!({…})).await` → `Result<Json, String>` (`src/engine/mod.rs:285`);
  `call_soon` (line 294) gives up after 20 s. `engine::outcome(err)` (line 480) maps errors to the words scripts
  see: `offline`, `signed_out`, `failed`.
- `engine::get().on_connect(|rpc| { let w = rpc.watch("WatchX", json!({}), |item| …); })` (`mod.rs:227`,
  `rpc.rs:540`). Keep the `Watch`; dropping it cancels.
- Keyed lists (`WatchChats`, `WatchSessions`, `WatchDevices`) go through `src/engine/lists.rs` (per-row frames).

**To Luau.** Each module has `pub fn install(cx, host: &ScriptHost)`, wired in `script_host_at`
(`src/main.rs:669-874`). Four pairs:

| Rust (`zgx_script::ScriptHost`) | Luau | Use |
|---|---|---|
| `host.shared("name", v)` → `Shared`, then `.set(v)` | `ui.shared("name", default)`, `:get()` | data and streams |
| `host.async_action("name", \|arg\| async { Ok / Err(String) })` | `ui.call("name", arg):after(ok, err)`; `err.message` is the outcome word | anything awaiting the engine |
| `host.action("name", \|arg\| …)` | `ui.invoke("name", arg)` | fire and forget |
| `host.function("name", \|arg\| Value)` | `ui.call_sync("name", arg)` | synchronous reads (`src/chat.rs:526`, `ui/ds/transcript.luau:808`) |

Each Rust module's header comment is its contract (`src/sessions.rs:1-66`), and each has a thin Luau wrapper:
`ui/account/*.luau`, `ui/screens/chat/store.luau`, `ui/screens/settings/host.luau`. The `ui.*` API is the
framework's and is not documented in this repo; the pairs above are from matching call sites. One generic
passthrough exists: `settings.engine({ method, params })`, limited to the allow-list `ENGINE_METHODS`
(`src/settings.rs:88,323`); a new engine `Get…`/`Set…` setting is one line there plus Luau.

**Example: archive a chat.**

1. Sidebar row menu "Archive" (`ui/screens/shell/sidebar.luau:1217`) → `M.archive(id)` (line 1016).
2. `sessions.archive(id)` (`ui/account/sessions.luau:190`) → `ui.call("sessions.archive", id)`.
3. `host.async_action("sessions.archive", …)` (`src/sessions.rs:855-862`) builds
   `{ op: "setChatArchived", chatId, archived: true }` → `Sessions::mutate` (line 1480) →
   `engine::get().call("Mutate", params)`.
4. Engine: `MutateParams::SetChatArchived` (`crates/engine/src/rpc.rs:874,2280`).
5. The change returns on the `WatchChats` watch (`sessions.rs:806`) → `publish()` (line 1101) → `Shared::set`.
6. `sessions.now = ui.shared("sessions", …)` and its computeds (`ui/account/sessions.luau:135-167`) update; the
   row leaves `chats` and joins `archived`.

Sending has the same shape: `ui.call("chat.send")` (`ui/screens/chat/store.luau:197`) → `src/chat.rs:1140` →
`QueueCommand` (line 3662) or, while a turn runs, `QueueMessage` (line 2873). The reply arrives on
`WatchDocMessages` (line 1428) into shared `chat.messages` and `chat.draft`.

### 3. UI structure in Luau

- **Entry.** `ui/app.luau`: design lint on, `ds.setup()`, then the shell if shared `window` is `"main"`, else
  onboarding. `ui/gallery.luau` is the component workbench. Aliases in `ui/.luaurc` (`@ds`, `@screens`,
  `@account`); screens are required as `@app/screens/…` so plugins and templates can replace a module.
- **The main window runs a copy** of `ui/` with the active template laid over it, in
  `<data>/templates/.live/` (`src/main.rs:556`, `src/plugins/live.rs`). `ui/templates/zeron-v2/` is a second
  official template; a test fails when a default file it replaces changes until v2's copy follows
  (`zeron_v2_is_in_step_with_the_default`, `src/plugins/official.rs`). Editing such a file means editing two.
- **Shell and routing.** `ui/screens/shell/init.luau` (frame, module preloading via `boundary.luau`, commands);
  `route.luau` (one `ui.router`: `/`, `/session/:id`, `/settings/:page`, `/plugin/:plugin/:page`); `page.luau`
  (the routed page and the window's one composer); `title_bar.luau`; `split.luau`, `session_tabs.luau`.
- **Sidebar.** `ui/screens/shell/sidebar.luau` (data, menus, drag, persisted options) over `ui/ds/sidebar.luau`
  and `ui/ds/session_row.luau`. Activity view: `ui/screens/shell/activity.luau`.
- **Transcript.** `ui/ds/transcript.luau` (virtualized `ui.list`) with `markdown`, `tool_detail`,
  `user_message`, `visual` in `ui/ds/`. Rust shapes the rows (`src/chat.rs`), so a new tool row starts there.
- **Composer.** `ui/ds/composer.luau` plus `composer_{layout,metrics,motion,dock}.luau`, bound in
  `ui/screens/chat/composer.luau`. Contract: `apps/zgx/docs/composer.md`.
- **Right panel.** `ui/screens/panel/` (tabs: files, terminal, browser, home; plugins add tabs).
- **Settings.** Registry in `ui/screens/shell/settings.luau` (`settings.add { id, title, icon, group, view }`).
  Pages in `ui/screens/settings/init.luau:66-90`: General, Appearance, Activity, Notifications, Voice, Files,
  Shortcuts, Appshots, Profile, Browser, Providers, Devices, Projects, Members, About (+ Cloud, Billing). Rows
  are `ds.Settings.Page/Section/Group/Row` (`ui/ds/settings.luau:86,182,227,430`). Device-local preferences are
  `ui.persist` values in `ui/screens/settings/prefs.luau`.
- **Pickers, menus, palette.** `ui/ds/model_picker.luau`, `dropdown.luau`, `select.luau`, `menu.luau`,
  `context_menu.luau`; the command palette is `ui/screens/shell/palette.luau` over `ui/ds/command_palette.luau`.
- **Shortcuts and menu bar.** `ui/screens/shell/keys.luau` (`keys.LIST`) → one `ui.command` each
  (`init.luau:334`) → the native menu bar (`src/menu_bar.rs`).
- **Theming.** Tokens only (`ui/ds/tokens.luau`, `ui/ds/themes/zeron-{dark,light}.json`); a raw colour or
  spacing in a screen fails the lint (`ui.raw(value, "why")` escapes). Rules in `apps/zgx/README.md`.
- **i18n.** `ui/locales/en.json`, `zh-Hans.json`; `ui.t("key")` in screens, `locale.t/s` in `ds/`. Add keys
  with `python3 apps/zgx/tools/i18n.py merge`; `src/i18n_tests.rs` fails on a missing key. `apps/zgx/docs/i18n.md`.

**Add a settings row** (model: "Compact mode"): a `ui.persist` in `prefs.luau:42`; the row at
`ui/screens/settings/general.luau:265` (`row("compact_mode", { label = ui.t(…), description = ui.t(…),
control = ds.Switch { value = prefs.compact_transcript } })`); its entry in the page's `search.index` list
(`general.luau:25-37`); the locale keys. An engine-kept setting calls `settings.engine` instead ("Keep
running", `general.luau:280`).

**Add a sidebar row decoration.** Core: add the field to the chat row in `src/sessions.rs`, carry it in the
mapping at `ui/screens/shell/sidebar.luau:516-531` (as `subagents` is), draw it in `ui/ds/session_row.luau`
(as `M.pr_badge`, line 287, and `M.subagents`, line 316), with a show/hide option beside
`shell_sidebar_show_pr` (`sidebar.luau:63-76`). Plugin: `zeron.place { at = ".session-title", after = Badge }`,
as `apps/zgx/plugins-builtin/github/badge.luau` does.

**Tests.**

- Luau: `ui/tests/*.test.luau` (186 files), `zgx test ui` from `apps/zgx`. A test mounts a fixture
  (`ui/shell_fixture.luau`) that stubs the host's calls in Luau, then drives it with `app:command`,
  `app:click('#settings-nav >> "Archived"')`, `app:frames(n)`, `app:has`, `app:state`
  (`ui/tests/settings_archived.test.luau`). Twenty `*in_place*` tests assert data changes without rebuilding.
- Rust: unit tests in `src/*_tests.rs` (`cargo test --bin zeron-zgx`); integration tests in
  `apps/zgx/tests/*.rs` on `zgx_script::testing::TestApp` (`tests/archived_list.rs`, `tests/reload.rs`).
- CI: `scripts/ci/test-zgx.sh rust|tests|ui` with `scripts/ci/zgx-known-failures.txt`; also `zgx lint ui`,
  `zgx check ui`, and `apps/zgx/scripts/smoke.sh` (end to end against a throwaway engine).

### 4. Plugins

A plugin is `<data>/plugins/<id>/` with `zeron-plugin.json`, `init.luau` and the SDK
(`apps/zgx/plugins-sdk/zeron.luau`). The engine verifies its signature, records what the person allowed and
snapshots it (`crates/engine/src/plugins/`); the app loads only snapshots, sandboxed to the grants its
permissions map to (`src/plugins/grants.rs`). Reference: `apps/zgx/docs/plugins.md`.

SDK surface, permission in brackets:

- UI: `zeron.place`, `zeron.slot`, `zeron.menu` put nodes before, after or instead of Zeron's elements by
  selector [`ui.add`, `ui.change`]; replace a screen module [`ui.replace`]; `zeron.tab`, `zeron.page`
  [`panel.tabs`, `pages.add`]; `zeron.open`, `open_url`, `notify`, `toast`. Stable selectors:
  `docs/plugins.md:118-131` (`#sidebar`, `.session-row`, `.session-title`, `#chat-composer`, `.message`, …).
- Data: `zeron.context/need`, `zeron.session/project/device/account`, limited by grant [`sessions.read`,
  `messages.read`, `profile.read`, `files.read`] (`src/plugins/records.rs`).
- Composer: `zeron.compose`, `compose_comment`, `draft`, `put_draft` [`compose`, `draft`].
- Programs and storage: `zeron.run` [`commands`], `zeron.db.exec/query` (own SQLite, `src/plugins/db.rs`),
  `zeron.store`, `zeron.setting` (manifest `settings`, drawn as a settings page).
- Engine side: a headless `service.luau` per device + `zeron.service` [`service`]; agent tools through Zeron's
  MCP server, `zeron.tool` [`tools`]; own MCP server [`native`]; `zeron.send`/`on_message` [`devices`].
- Agents: `zeron.usage`, `switch_account`, `pin_account`, `set_model` [`usage.read`, `accounts.*`,
  `models.*`]; `zeron.send_message`, `new_chat`, `answer` [`messages.send`]; `zeron.github.*` [`github`].

Built in (`apps/zgx/plugins-builtin/`; the app names the folder to the engine with `SetBuiltinPlugins`,
`src/plugins/mod.rs:395-400`):

- `git`: a chat's changes and history in a panel tab; stage, discard, commit, push, switch branches. Has a
  service; runs `git`.
- `github`: sessions' pull requests: a badge beside each sidebar title, the PR in a panel tab, a board page.
- `parallax-scenes`: member-card scenes behind a new chat.

Examples and a three-engine rig: `apps/zgx/plugins-dev/README.md`.

**Plugin or core?** My reading, not an upstream rule. Plugin: additive UI at an existing selector, data a
grant already exposes, per-device tooling that fits a service. It stays out of the patch stack. Core: needs a
new engine watch or RPC, changes transcript rows, composer behaviour or sidebar grouping, or must work before
sign-in. Unsure: how a fork-shipped plugin gets built-in trust (I saw only `BUILTIN_AUTHOR`,
`crates/engine/src/plugins/mod.rs:98,2667`).

### 5. Overlap with typical fork features

Verified present:

- Agents (providers), accounts, ACP registry: `src/agents.rs`, `ui/screens/settings/providers.luau`.
- Subagents: count pill on rows (`ui/ds/session_row.luau:316`), spawn chips that open one
  (`ui/ds/transcript.luau:203`), lists in the panel home (`ui/screens/panel/home.luau`).
- Side chats and forks: `sessions.fork` (`src/sessions.rs:851`), `ui/screens/chat/lanes.luau`. The lanes card
  is switched off for now (`chat_lanes_enabled`, `lanes.luau:48`).
- Devices page with rename and remove: `ui/screens/settings/devices.luau`, `src/sessions.rs:912`.
- Sleep and wake: `sessions.sleep` (`src/sessions.rs:939`), `ui/screens/shell/activity.luau`.
- Notifications and sounds: `ui/screens/settings/notifications.luau`, `chimes.luau`, `apps/zgx/sounds/`
  (three fixed wavs; no sound packs).
- Archive, unarchive, Settings → Archived: `src/sessions.rs:855`, `ui/screens/settings/archived.luau`. No
  undo for archive.
- Sidebar grouping, sorting, pins, sections, detail toggles, compact rows: `ui/screens/shell/sidebar.luau:50-91`.
- PR badges: `apps/zgx/plugins-builtin/github/badge.luau`.
- Links: open in the panel browser or outside (`prefs.open_links`, `ui/ds/links.luau`); file, skill and chat
  chips (`ui/screens/chat/link_chips.luau`, `file_links.luau`, `chat_links.luau`); hover cards
  (`ui/ds/hover_card.luau`). No URL preview cards in transcripts.
- Plan: plan mode (`src/chat.rs:3842`) and the plan tab of the composer's deck (`ui/ds/composer_dock.luau`).
- Slash commands and skills: `src/completion.rs`, `ui/screens/chat/completions.luau`, `zeron_commands.luau`.
- Queue and steer: `chat.queue` (`src/chat.rs:1196`), `SteerQueuedMessageNow`/`SendQueuedMessageNow`
  (lines 3372-3374), queue tab in `composer_dock.luau`.
- Voice: dictation only (`src/dictation.rs`, `ui/screens/settings/voice.luau`). No voice calls.
- Drafts: per-chat and new-chat composer drafts (`ui/screens/chat/shared.luau:148`). Whether this matches the
  fork's `draft-chats` I did not check.
- Density: compact sidebar rows and compact transcript (`prefs.luau:42`) only; no single density setting.

Searched `apps/zgx` and not found: MCP server settings (only MCP tool rows in `src/chat.rs`), screen share,
remote control, secure input, computer use, canvas, transcript import in the UI (`zeron import-forge` exists
only as a CLI command, `crates/cli/src/lib.rs`).

### 6. Gaps and constraints

- **The beta is production-only.** `src/auth.rs:136` ignores the environment, `manager.rs:176-179` refuses any
  other edge, and the packaging script fails a binary carrying staging's marks. The app also calls the edge
  itself with the engine's access token for profile, orgs, members and invites (`src/auth.rs:425`, URL from
  `self.endpoint.edge`), and its updater reads that edge's releases unless `ZERON_RELEASES_URL` is set. So a
  beta build attached to a self-hosted engine through `ZERON_IPC_PORT`/`ZERON_DATA_DIR` would send that
  engine's token to `edge.zeron.sh`. This is from reading the code; I did not run it. A self-hosted fork needs
  a patch to `auth.rs` first.
- **Every new engine call needs Rust**: a `host.async_action` or `host.shared` in `src/`, a Luau wrapper, a
  fixture stub. The only shortcut is `ENGINE_METHODS`.
- **Luau has no direct access** to files, processes, text selection (`read_selection`, `src/main.rs:793`),
  native menus, global hotkeys, audio or capture. Screen share, secure input and computer use each need new
  Rust, likely with new dependencies in this workspace's own `Cargo.toml` and lock.
- **Rust-made text is English only** (`apps/zgx/docs/i18n.md`); return a key and let the script translate.
- **Pinned framework.** zgx is a git dependency at rev `b8f298b6b9d1a363adf9e21655334a6e260dc4c7`
  (`apps/zgx/Cargo.toml:35`, with matching `[patch.crates-io]` entries). Building fetches it from GitHub; macOS
  also needs Zig 0.16 (`apps/zgx/README.md:25`). Known framework gaps are in `apps/zgx/zgx-asks/README.md`,
  which names an older pin than `Cargo.toml`.
- **Performance rules** (`apps/zgx/README.md` "Patterns", enforced by `zgx lint ui` and the in-place tests):
  build once and change data in place; publish per-entry changes from Rust, not whole lists; no file, network
  or process work on the UI thread; no polling; a hot reload must change nothing (`apps/zgx/tests/reload.rs`).
  A new per-chat field should follow the existing row path in `src/sessions.rs`. I did not trace the exact
  `Shared` method used for per-entry updates.
- **Upstream churn.** `ui/screens/shell/sidebar.luau`, `ui/screens/chat/composer.luau`, `src/chat.rs` (9k
  lines) and `src/sessions.rs` change often; prefer new modules, `settings.add` and plugin slots. State names
  (`ui.state`/`ui.persist`/`ui.shared`) are global strings, so prefix fork state.

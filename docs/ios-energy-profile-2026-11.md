# iOS energy / resource profile — November 2026

Third energy pass over the Zeron iOS app (the first two are in
`docs/performance-ios-energy.md`). This one was measured on Dan's phone
(iPhone19,4 "Duo", iOS 27.1, `00008160-0012229226C00036`) with a Release
build of `0cec81e6a` talking to the real self-hosted edge
(`zeron.danperks.dev`) and Dan's engines (fleet with 3 chats working during
most windows, 2 223 chats / 2 972 registry rows in the workspace).

Everything below is from Instruments Time Profiler traces exported with
`xcrun xctrace export` and summed per frame, plus a release-mode micro
benchmark of the persisted documents copied off the phone. Numbers are CPU
milliseconds sampled at 1 ms unless marked otherwise.

## Headline

The app is already cheap when nothing is happening (~1% of a core on a chat
with three agents streaming elsewhere; it suspends properly in the
background). The remaining cost is dominated by **whole-document
persistence**: every second of streaming, each warm room re-serialises its
entire Loro doc (5–7 MB for Dan's long chats) and upserts it into SQLite,
and every local or remote registry change re-serialises the whole 6 MB
registry JSON. Those two paths are 40–60% of all Rust-side CPU in every
live window and are the only sustained flash-write load. Everything else
is small, except typing, where the system keyboard (not Zeron) is ~85% of
the cost.

Server side, the phone is forced awake more often than necessary by the
engine's 15 s per-chat heartbeat (a full row + 11 HLC clocks to every phone),
1:1 presence relays, unbatched 120 ms chat2 commits, and one socket per room
(8–10 keepalives on a phone that holds a registry, 4 preloaded chat rooms and
device links).

## Scenarios measured

| Scenario | Trace | Window | Zeron CPU | Notes |
| --- | --- | --- | --- | --- |
| Cold launch → first frame | `launch1.trace` | 0.42 s | 513 ms (main 367) | `AppModel.start` 108 ms, of which `Client::new` 66 ms (`LiveBackend::open` 48 ms parsing the 6 MB registry JSON), first `refreshWorkspace` lift 30 ms |
| Launch + open chat, first 7.8 s | `launch1.trace` | 7.8 s | 1.5 s | 4 full registry saves in the first 10 s (pin reconcile, `mark_seen`, remote) |
| Idle on an open chat, fleet streaming | `chat-live1.trace` | 80 s | 783 ms (≈1.0% core) | derive 189, `refreshWorkspace` 97, 30 s clock 54, `persist_registry` 46, delivery poll 40, `springTick` 31 |
| Live use, 3 min (reading + ~70 s typing) | `chat-live1.trace` | 180 s | zeron-client 1.1 s; main ≈4 s | zeron-client: derive 517, `persist_registry` 150, tick 93, room Persister flush 89, PR watch 80, delivery poll 79 |
| Typing in the composer | `opp231549.trace` | 120 s | 15.9 s (main 13.4 s ≈ 11% core) | UIKit keyboard task queue 5.2 s, CA commits 3.5 s; Zeron code 1.3 s (`ComposerBar.textChanged` 1.08 s) |
| Typing / reading | `opp232955.trace` | 120 s | 13.8 s (main 11.7 s) | same shape |
| Backgrounded with profiler attached (Dan in X) | `opp231908.trace`, `opp232615.trace` | 120 s each | 2.7 s / 3.25 s (≈2.2–2.7% core) | zeron-client 1.5 s / 2.35 s: Persister flush 673 / 1138 ms, SQLite 410 / 651 ms, derive 321 / 445 ms, `persist_registry` 100 / 76 ms. UI timers still ticking (see F8) |
| Backgrounded, no profiler | attach attempts | — | 0 | `xctrace --attach` fails with "Cannot find process" within ~20 s of leaving the app: the process is suspended. Only `audio` is declared in `UIBackgroundModes`; no BGTasks/location |
| Scrolling a 200-turn transcript (`-lab -turns 200 -autoscroll`) | `sim-scroll.trace` (simulator, Release) | 45 s | 1.1 s incl. 0.58 s launch | ~100 ms per 5 s fling cycle; not a hotspot (matches `ScrollPerformanceTests`) |

Not measured on device (see "What couldn't be measured"): idle on the
session list, Canvas page open, return-from-background catch-up, Energy
Log / Network instruments.

### Document micro-benchmark (host, `cargo test --release`, M-series)

Real snapshots copied from the phone's `docs.sqlite3` (139 docs, 68 MB of
snapshots, 19 docs > 1 MB):

| Doc | Size | Full import | `export_snapshot` | Apply one small remote update |
| --- | --- | --- | --- | --- |
| chat `04e9bcc3` | 0.7 MB | 2 ms | 1.5–1.7 ms | 0.9–1.2 ms first, ≤0.02 ms steady |
| chat `74920176` | 5.6 MB | 4 ms | 10.8–12.4 ms | 7.6–9.2 ms first, ≤0.02 ms steady |
| chat `09239208` | 7.3 MB | 4–6 ms | 13.3–16.4 ms | 12.6–13.9 ms first, ≤0.04 ms steady |
| registry JSON | 6.07 MB | `from_bytes` 22–33 ms | `to_bytes` 23–28 ms | — |

The phone is roughly 2–3× slower than the host for this work (the device
traces show 40–80 ms per registry save). Of the registry's 6.07 MB, 3.56 MB
is per-field HLC clock strings and 1 418 of 2 223 chats are archived.

## Ranked findings

Ranking is by estimated battery impact on Dan's phone (CPU × frequency ×
I/O, with network wakeups weighted up because they keep the radio awake).
Effort: S < 1 day, M 1–3 days, L more.

### F1. Room persister writes the whole Loro doc to SQLite every second per streaming room — HIGH

- Evidence: `Persister::flush` is the single largest Rust frame in every
  live window: 673 ms and 1 138 ms per 120 s in the backgrounded traces,
  89 ms in `chat-live1` (fewer rooms streaming). Of that, `SessionDoc::export_snapshot`
  (`loro export_fast_snapshot`) is ~45% and `save_verified_snapshot_with_cursor`
  → `sqlite3_step` / `walWriteOneFrame` / `sqlite3WalCheckpoint` is ~55%.
  Each flush rewrites a 0.7–7 MB blob (`export_snapshot` alone is 11–16 ms
  on the host for the 5–7 MB docs).
- Code: `crates/client/src/live/room.rs:30` (`SAVE_INTERVAL = 1 s`),
  `:126-134` (dirty → sleep 1 s → flush), `:165-190` (`export_snapshot` +
  `save_verified_snapshot_with_cursor`), `:204-213` (every applied row marks
  dirty). Rooms stay warm for `WARM_SESSION_CAP = 6` sessions and
  `PRELOAD_CAP = 4` are opened at launch (`crates/client/src/client.rs:44-46`,
  `:1848-1862`), so off-screen chats stream and persist too.
- Why it matters: this is the only sustained flash-write load in the app
  (MB/s of WAL traffic while a fleet works) and the top CPU item. It also
  runs while the app has background runtime (PiP, voice, the 25 s send task).
- Fix: (a) lengthen the non-urgent window to 10–30 s and skip it entirely
  for rooms whose view isn't attached (flush on eviction/background already
  exists, `client.rs:1825-1835`); keep the immediate path for checkpoint and
  cursor resets. (b) Longer term, persist incremental updates
  (`export(ExportMode::updates(since))`, ~100 B per commit as measured) into
  an `updates` table and compact to a snapshot every N minutes / on background.
  Effort S for (a), M for (b). Risk: a crash loses ≤ window of rows; the
  cursor replay on join already covers that.

### F2. Registry persisted as one 6 MB JSON blob on every change — HIGH

- Evidence: `persist_registry` 150 ms / 180 s live, 46 ms / 80 s idle,
  76–100 ms / 120 s backgrounded; ~40–80 ms per save on device; 4 saves in
  the first 10 s after launch (pin reconcile at join, `mark_seen` on
  open/close, remote applies). `LiveBackend::open` spends 48 ms of the
  420 ms cold launch parsing it. `to_bytes` runs under the workspace lock
  (`crates/client/src/live/mod.rs:403-409`), so the UI's `workspaceDelta`
  lift contends with it.
- Code: `crates/doc/src/registry.rs:713-731` (`to_bytes` clones every
  authoritative row into `PersistedState` and `serde_json::to_vec`),
  `crates/client/src/live/mod.rs:49,55` (1 s local / 60 s remote debounce),
  `:416-464` (saver), `crates/sync/src/store.rs:456-467` (whole-blob upsert).
- Fix: (a) stop persisting archived chats' full rows (1 418 of 2 223) or
  move them to a cold table loaded on demand — halves the blob; (b) encode
  clocks compactly (3.56 MB of the 6.07 MB are HLC strings; a (ms, counter,
  node-index) tuple is ~12 B vs ~45 B); (c) persist per-row (one SQLite row
  per registry row, write only dirty rows) so a `mark_seen` writes 1 KB, not
  6 MB; (d) raise the local debounce to 5 s and skip the save-on-background
  when nothing is dirty. Effort M for (c), S for (a)/(d). Risk: migration of
  the on-disk format (keep `from_bytes` for the old blob).

### F3. One WebSocket per room → 8–10 keepalives, radio never idles — HIGH (network)

- Evidence (static; the Network instrument couldn't be attached, see
  below): registry WS pings every 15 s (`crates/sync/src/socket.rs:18`),
  each chat2 room WS pings every 15 s (1 open + 4 preloaded + up to 6 warm),
  preview signaling WS is always on from `live/mod.rs:270` with a 10 s ping
  (`crates/preview/src/signaling.rs:125`), and each device-room link pings
  every 10 s and is never idle-evicted (`crates/rpc/src/device_room.rs:56,648`).
  Server side has no timers; the phone drives all of it.
- Impact: ~0.7–1 outbound keepalive per second aggregated. On cellular
  this is what keeps the radio out of its low-power state; it is very likely
  the dominant network battery cost at idle, larger than the CPU items above.
- Fix: close rooms for non-attached sessions after a grace period (the join
  is cursor-based, `room.rs:596-607`, so reopening is cheap); don't dial
  signaling until a preview/terminal screen asks (`warm_direct` exists,
  `client.rs:1791`); idle-evict device links; and push ping intervals toward
  the DO's 45 s lease. Effort M. Risk: slightly longer first paint on
  screen entry for a cold room; mitigated by keeping the local doc.
  Architectural option (L): multiplex chat rooms through one socket.

### F4. Engine heartbeat fans a full session row to every phone every 15 s per running chat — HIGH (server)

- Evidence: `live_heartbeat` 15 s (`crates/engine/src/sessions.rs:4110`,
  `touch_session` `:4253`, throttled to 10 s `:2180`) → `upsert_session`
  rewrites all 11 fields (`crates/doc/src/registry.rs:1799-1813`) →
  `room.nudge()` with no debounce (`crates/engine/src/workspace_host.rs:739`,
  `crates/sync/src/registry.rs:399`) → the room broadcasts the merged row
  with all 11 HLC clocks (~1–1.3 KB) to every ready socket
  (`edge/src/registry-room.ts:612-624`). With 3 chats working: a frame
  every ~5 s to every phone, whatever it is viewing. Only `updatedAt`
  changes. On the phone each one costs `registry_changed → derive`
  (F6) and, after 60 s, a registry save (F2).
- Fix: engine 30 s heartbeat + `SESSION_STALE_MS` 90 s
  (`crates/proto/src/view.rs:41`, `edge/src/push-notify.ts:11`) — S; room
  sends field deltas (changed fields + their clocks) — M; suppress
  updatedAt-only broadcasts to sockets that haven't beaten in >45 s — S.

### F5. chat2 relays every 120 ms engine commit as its own frame, to all preloaded rooms — MEDIUM-HIGH (server)

- Evidence: engine commits streamed text every `STREAM_COMMIT_MS = 120`
  (`crates/doc/src/constants.rs:15`, `sessions.rs:4372`); each local update
  is one row (`crates/engine/src/doc_host.rs:1945-1956`); `ChatRoom` relays
  each immediately (`edge/src/chat-room.ts:472-487`). `DO_FLUSH_MS = 5000`
  only applies to the legacy `SessionRoom` phones never join. Up to ~8
  frames/s per streaming chat, delivered to the open chat and the 4
  preloaded rooms alike; every frame on the phone is a Loro import + a
  Persister dirty mark (F1).
- Fix: per-socket coalescing in `ChatRoom` (300–500 ms) using the u32-LE
  multi-frame body the `/rows` GET already emits (`chat-room.ts:188-247`);
  clients need the multi-frame WS decoder (same codec). M, low risk.
  Alternatively publish remotely at a coarser tick than the local UI — S.

### F6. `derive` rebuilds the whole workspace view on every registry change — MEDIUM

- Evidence: `view::derive` 517 ms / 180 s live, 189 ms / 80 s idle,
  321–445 ms / 120 s backgrounded — the second-largest Rust frame. It builds
  `rows: HashMap<String, Arc<SessionRow>>` over all 2 223 chats (1 418
  archived) and sorts active/archived/children each call;
  `row_inputs_unchanged` formats `relative_time_label` per chat (60 ms
  alone in `opp232615`).
- Code: `crates/client/src/workspace/view.rs:407-425`, `:644+`;
  trigger `crates/client/src/client.rs:180-207`.
- Fix: derive archived rows lazily (only when the archive screen is open);
  keep the per-chat `Arc<SessionRow>` cache keyed by (row clocks, now-bucket)
  so a heartbeat touching one session re-derives one row; compute the
  relative-time label in Swift from `lastActivityMs` instead of per derive.
  S–M, low risk.

### F7. Per-revision Swift lift + widget snapshot — MEDIUM

- Evidence: `AppModel.refreshWorkspace` 97 ms / 80 s idle, 352–429 ms /
  120 s backgrounded; dominated by `CoreClient.workspaceDelta` buffer lifting
  (`FfiConverterTypeWorkspaceDelta.read`, `SessionRow` copies) plus
  `ComposerPills.refresh`/`PillRow.set` re-laying out widgets.
  `WidgetCoordinator.sync` runs on every observe and saves + `reloadTimelines`
  whenever any front-page session's `lastActivityMs` moved (a write showed
  in every 2–3 min trace: `SessionsWidgetStore.save` 1–7 ms). The widget
  extension process stayed resident (pid 49487 for the hour), so the hidden
  cost is its re-render, not a relaunch.
- Code: `apps/ios/Zeron/App/AppModel.swift:222` (30 s clock also lifts),
  `apps/ios/Zeron/Widgets/WidgetCoordinator.swift:56-79`,
  `apps/ios/ZeronShared/SessionsWidgetSnapshot.swift:47,62-75`.
- Fix: quantise `updatedAt` to the minute (or drop it from equality) and
  rate-limit reloads to ≥60 s unless status/liveCount changed — S.
  `RunningSubagents.refresh` sets `card.agents` unconditionally and rebuilds
  every row with a 6-layer animated `StatusGlyph`
  (`apps/ios/Zeron/Session/RunningSubagents.swift:284-297`, `:90`, `:151-163`);
  `guard agents != oldValue` — S.

### F8. Timers that ignore background / foreground — MEDIUM-LOW

- Evidence: while the process has background runtime (`opp231908`,
  `opp232615`: profiler attached, Dan in X) the main thread still ran
  `WorkingIndicatorView.tick` 62–88 ms, `TranscriptListView.springTick`
  84 ms, `AppModel.refreshWorkspace` from the 30 s clock, `WidgetCoordinator.sync`;
  Rust ran `delivery` 500 ms SQLite polls (56 ms), presence beats and
  `watch_agent_pings`. With no profiler the app suspends, so today this only
  costs during PiP/voice/the 25 s send task — but all of it is wasted work.
- Code: `crates/client/src/live/delivery.rs:17-70` (`select!` with an
  unconditional 500 ms arm, 2 Hz forever — 76–79 ms / 180 s even when idle),
  `crates/client/src/client/agent_notify.rs:113-130` (1 Hz `Value` clone +
  serde parse), `crates/client/src/live/mod.rs:528-541` (presence beat not
  foreground-gated), `apps/ios/Zeron/App/AppModel.swift:222` (30 s clock
  not invalidated on background), `apps/ios/Zeron/Transcript/RowView.swift:522-528`.
- Fix: delivery loop — drop the 500 ms arm when the last scan was empty and
  rely on `delivery_wake` plus a 30–60 s safety tick; make agent pings
  event-driven off `registry_changed`; gate beat/ping on `foreground`;
  invalidate the 30 s clock in `didEnterBackground`. S, low risk.

### F9. Follow spring asks for 120 Hz for the whole streaming reply — MEDIUM-LOW (display power)

- Evidence: `springTick` is cheap in CPU (31 ms / 80 s, 60–85 ms / 120 s)
  but `preferredFrameRateRange(60…120, preferred 120)` is set while
  following and the spring never settles while tokens land, so the panel
  runs at 120 Hz for the duration of a reply. Infinite `StatusGlyph` /
  `ShimmerView` mask animations on working rows keep the display from
  dropping to its idle rate as well.
- Code: `apps/ios/Zeron/Transcript/TranscriptListView.swift:692-699`,
  `:706-725`; `apps/ios/Zeron/Design/StatusGlyph.swift:155-163`;
  `apps/ios/Zeron/Transcript/ToolViews.swift:260-290`.
- Fix: `CAFrameRateRange(minimum: 30, maximum: 60)` for the streaming
  follow (keep 120 only during user flings), snap without the spring when
  the delta is < 1 line; discrete 8 fps keyframe spinners; remove animations
  from pooled hidden rows. S–M; risk is feel of the glide.

### F10. Composer: per-keystroke work is real but system-dominated — LOW (tried, not committed)

- Evidence: typing is the most expensive thing the user does (11–13% of a
  core, `opp231549`/`opp232955`), but 85% is UIKit keyboard task queue and
  Core Animation. Zeron's share is `ComposerBar.textChanged` ≈1.1 s / 120 s,
  of which `refreshAction` rebuilds a `UIButton.Configuration` + SF Symbol
  and forces `superview?.layoutIfNeeded()` on every keystroke
  (`apps/ios/Zeron/Composer/ComposerBar.swift:637-690`).
- Tried: skipping `refreshAction` when (action, enabled, canSteer) is
  unchanged. Simulator Release A/B with a 10 Hz scripted `insertText`
  (600 chars): `refreshAction` went 691 → 0 ms, but the forced layout simply
  moved into the next CA commit (`layoutSublayersOfLayer` 881 → 1 417 /
  1 850 ms) and total main-thread time did not improve (2.9 s → 3.6 / 4.5 s,
  noisy). The dominant cost is TextKit 2 re-laying out the growing text
  view per keystroke, which happens either way. Reverted; not worth a
  change on its own. A real win would need the composer to stop
  re-measuring on every character (e.g. measure on line-count change only).

### F11. Preview signaling reconnect: fixed 3 s, no backoff, no offline park — LOW (but bad offline)

- `crates/preview/src/signaling.rs:76-81,96`; fetches a bearer each attempt
  (`auth.rs:360-389`, no failure cooldown); not wired to `wake::path_is_offline()`.
  In airplane mode / captive portal: a dial (+ possible token refresh HTTP)
  every 3 s indefinitely. Fix: exponential backoff ≥30 s, park on offline,
  and don't start it until a preview screen needs it. S.

### F12. PR-status watches: one host stream per (device, repo, branch) for every chat active in 48 h — LOW

- `crates/client/src/client.rs:243-272` → `relay.rs:322-413`; each status
  pushes `recompute_workspace()`; restarted on every `registry_changed`
  (`client.rs:202`). 80 ms / 180 s on the phone, plus host-side git
  inspection. Fix: watch only chats on screen; use `wait_backoff`. M.

## Server-side bottlenecks (summary)

1. F4 — 15 s heartbeat broadcasts the full session row (+11 clocks) per
   running chat to every phone; no server coalescing anywhere in the
   registry room. Every `set_chat_seen`, status flap and heartbeat is a
   broadcast (`edge/src/registry-room.ts:612-624`).
2. Presence beats relayed 1:1 to every peer (`registry-room.ts:707-717`,
   HTTP `/rows?beat=1` `:356-363`); N devices → N−1 wakeups per 15 s per
   phone. Coalesce into one presence map per socket per ~5 s or piggyback on
   the next `rows` frame — S.
3. F5 — chat2 relays each 120 ms commit unbatched; 4 preloaded rooms
   receive it too.
4. Canvas body edits write `preview`+`updatedAt` to the page row (first
   change immediate, then per 10 s window, `crates/engine/src/canvas_host.rs:66-69`)
   → full-row broadcast to all phones. Fixed by F4(b).
5. Push-notify is event-driven (good) but APNs goes to every registered
   phone including one foregrounded with a live socket
   (`edge/src/push-notify.ts:46-56`). Skip targets with a fresh beat — S.
6. Self-host: `restart: unless-stopped` under workerd means any container
   restart drops every socket and all phones redial; fine, but combined with
   F11 the preview signaling will hammer a down edge every 3 s.

## Bugs and nits

- `apps/ios/Zeron/Info.plist` declares `UIBackgroundModes` twice (lines 57 and 67).
- `crates/sync/src/socket.rs:35-45`: messages >16 KB are fragmented into
  4 KB frames each followed by a Ping — a 1 MB push emits 256 pings.
- `crates/client/src/live/canvas.rs:328-338`: every canvas `apply_update`
  does `export_snapshot` + SQLite write synchronously, no debounce (per
  keystroke while a Canvas is open).
- `crates/client/src/subagents.rs:237-247`: O(n²) deep compare of entries
  per streamed frame.
- `relay.rs:352-413`, `terminal.rs:317-390`, `subagents.rs:201-262`: retry
  loops with their own 5 s caps that bypass `wait_backoff` (no jitter, no
  offline park).
- `client.rs:164-166,344-346`: every connectivity or workspace revision
  calls `core.refresh()` → `recompute_composer` on all warm cores.
- `apps/ios/Zeron/Screen/ScreenInput.swift:59-70`: 60 Hz `Task.sleep(16 ms)`
  input pump for the whole share, including PiP and background; no
  `didEnterBackground` handling in `Screen/`. `ScreenShareEntry.swift:51-55`
  polls `isSignedIn` once a second.
- `apps/ios/Zeron/Session/SessionViewController.swift:815-817,631-663`:
  transcript keeps applying frames and rebuilding `RowView` widgets under a
  pushed screen (`view.window == nil`).
- `apps/ios/Zeron/Bridge/HostFollow.swift:36-60`: per-agent/per-session
  30 s retry forever while a host is offline.
- `apps/ios/Zeron/Session/CoreSessionSource.swift:405-437`: attachment
  `NSCache` has no cost limit; images decoded at native size for thumbnails;
  duplicate in-flight fetches during streaming.
- `apps/ios/Zeron/Companions/TerminalStore.swift:63-83`: three FFI reads per
  frame on main with no window gating.
- `SleepIndex.shared.onChange` is a single closure overwritten by each
  `SessionListController` (`Threads/SessionListController.swift:119`).
- `ToolViews.swift:41,70` static dictionaries keyed by row key grow forever.
- `MachineViewController` reconfigures every hosted SwiftUI cell every 2 s.
- `Design/Wallpaper.swift:287-324` regenerates a full-size mask image on
  every layout; `Design/EdgeFade.swift:61-90` gradient masks rebuilt per
  `layoutSubviews`.
- `TranscriptListView.prefetch` calls `panGestureRecognizer.velocity(in:)`
  on every layout pass including spring ticks (`:659`).
- C11 (Canvas iOS energy check, `docs/canvas-design.md:582`): static only —
  the `WKWebView` uses a non-persistent store and is released on pop
  (`CanvasPageViewController.swift:131-145`), so the WebContent process
  lives only while a page is open; the per-edit snapshot write above is
  the thing to fix before measuring.

## What couldn't be measured, and why

- Dan was using the phone throughout (LinkedIn/X, typing in Zeron), so
  controlled foreground scenarios (idle on the session list, Canvas page
  open, return-from-background catch-up, a device scroll run) were not
  possible without taking the phone over; the live traces are
  opportunistic attaches while Zeron happened to be foreground. By the end
  the phone was locked (`devicectl … launch` "succeeds" but the app stays
  suspended and `xctrace --attach` cannot find it).
- `xctrace` on this device repeatedly stalled at "Waiting for device to
  boot"; a stale on-device `DTServiceHub` has to be `devicectl device process
  terminate --kill`ed (both it and `com.apple.dt.instruments.dtsecurity`)
  before each new recording. Templates with the Network Connections or
  Thread Activity instruments never attached, so socket counts and
  keepalive bytes are from code, not the wire.
- The Energy Log / Power Profiler needs a sustained foreground session the
  phone didn't offer; the CPU-time numbers above are the proxy.
- Background runtime: with a profiler attached the process is not suspended
  (the two "backgrounded" traces), so those 2.2–2.7%-of-a-core numbers show
  what runs whenever iOS grants background time, not what happens on an
  ordinary home-swipe (which suspends the app).

## Trace files and tooling (on the profiling Mac, `/tmp/zeron-prof/`)

- `launch1.trace` (App Launch template, Release, cold start + open chat),
  `chat-live1.trace` (Time Profiler, 180 s, chat open, reading + typing),
  `opp231549.trace`, `opp232955.trace` (120 s typing), `opp231908.trace`,
  `opp232615.trace` (120 s, backgrounded with profiler attached),
  `sim-type-before.trace`, `sim-type-after.trace`, `sim-type-after2.trace`
  (F10 A/B, simulator), `sim-scroll.trace` (200-turn autoscroll, simulator).
- Exports: `<name>-tp.xml` (first `time-profile` table — the App Launch
  template emits two; summing both inflates by 6×).
- `tp.py FILE [--from S --to S] [--proc N] [--thread SUBSTR] [--inclusive]
  [--under FRAME] [--timeline FRAME --bucket S]` sums samples per frame;
  `export.sh TRACE NAME`; `rec.sh OUT SECS …` (records and kicks the stale
  `DTServiceHub`); `watch.sh PID SECS N` (opportunistic attach + screenshots).
- Phone data: `phone-db/docs.sqlite3` (+wal/shm), `registry1.json`,
  `chat-*.loro` used for the micro-benchmark.

## Suggested order of work

1. F1(a) + F8 delivery/agent-ping gating — a day, removes most Rust CPU and
   all steady flash writes at idle.
2. F4(a)/(c) + presence coalescing on the edge — a day, fewest wakeups per
   phone for the whole fleet.
3. F2(a)/(d) now, F2(c) when touching the store format.
4. F3 room/signaling lifecycle (close non-attached rooms, lazy signaling).
5. F6, F7, F9 as polish.

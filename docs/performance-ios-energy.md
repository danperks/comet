# iOS energy: foreground idle on a chat

Dan reported 2 h of foreground use of the iOS app costing 25% of an iPhone
Duo's battery. This pass (2026-11-05, base `e54bb7e16`) profiled the app in
the iPhone 17 simulator against the live self-hosted edge
(`https://zeron.danperks.dev`, 8 agents, 2 of them working, 4 devices
beating presence) while it idled on the Zeron coordinator chat, and fixed
the largest consumers. Simulator energy figures are approximate; the numbers
below are the app process's own CPU time and context switches, which is
what the phone spends battery on for a text app.

## Result

Idle on a chat screen, 3-minute windows, Debug Swift + optimized Rust core
(`mobile` profile), same chat, same fleet state:

| Build | avg CPU | ctx switches/s | CPU sampled in 150 s trace |
| --- | ---: | ---: | ---: |
| Baseline `e54bb7e16` | 6.72% | 329 | 9.71 s |
| + catalog cache, pin reconcile, saver coalesce | 3.02% | 89 | 4.54 s |
| + borrowed registry reads, 5 s clock derive | 2.08% | 60 | 2.99 s |
| + quiet presence beats skipped, pill timer gated | **1.70%** | **55** | **2.58 s** |

Quiet seconds now sit at 0.7–1.2%; the remainder is real registry traffic
from the working agents (each registry event still re-derives the workspace
and lifts the whole snapshot into Swift, see below). The Sessions list idle
baseline was 7.44% / 760 ctx switches/s before the fixes.

## What burned the CPU (baseline trace)

81% of all samples were on the Rust `zeron-client` tokio thread, 19% on the
main thread. Transcript layout, CoreText painting, Core Animation and the
network stack were all below 1% each: the chat screen itself is cheap.

| Share of samples | Where | Cause |
| ---: | --- | --- |
| 47% | `ClientInner::recompute_workspace` → `WorkspaceStore::recompute` | Full `view::derive` over every chat row on every registry event, every presence beat, and every 1 Hz tick |
| 31% | `RegistryDoc::read_chats` (inside `cached()` and `reconcile_sidebar_pins`) | Every registry event re-materialized every row twice: once for the pin reconcile, once for the state cache; `overlay_rows` cloned each row and `read_kind` cloned it again into a `Value` tree |
| 15% | `catalog::model_label` → `fallback_models` | Rebuilt the static model catalog (dozens of strings) per chat row per derive |
| 13% | `LiveBackend::persist_registry` → `RegistryDoc::to_bytes` | Every remote registry apply marked the replica dirty; the saver serialized the whole registry to JSON and wrote it within 1 s |
| 17% | `AppModel.refreshWorkspace()` (main thread), of which 11% `CoreClient.workspace()` | Each workspace revision lifts the entire `WorkspaceSnapshot` over UniFFI and rebuilds every row view-model |
| 6% | `presence_changed` → recompute | Each device's 15 s presence beat re-derived the workspace |

Swift timers checked and found cheap: `AppModel` 30 s clock, `StatusPill`
and the working row's 1 s label ticks (only while a turn runs and the view
is in a window), `SleepIndex` 30 s (only while a sleep is listed),
`SleepBanner` 1 s (only while in a window). The composer pill age timer was
the one that never stopped; it is now gated (below). No `CADisplayLink`
runs while idle: the follow spring, orb, caption and glide links all stop
when their animation settles.

## Fixes (one commit each, `Forge-Patch: ios-energy`)

1. `client: build each harness's static model catalog once` —
   `catalog::static_catalog` memoizes `fallback_models` per harness.
2. `client: coalesce registry snapshot saves after remote applies` —
   remote applies save after 10 s; local writes still save within 1 s;
   backgrounding still flushes at once.
3. `doc: read registry rows without copying every row` —
   `reconcile_sidebar_pins` checks pins with `row_exists`;
   `overlay_rows_ref` borrows rows with no pending op; `read_kind`
   deserializes from the field map with a `MapDeserializer`.
4. `client: derive the workspace from the clock every 5 s, and skip quiet
   presence beats` — `REDERIVE_TICKS = 5`; `presence_changed` re-derives
   only when a device's freshness flipped or the device set changed.
5. `iOS: run the pill age timer only while an aged pill is on screen` —
   `PillRow.syncAgeTimer`, with `testAgeTimerRunsOnlyWhileAnAgedPillIsOnScreen`.

## What remains, ranked (final trace, 2.58 s sampled in 150 s)

| Share | Where | Proposed fix |
| ---: | --- | --- |
| 27% | `CoreClient.workspace()` UniFFI lift of the full `WorkspaceSnapshot` per revision (`AppModel.refreshWorkspace`) | Expose a delta or per-section API (front page, agents, projects) and lift only what changed; or keep the snapshot in Rust and lift rows lazily by id |
| 18% | `WorkspaceStore::cached()` → `read_all` on every registry generation change | Incremental materialization: apply the batch's row ids to the cached `WorkspaceState` instead of re-reading every kind |
| 18% | `view::derive` per registry event (`single_line` 5%, `hash_row` 4%) | Derive only rows whose `Chat`/`Session` changed (keep previous `Arc<SessionRow>` by pointer equality on the inputs); `single_line` on `last_message_preview` could be done once at write time |
| 11% | `persist_registry` → `to_bytes` (whole registry JSON every save) | Persist per-row or append the applied batch; or raise the remote coalesce further and persist on background only |
| 9% | 1 Hz `tick` (connectivity, liveness, 5 s derive) | Pause the tick while no screen shows time-dependent state; derive on a computed next deadline (next minute boundary / staleness edge) instead of a fixed cadence |
| 7% | NSTimer callbacks on main (`StatusPill` / working row 1 s labels, `AppModel` 30 s clock) | Drive the working elapsed label from a single shared 1 s source, or switch to `Text(timerInterval:)`-style relative dates |
| — | `crates/mobile/src/layout/pr_marks.rs` prints `TMPPRDBG` lines to stdout on every observe | Remove the leftover debug prints (not touched here; from an earlier patch) |
| — | `SleepIndex` keeps one `WatchSleeps` stream per agent host open while the Agents home exists, even under a pushed chat | Stop the follows when the list leaves the window and restart on return |

Not measured here: streaming-heavy periods (the transcript pipeline is
incremental per entry and the trace shows it near zero at idle), voice
calls (the orb display link runs only during a call), and Live Activities.

## Pass 2 (2026-11-05, base `f75a049d2`)

Goal: make an idle registry event cost proportional to what changed, not
to the fleet. Same method, same chat, same simulator; the fleet was
quieter than in pass 1 (1 working agent, 4 devices), so the pass-1 tip
was re-measured as the baseline.

| Build | avg CPU | ctx switches/s | CPU sampled in trace |
| --- | ---: | ---: | ---: |
| Pass-1 tip `f75a049d2` | 1.32% | 42 | 2.11 s / 150 s |
| + change tracking, incremental materialize + derive, 60 s remote saves, delta lift | 0.36% | 24 | 0.40 s / 120 s |
| + Swift: chip icon cache, list reload gated, VM cache, timer tolerance | **0.31%** | **27** | — |
| Release Swift build, Demo mode (see note) | 0.04% | 6 | — |

Release note: `-dev`/`-edge` launch args are compiled out of Release
builds, so the Release app ran in Demo mode (no network, no fleet) on its
list screen: 0.04% is a floor for the Swift/UIKit side, not a like-for-
like number. A Release measurement against the live edge needs stored
credentials in the simulator's Keychain.

Streaming (the chat on screen receiving a live turn from a working agent:
tool calls landing every 5–10 s, the working label ticking), 90 s windows:

| Build | avg CPU | ctx switches/s | CPU sampled in 90 s trace |
| --- | ---: | ---: | ---: |
| After the Rust fixes | 1.32% | 164 | 0.79 s |
| + the Swift fixes | 1.24% | 189 | 0.81 s |

The two streaming windows carried different amounts of transcript
traffic (the agent was the author of this pass), so the totals are not
directly comparable; the traces are. Before the Swift fixes the main
thread spent 4% rebuilding the composer's chip row on every chrome
refresh (`BranchIcon.sized` returned a fresh raster each call, so the
branch chip never compared equal), 3% rebuilding the session list's
diffable snapshot under the pushed chat, and 9% in `CoreSessionSource
.refresh` / `SessionViewController.render` around them. After: none of
the three appears; what is left is the transcript itself (`RowView
.configure` 11%, `TranscriptListView.upgradeAsync` 11%, Core Animation
commits 15%), `AppModel.refreshWorkspace` at 15% (the delta lift plus
the Swift-side dictionary work per revision), the Rust tick at 6% and
the working label's 1 s timer at 3%. The Rust transcript layout thread
is under 1% in both windows: the streaming path is UIKit, not layout.

### Fixes (one commit each, `Forge-Patch: ios-energy`)

1. `doc: track which rows changed and refresh a materialized state from
   them` — `RegistryDoc` records the (kind, id) pairs each mutation may
   have changed (local writes, folds, applied rows, acks, coalescing;
   `all` on a state replace, reseed, load, or more than 2048 ids) and
   `refresh_state` re-reads only those into a previous `read_all` result.
   Test: a randomized two-replica sequence asserts drained changes +
   `refresh_state` equals `read_all` after every step.
2. `client: materialize and derive only the rows a registry event
   changed` — `cached()` refreshes the cached `WorkspaceState`
   incrementally; `derive` keeps a chat's previous `Arc<SessionRow>`
   when its rows are outside the change set and the inputs that live
   outside the registry (clock labels, indicators, presence, send state,
   PR) still agree; the snapshot stamps the revision each row last
   changed (`rows_changed_since`). Tests: selective derive equals full
   derive on randomized sequences; applying row deltas equals a full lift.
3. `client: coalesce remote registry saves over 60 s`.
4. `iOS: lift only the workspace rows that changed per revision` —
   `CoreClient.workspaceDelta(sinceRevision:)` returns the layout by id
   plus only the rows newer than the host's revision; `AppModel` keeps
   rows by id and fetches any missing one with `sessionRows(chatIds:)`.
5. `iOS core: remove the leftover TMPPRDBG prints from the PR watcher`.
6. `client: hand every caller the same static catalog Arc` — a pass-1
   test flaked under the full suite because two threads could each keep
   their own catalog.
7. `iOS: rasterize the branch chip icon once per size`.
8. `iOS: rebuild the session list only while it is on screen`.
9. `iOS: reuse row view-models across revisions, give the periodic
   timers tolerance`.

### What remains, ranked (idle trace after the Rust fixes, 0.40 s in 120 s)

| Share | Where | Proposed fix |
| ---: | --- | --- |
| 45% | `AppModel.refreshWorkspace` (delta lift 11%, VM rebuild 12%, Core Animation 9%) | VM rebuild is now cached (fix 9, not re-traced). The lift itself is ids + changed rows; the rest is Swift dictionary work on `SessionRow` structs in Debug. Measure in Release before going further. |
| 18% | `ClientInner::recompute_workspace` → `derive` (15%) | With a row scope the derive still rebuilds the projects, devices, front page and hashes the snapshot. Could skip the derive entirely when the scope is empty and no clock label can have flipped (next-deadline derive). |
| 15% | 1 Hz `tick` | Deadline-driven: next minute boundary / staleness edge / liveness probe instead of a fixed second. |
| 9% | `persist_registry` → `to_bytes` | Local writes (seen markers) still save within 1 s; per-row persistence would remove the whole-registry serialize. |
| — | `SleepIndex` keeps `WatchSleeps` streams open under a pushed chat | Stop the follows off-window, restart on return (not touched: a quiet stream costs nothing measurable here). |
| — | Streaming: `RowView.layoutWidgets` rasterizes vector tool icons per new `UIImageView` (3.7% of a streaming window) | Pre-rasterize `tool-*` / `fileicon-*` assets per display size, preserving each asset's rendering mode. |

Measurement notes: `xctrace record --attach` sometimes never attaches
(the trace stays at 52 KB and the process does not exit on its own);
kill it and start another. A finished trace takes 1–2 minutes to save
after the time limit. The Release simulator build needs `ARCHS=arm64
ONLY_ACTIVE_ARCH=YES` (the core is arm64-only, Release links x86_64 too).

## How to re-measure

Build the simulator core once (`CONFIGURATION=Debug scripts/ios/build-core.sh
iphonesimulator`), then in `apps/ios`:

```sh
ZERON_SKIP_CORE=1 xcodebuild -project Zeron.xcodeproj -scheme Zeron \
  -configuration Debug -destination 'platform=iOS Simulator,name=iPhone 17' \
  -derivedDataPath /tmp/zeron-energy-dd CODE_SIGN_IDENTITY=- CODE_SIGN_STYLE=Manual \
  DEVELOPMENT_TEAM= PROVISIONING_PROFILE_SPECIFIER= build
xcrun simctl boot <udid> && xcrun simctl install <udid> /tmp/zeron-energy-dd/Build/Products/Debug-iphonesimulator/Zeron.app
xcrun simctl launch <udid> com.danperks.Zeron -dev local local -edge https://zeron.danperks.dev -route chat:<chat id>
```

The first launch after an install sometimes lands on the welcome screen;
terminate and launch again. If the route lands on the list, tap the chat.

Then, with the app's pid (`ps aux | grep Zeron.app/Zeron`):

- CPU: sample `ps -o cputime= -p <pid>` at the start and end of a fixed
  window; `avg CPU = Δcputime / window`. `top -l 1 -pid <pid> -stats
  pid,csw,th` gives context switches (wakeups) and threads.
- Where it goes: `xcrun xctrace record --template 'Time Profiler' --device
  <udid> --attach <pid> --time-limit 150s --output t.trace`, then
  `xcrun xctrace export --input t.trace --xpath
  '/trace-toc/run[@number="1"]/data/table[@schema="time-profile"]'
  --output t.xml`. Rows are `<row>` with a `thread`, a `weight` (ns) and a
  `tagged-backtrace` of `frame name=` entries; later rows reference earlier
  nodes by `ref`. Sum weights per thread and per frame name (inclusive) to
  get the tables above; `rustfilt` and `xcrun swift-demangle` make the names
  readable.
- A target: under 0.5% average and under 30 context switches/s idle on a
  chat with a working fleet (pass 2 measured 0.31% / 27); close to 0%
  with a quiet fleet. Streaming a live turn: around 1.3% / 170, mostly
  UIKit drawing the transcript.

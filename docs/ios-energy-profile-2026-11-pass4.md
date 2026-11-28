# iOS energy / resource profile — pass 4 (November 2026)

Fourth energy pass over the Zeron iOS app. Passes 1–2 are in
`docs/performance-ios-energy.md`, pass 3 in
`docs/ios-energy-profile-2026-11.md`. This one starts from `ce2720fe3`,
after the pass-3 findings landed (appended room deltas, per-row registry
storage, the widget gate, the event-driven delivery loop, `ForegroundTimer`,
liveness beats, batched chat2 rows, rooms only while viewed).

## What was measured, and on what

The brief was a Release profile on Dan's phone (the Duo, iOS 27.1). That did
not happen for the foreground scenarios: the phone was in Dan's hand for the
first hour and passcode-locked for the rest of the night (see "What couldn't
be measured"). What exists:

- **Device, Release build of `ce2720fe3`**: one 20 s all-process Time
  Profiler trace with Zeron in the background. Zeron has 0 samples (the
  process is suspended, as in pass 3).
- **Simulator** (iPhone 17 Pro, iOS 26.5, Debug build, signed in against the
  real edge `zeron.danperks.dev` with Dan's fleet, 1–4 agents working):
  every before/after number below. For each scenario the app is relaunched
  on a route, left 30 s to settle, then the CPU seconds of the app and of
  its render server (`backboardd`, the simulator's own instance) are read
  over a 45–60 s window with `ps -o cputime`. Context switches are from
  `top -stats csw`.

The simulator's render server composites on the Mac's CPU, so its CPU time
is a proxy for what the phone spends in the GPU and the display. It shows
whether frames are being produced, and how many, but not what a frame costs
on the phone. Treat the percentages as relative.

## Headline

The app's own CPU is no longer the cost. Idle on any screen with the fleet
working it uses 0.2–0.7% of a core (Rust client 0.13%, main thread the
rest), and no single item in it is above 0.1%.

What dominated was the display. Every screen had at least one repeating Core
Animation running, which keeps the render server compositing at the
display's full rate for as long as it is there:

- The status pill above the composer holds a 3×3 trailer spinner. The pill
  is hidden unless a banner shows, but the spinner inside it animated
  anyway. So did the loaders of the session, subagent and terminal screens,
  which stay in the view at alpha 0 once the content has faded in. **An
  open chat with nothing happening in it had the render server at 3.25% of
  a core**, against 0.03% on a static screen (Settings).
- Every working chat shows spinners: its row in the session list, the rows
  of the running-children card, the tool spinner and the "Working…" trailer
  in the transcript, and the shimmer over the running tool group's title.
  With one working agent the session list cost 5.4% in the render server;
  with four, 10.8%.

The render server was spending 10–25 times what the app spends, on dots
3.5 points wide.

## Scenarios, before and after

Before is `be4defdb1` (the baseline plus the `-keepawake` argument), after
is `7ba8281a8`. Simulator, real edge, same chat and route for both, run back
to back. Both builds carried one extra uncommitted line that skips the
notification permission prompt (see the tooling notes).

| Scenario | Before: app / render server / ctx switches | After: app / render server / ctx switches |
| --- | --- | --- |
| Idle chat (nothing running in it), fleet working | 0.25% / 3.25% / 12 per s | 0.28% / 0.03% / 13 per s |
| Session list, one agent working | 0.22% / 5.40% / 12 per s | 0.37–0.44% / 0.85–0.92% / 54 per s |
| Session list, four agents working | 0.46% / 10.8% / 30 per s | not re-run (the fleet had gone quiet) |
| Coordinator chat, two running children in the card | 0.29% / 6.50% / 14 per s | 0.41–0.59% / 0.96–1.00% / 55–58 per s |
| Coordinator chat, four running children | 0.65–0.75% / 7.6–9.8% / 18–23 per s (three runs; a fourth read 14.8%) | not re-run |
| Working chat during a long tool call (trailer, tool spinner) | 0.30% / 6.05% / 19 per s | 0.46–0.56% / 0.87–0.90% / 55–60 per s |
| Search over the list, one agent working | — | 0.49% / 0.83% / 55 per s |
| Settings (control: nothing animates) | 0.53% / 0.03% / 19 per s | unchanged code path |

App plus render server: 3.5% → 0.3% on an idle chat, and 5.6–6.8% → 1.2–1.6%
on the screens that show a spinner. The app's share goes up by 0.15–0.3
points and its context switches from ~15 to ~55 a second on those screens,
because the app now sets 8 frames a second itself (see the fix below). On
an idle chat nothing ticks and both are unchanged.

Time Profiler on the after build, working chat, 90 s (Debug): 577 ms in
total (0.64% of a core). Main thread 409 ms: the indicator clock 153,
`AppModel.refreshWorkspace` 81, the working indicator's second hand 16.
`zeron-client` 115 ms, of which `recompute_workspace` 70.

Not re-measured in this pass: cold launch, launch + open chat, streaming a
live reply, scrolling, typing, Live Activity / widget. The pass-3 numbers
for those are the latest there are; none of the changes here touch them
except that a streaming turn's spinners and shimmer now step instead of
animate.

## Fixes

Each is one commit with `Forge-Patch: ios-energy`.

### 1. Spinners and the tool shimmer step on one low-rate clock (`055add619`)

`StatusGlyph` ran one infinite `CAKeyframeAnimation` per cell (6 or 9) and
`ShimmerView` an infinite 3.4 s mask sweep. Both are now set by
`IndicatorClock` (`apps/ios/Zeron/Design/IndicatorClock.swift`), a single
`ForegroundTimer`:

- Spinners step 8 times a second, one ring cell per frame (six frames to the
  750 ms turn). The shimmer steps 16 times a second.
- The clock runs at the rate of the fastest indicator in view. Indicators
  that are hidden, in a pooled transcript row, under a hidden or faded-out
  view, or scrolled out of the window get no frames. With clients but none
  in view it looks again 4 times a second; with no clients, or in the
  background, there is no timer.
- A frame comes from the clock's tick count, so a row rebuilt mid-stream
  carries on where the old one was. Before, the shimmer restarted its sweep
  on every rebuild.

Why a timer and not a frame-rate hint: on the simulator neither
`preferredFrameRateRange` on the animation nor discrete keyframes changed
the render server's cost (see the table below), so only the stepped version
could be verified. On the phone a hint may do as well with no app wakeups;
that comparison is in "What's left".

Variants tried on the coordinator chat with four running children
(simulator, 45 s each):

| Variant | App | Render server |
| --- | --- | --- |
| Baseline (repeating keyframe animation) | 0.68–0.75% | 9.1%, 9.8%, 14.8% |
| `preferredFrameRateRange` 15 on the animation | 1.41% | 10.6% |
| `preferredFrameRateRange` 10 | 0.55% | 12.2% |
| Discrete keyframes, 6 steps | 0.72% | 14.9% |
| Discrete keyframes + range 10 | 1.30% | 8.8% |
| Timer, 12 steps per turn (16 a second) | 1.25% | 3.9% |
| Timer, 6 steps per turn (8 a second) | 0.68% | 1.4% |

One repeating animation anywhere in the window is enough to hold the full
rate. On the working chat (baseline 7.5–8.0%), stepping the spinners while
the shimmer still animated left the render server at 5.1%, and removing the
shimmer while the spinners animated left it at 5.9%. With the spinners
stepped and the shimmer removed it was 1.1%; with both stepped, 2.6%. (These
runs had the system's notification alert over the screen, so compare them
with each other, not with the table above. The shimmer's title was scrolled
out of view at the time, which is why the clock now skips indicators
outside the window.)

This changes how the spinners look: they move in six visible steps a turn
rather than fading smoothly.

### 2. Spinners nobody can see stop asking for frames (`7ba8281a8`)

`StatusPill` now has no glyph until a banner shows, a `StatusGlyph` at
alpha 0 leaves the clock, and the clock skips indicators under a faded-out
view. This is the idle-chat row of the table: 3.25% → 0.03% in the render
server.

### Profiling aid: `-keepawake` (`be4defdb1`)

Launch argument (Release too): the screen stays on while the app is in
front, so a device recording can run unattended.

## What's left, ranked

1. **Confirm both fixes on the phone.** Nothing above was measured there.
   The check is the "Device A/B" recipe at the end: the render server's CPU
   in an all-process trace and the Power Profiler's display and GPU lanes,
   baseline against this branch, on an idle chat and on the session list
   with agents working. The same run should compare the timer against a
   `preferredFrameRateRange` hint on a keyframe animation; if the hint is
   honoured on the phone it gives the same result without the 8 wakeups a
   second.
2. **Registry trickle on the network.** Idle on the coordinator chat with
   two agents working, the app held 5–6 TCP connections to the edge (4 on
   the session list) and received 45–75 KB a minute, almost all on one
   connection, as the fleet's rows changed (`lsof -i` and `nettop` on the
   simulator's app process). The CPU cost is small
   (`recompute_workspace` 70 ms in 90 s) but on cellular a steady trickle
   keeps the radio up. Coalescing row pushes on the edge for a foreground
   phone (a second or two) is the lever; it needs a protocol change behind
   caps.
3. **Other repeating animations**, all on short-lived surfaces:
   `SessionDeck` (the "Working" dot pulse and the `.repeating` symbol
   effects on live actions), the model picker's loading skeleton pulse,
   `UIActivityIndicatorView`s, the terminal cursor blink (already rests
   after idle). Each holds the full rate while its surface is up.
4. **`ScreenShareEntry.refresh`** runs on every workspace revision and
   reinstalls the session's navigation items each time
   (`ScreenShareEntry.swift:299-311`). 5 ms in 90 s of CPU, but it is a
   commit to the render server per fleet change on every open chat.
5. **Streaming, typing, scrolling** were not re-profiled. Pass 3's F10
   (composer work per keystroke) is still open, as are F11 (preview
   signaling backoff), F12 (PR-status watches for every chat active in
   48 h) and the nits list there.
6. **The Rust client's 1 Hz tick** (`client.rs:741`) while foregrounded:
   presence, liveness, connectivity and room reconcile once a second. Not
   visible in the 90 s trace beyond a few ms.

## What couldn't be measured, and why

- **Foreground scenarios on the phone.** Two requests to take the phone
  over were answered "go", but screenshots showed it in use both times
  (Facebook, X, switching between Zeron chats), and Zeron was launched onto
  it twice while it was. From 00:37 it was locked with the screen off
  (`devicectl device info lockState` → `passcodeRequired: true`) and stayed
  that way; a locked phone cannot bring an app to the front.
- **`xctrace` against the phone under load.** About 30 consecutive
  recordings failed with "Timed out waiting for device to boot" while the
  Mac's load average was 50–135 (other agents building); three started. The
  likely cause, not confirmed, is that `xctrace` gives up after about 33 s
  and a loaded Mac does not reach the phone in that time; there is no flag
  to extend it. `xctrace list devices` lists the phone under "Devices
  Offline" even when recordings work, so that is not a signal. `--attach` by pid or name
  failed with "Cannot find process" even with Zeron in front;
  `--all-processes` works and also gives the render server.
- **Power Profiler, Animation Hitches, Network templates**: no foreground
  window to run them in.
- **The one long recording that started** (300 s from 00:34, the phone in
  X and then locked) saved a 2 MB trace whose `time-profile` table is
  empty. Cause not established.

## How to re-measure

Tooling notes that cost time this pass:

- `devicectl device process launch` needs `--` before the bundle id when
  app arguments follow: `… launch --device <udid> --terminate-existing --
  com.danperks.Zeron -keepawake -route chat:<id>`.
- The Duo has two displays (`devicectl device info displays`): the outer
  `987-654-321` and the inner `123-456-789`. A screenshot has to name the
  lit one (`devicectl device capture screenshot --display-unique-id …`).
- Do not `--kill` the on-device `DTServiceHub` between recordings: the next
  one starts and then reports "Device got disconnected". A plain terminate
  is enough.
- A 20 s all-process trace takes about 3.5 minutes to save.
- On the simulator, a `-dev` sign-in shows onboarding over the list unless
  `defaults write com.danperks.Zeron onboarded:local -bool true` is set
  (`xcrun simctl spawn <udid> defaults write …`). An agent's notification
  raises the system permission alert, which dims the screen and stays up
  across relaunches; restart SpringBoard to drop it.
- `xcodebuild test` on a simulator often fails the first run after a build
  with "The test runner hung before establishing connection"; the second
  run passes.

### Simulator before/after

Build as in `docs/performance-ios-energy.md` ("How to re-measure"), launch
with `-dev local local -edge https://zeron.danperks.dev -route <route>`,
wait 30 s, then over a 60 s window:

```sh
app=$(xcrun simctl spawn $UDID launchctl list | awk '/UIKitApplication:com.danperks.Zeron/ {print $1}')
bb=$(xcrun simctl spawn $UDID launchctl list | awk '$3=="com.apple.backboardd" {print $1}')
ps -o cputime= -p $app; ps -o cputime= -p $bb   # at the start and the end
```

Routes used: `list` (any unknown route leaves the session list up),
`chat:<id>` for an idle chat, the coordinator's chat and a working chat.

### Device A/B (not yet run)

With the phone unlocked, on Wi-Fi and left alone, for the baseline Release
build and then this branch's:

```sh
xcrun devicectl device process launch --device $DUO --terminate-existing -- \
  com.danperks.Zeron -keepawake -route chat:<idle chat id>
xcrun xctrace record --template 'Time Profiler' --device $DUO --all-processes \
  --time-limit 60s --output idle.trace
xcrun xctrace export --input idle.trace --output idle-tp.xml \
  --xpath '(/trace-toc/run[@number="1"]/data/table[@schema="time-profile"])[1]'
```

Sum the samples of `backboardd` and of `Zeron`. Repeat with `--template
'Power Profiler'` for the display and GPU lanes, and on the session list
with agents working. Expected if the simulator result carries over:
`backboardd` near zero on the idle chat, and a fraction of the baseline
where a spinner shows.

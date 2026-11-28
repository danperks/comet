# Screen share

View (and, on macOS hosts, control) the screen of the machine a chat runs on,
from the desktop app's right pane or the iOS viewer.

## Opt-in

Every device starts with sharing **off**. While it is off the host refuses
`StartScreenShare`, `StartScreenPreview` and `CaptureScreenFrame` with
"screen sharing is off on this device…", and injects no viewer input. Turning it
off ends any live session.

The switch is Settings → Devices → This device → "Allow screen sharing from my other
devices" (`GetScreenShareSettings` / `SetScreenShareSettings`). It is stored
per device in `{data_dir}/screen-share.json`, never in a synced doc. The setter
is not relay-forwardable, and the host relay refuses it, so another device can
read the setting but never turn it on.

## Transport

Signalling is ordinary ControlRpc over the DeviceRoom relay (`targetDeviceId`
forwarding): capability, displays, start/stop, SDP/ICE and stills. Video never
touches the edge. The host answers `Start*` with an SDP listing its candidates
(loopback, LAN interfaces, CGNAT/Tailscale addresses, and a STUN
server-reflexive address), and the viewer dials them directly:

- **QUIC** (preferred): TLS 1.3 with a per-run self-signed certificate whose
  SHA-256 is pinned in the SDP. Video, input and feedback ride datagrams; control
  rides one reliable stream.
- **TCP fallback** (plaintext): only between loopback and private addresses
  (10/8, 172.16/12, 192.168/16, 100.64/10, fc00::/7, fe80::/10). Both ends
  enforce it: the viewer never dials a public candidate and the host drops public
  peers.

### NAT limitation (v1)

The dial is direct and one-way: there is no hole punching and no relay. It works
on the same LAN, over a VPN/Tailscale, or when the host's port is reachable; it
fails across most home and carrier NATs. The likely fix is moving the transport
onto an unreliable WebRTC data channel (full ICE), which `zeron-preview` already
links.

## A display of its own

A share either mirrors one of the host's monitors or gets a display made for it.
The viewer asks for the second by sending the size of its view with the start:

```json
StartScreenShare { "viewport": { "width": 402, "height": 781 } }
```

`viewport` is the view the picture will fill, in the viewer's own points. The
iOS viewer sends its whole view, edge to edge, not the safe area: that is
off-centre on an iPhone Duo, and a picture fitted to it sat in a corner. The
host makes a virtual display to fit it, shares that, and says so in the reply
(`virtualDisplay: { width, height, scale }`). When the view changes shape (a
rotation, a fold, split view) the viewer sends `ResizeScreenDisplay { sessionId,
viewport }`; the session, its token and its connections carry on, and the
picture resumes on the new display about a second later.

On macOS the new display is an extra, empty desktop beside the host's monitors;
on a headless Mac it is the only one, and everything is on it.

### Size rule

`VirtualDisplaySpec::for_view` in `crates/capture/src/virtual_display.rs`:

1. Keep the view's aspect ratio, so the picture fills the view.
2. Give the desktop **1.25 points per view point**. A phone is held closer than
   a laptop, so this reads about like a MacBook: 13 pt system text is ~10 pt on
   the glass.
3. Raise that until the desktop is at least **640 points on its short side and
   960 on its long side**. Below that macOS apps stop laying out sensibly, so a
   small view gets a denser desktop rather than a smaller one, and the viewer
   pinches to read.
4. Lower it again if the long side would pass 2048 points.
5. Round both sides to even numbers, and always render at **2x**, so text stays
   sharp when the viewer shows the desktop smaller than life.

| View (points) | Desktop (points) | Pixels |
| --- | --- | --- |
| 402 × 781 (phone, upright) | 640 × 1244 | 1280 × 2488 |
| 750 × 381 (phone, sideways) | 1260 × 640 | 2520 × 1280 |
| 820 × 1180 (tablet) | 1026 × 1476 | 2052 × 2952 |

The stream is still capped at 4096 × 2304, so the tallest desktops are encoded
a little under their native size.

Rounding the display to even points and each stream tier to even pixels leaves
the picture a few tenths of a percent off the view's shape. The iOS viewer
stretches a picture within 1% of its view to cover it
(`ScreenPictureLayout.pictureSize`); anything further off, such as the last
display's picture while a rotation's new one is made, is fitted and centred.

A desktop window sets `"desktop": true` in its `viewport`
(`VirtualDisplaySpec::for_desktop_view`): it sits at desk distance, so the
display is **one point per view point**, the window's own size, with the same
floor, ceiling, rounding and 2x. The desktop Remote control window sends its
stage size this way and resizes the display 350 ms after the window settles.
An older host ignores the flag and applies the 1.25 rule.

### Lifetime

The display belongs to the session worker and is removed when the session ends,
however it ends: Stop, the opt-in turned off, nobody watching for 10 s, a
capture error, engine shutdown. If the engine process dies, the window server
removes the display with it. Nothing persists that could leak one.

A resize is a new display, not a changed one: macOS will not change the mode of
a virtual display that is rendering at 2x. So the display id changes, and any
windows on it are moved by macOS as if a monitor had been unplugged.

### Mirror, fitted

A third mode gives the viewer the host's real desktop (its windows, menu bar
and Dock) in the viewer's shape. The viewer asks for a display as above and
adds `fitPhysical`:

```json
StartScreenShare { "displayId": 3, "viewport": { "width": 402, "height": 781 }, "fitPhysical": true }
```

The host makes the display by the same size rule, then has the monitor
`displayId` names (else the main one; other monitors are left alone) mirror
it, with the public `CGConfigureDisplayMirrorOfDisplay` for the login session
only. The made display becomes the main display, so everything moves onto it,
and the monitor shows it letterboxed while the share runs. The reply has
`fittedMirror: true` beside `virtualDisplay`. A resize reverts the monitor,
replaces the display, and points the monitor at the new one. However the share
ends, the monitor is reverted before the display is removed.

The mirror is configured by a short-lived `osascript` (JXA calling the same
functions), not by the engine. When the process that owns a virtual display
configures a mirror of it, macOS 26 keeps that display after it is released,
until the process exits, and no new one comes online meanwhile.

If the engine dies mid-share, its display goes with it and macOS puts the
monitor back in its own mode within half a second (checked with SIGKILL), so
nothing has to be restored at the next start.

`ListDisplays` answers `fittedMirror: true` when the host can do this: it can
make displays and has a monitor. Viewers offer the mode only then. A remembered
"Mirror, fitted" on a host that no longer says so asks again.

### Compatibility

- `ListDisplays` answers `virtualDisplays: true` when the host can do this
  (macOS with the Screen Recording grant; a monitor is not needed). Hosts on
  other platforms answer false and older hosts omit it; either way the viewer
  mirrors.
- An older host ignores `viewport`, mirrors, and replies without
  `virtualDisplay`, which is how a viewer tells what it got.
- A second `StartScreenShare` joins the running share whatever it asks for. If
  that share is on its own display, a `viewport` resizes it.
- Displays a host made itself are listed with `isVirtual: true`, so a viewer
  deciding whether the host has a screen to mirror does not count them.

## Wire compatibility

Method names (`StartScreenShare`, …), the SDP dialect (`s=comet-screen`,
`TCP/COMET`, `a=comet-quic`, `a=comet-cert-sha256`), the QUIC ALPN
`comet-screen` and the `COMETSCR` handshake magic are shared with the iOS viewer
and keep their original spelling.

## Permissions

Capture needs macOS Screen Recording; control needs Accessibility. Both grants
are tied to the binary's code signature, so unsigned dev rebuilds re-prompt.
Test binaries have neither, so the capture tests in `crates/engine/tests/it/screen.rs`
are ignored on macOS and the viewer path is tested against a fake host.

Two ignored tests make real virtual displays, for a machine where the terminal
has the grant:

```sh
cargo test -p zeron-capture virtual_display -- --ignored --nocapture
cargo test -p zeron-engine --test it virtual_screen -- --ignored --nocapture
```

Three more take over the machine's main monitor for a few seconds, and always
put it back, including after killing the process that mirrored it:

```sh
cargo test -p zeron-capture fitted_mirror -- --ignored --nocapture --test-threads=1
cargo test -p zeron-engine --test it fitted_mirror -- --ignored --nocapture
```

//! The Screen surface: the display of the machine hosting the chat, as a
//! right-pane tab (the old desktop's shell/screen_surface.rs).
//!
//! Opening the tab grabs ONE still (`CaptureScreenFrame`; the host stops its
//! own capture before replying), and live video starts only when the user
//! asks for it. Nothing runs while the tab is not the visible surface:
//! switching tab, closing the pane, switching chat and navigating away all
//! close the surface, which cancels an in-flight grab and stops any live
//! encode. Coming back is a fresh still.
//!
//! This is the lifecycle and the grab; mod.rs holds a surface per tab and
//! live.rs the stream.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::Value as Json;
use zeron_proto::screen::{SHARING_OFF_MARKER, ScreenCapability, ScreenPermission, hide_screen_ui};

use super::conn::Conn;
use super::decode::{Codec, Decoder, Picture};
use super::live::{Note, target_params};

/// The pane paints before a grab starts, so clicking through the tab strip
/// never reaches a capture API at all.
pub const SETTLE: Duration = Duration::from_millis(250);
/// Frame deadline. The host has its own shorter one; this covers a relay hop
/// that stalls without failing.
pub const GRAB_TIMEOUT: Duration = Duration::from_secs(12);

/// What the Screen surface is showing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SurfaceShot {
    /// Not the visible surface: nothing has been asked of the host.
    #[default]
    Idle,
    /// One frame requested; nothing to paint yet.
    Grabbing,
    /// A still from the last time the tab opened.
    Still,
    /// Live encode, started by the user.
    Streaming,
    /// Honest one-liner (opt-in off, permission, offline host, timeout).
    /// Never a picture.
    Unavailable(Note),
}

/// The still/live lifecycle. Deliberately dumb: the grab talks to it through
/// [`Self::on_open`] / [`Self::apply_still`] / [`Self::fail`], so open, click
/// and leave are testable without a window.
#[derive(Debug, Default)]
pub struct ScreenSurfaceState {
    /// The surface is on screen.
    pub open: bool,
    pub phase: SurfaceShot,
    /// A still is held (the picture itself is the interface's surface).
    pub still: bool,
    /// Bumped on every open and close; a frame that arrives for an older epoch
    /// belongs to a visit the user already left, and is dropped.
    pub epoch: u64,
    /// Frame grabs armed since the surface was created. One per visit.
    pub grabs: u32,
}

/// What leaving the surface asks its owner to stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaveAction {
    /// Nothing was running: an unopened surface, or a still.
    None,
    /// A live encode on the host must be stopped.
    StopLive,
}

/// What a click on the live toggle asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveAction {
    None,
    Start,
    Stop,
}

impl ScreenSurfaceState {
    /// The surface became visible. Returns the epoch of the grab to run, or
    /// `None` when it was already open: a second ask must not re-grab.
    pub fn on_open(&mut self) -> Option<u64> {
        if self.open {
            return None;
        }
        self.open = true;
        self.epoch = self.epoch.wrapping_add(1);
        self.phase = SurfaceShot::Grabbing;
        self.still = false;
        self.grabs = self.grabs.saturating_add(1);
        Some(self.epoch)
    }

    /// The surface went away. An in-flight grab is cancelled by the epoch
    /// bump; a live encode has to be stopped explicitly.
    pub fn on_close(&mut self) -> LeaveAction {
        if !self.open {
            return LeaveAction::None;
        }
        self.open = false;
        self.epoch = self.epoch.wrapping_add(1);
        let streaming = self.phase == SurfaceShot::Streaming;
        self.phase = SurfaceShot::Idle;
        self.still = false;
        if streaming { LeaveAction::StopLive } else { LeaveAction::None }
    }

    /// A still landed. Ignored when the visit it was grabbed for is over.
    pub fn apply_still(&mut self, epoch: u64) -> bool {
        if !self.open || epoch != self.epoch {
            return false;
        }
        self.still = true;
        self.phase = SurfaceShot::Still;
        true
    }

    /// No frame: show one honest line instead. Never a picture.
    pub fn fail(&mut self, epoch: u64, note: Note) -> bool {
        if !self.open || epoch != self.epoch {
            return false;
        }
        self.still = false;
        self.phase = SurfaceShot::Unavailable(note);
        true
    }

    /// The user asked for (or asked to stop) live video.
    pub fn toggle_live(&mut self) -> LiveAction {
        match self.phase {
            SurfaceShot::Streaming => {
                self.phase = SurfaceShot::Still;
                LiveAction::Stop
            }
            SurfaceShot::Still => {
                self.phase = SurfaceShot::Streaming;
                LiveAction::Start
            }
            _ => LiveAction::None,
        }
    }

    /// The host ended the stream on its own (sharing turned off, capture
    /// died). Back to the still the stream started from.
    pub fn stream_ended(&mut self) {
        if self.phase == SurfaceShot::Streaming {
            self.phase = if self.still { SurfaceShot::Still } else { SurfaceShot::Unavailable(Note::Code("stream_ended")) };
        }
    }
}

/// A host is worth grabbing from only once it has answered with a display it
/// can actually share. `None` is "has not answered".
pub fn screen_host_shareable(cap: Option<&ScreenCapability>) -> bool {
    cap.is_some_and(|cap| cap.can_share && !hide_screen_ui(cap))
}

/// Why a host that answered has nothing to grab.
pub fn capability_note(cap: &ScreenCapability) -> Note {
    Note::Code(if cap.permission == ScreenPermission::Denied { "permission_host" } else { "no_display" })
}

/// One line the user can act on: never the raw RPC envelope.
pub fn shot_note(err: &str) -> Note {
    let lower = err.to_ascii_lowercase();
    Note::Code(if lower.contains(SHARING_OFF_MARKER) {
        "sharing_off"
    } else if lower.contains("unknown method") {
        "outdated"
    } else if lower.contains("permission") {
        "permission"
    } else if lower.contains("timed out") {
        "timed_out"
    } else {
        "unavailable"
    })
}

/// Decode a standalone still (`CaptureScreenFrame`) with a throwaway decoder:
/// the parameter sets travel with the frame, so it stands alone.
pub fn decode_screen_frame(value: &Json) -> Option<Picture> {
    let sets: Vec<Vec<u8>> = value["parameterSets"]
        .as_array()?
        .iter()
        .filter_map(|set| BASE64.decode(set.as_str()?).ok())
        .collect();
    let mut decoder = Decoder::default();
    decoder.configure(Codec::named(value["codec"].as_str().unwrap_or("h264")), &sets).ok()?;
    decoder.decode(&BASE64.decode(value["data"].as_str()?).ok()?)
}

/// Capability, then one `CaptureScreenFrame`, decoded: the grab, start to
/// end, on the thread that calls it (never the interface's). `left` set
/// (the visit is over) before the pane has settled asks the host nothing.
pub fn grab(port: u16, data_dir: &Path, device: Option<&str>, left: &AtomicBool) -> Result<Picture, Note> {
    std::thread::sleep(SETTLE);
    if left.load(Ordering::Acquire) {
        return Err(Note::Code("unavailable"));
    }
    let mut conn = Conn::dial(port, data_dir).map_err(|error| shot_note(&error))?;
    let params = Json::Object(target_params(device));
    let cap = conn.call("GetScreenCapability", params.clone(), GRAB_TIMEOUT).map_err(|error| shot_note(&error))?;
    if let Ok(cap) = serde_json::from_value::<ScreenCapability>(cap)
        && !screen_host_shareable(Some(&cap))
    {
        return Err(capability_note(&cap));
    }
    if left.load(Ordering::Acquire) {
        return Err(Note::Code("unavailable"));
    }
    let frame = conn.call("CaptureScreenFrame", params, GRAB_TIMEOUT).map_err(|error| shot_note(&error))?;
    decode_screen_frame(&frame).ok_or(Note::Code("unavailable"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn startup_asks_nothing() {
        let shot = ScreenSurfaceState::default();
        assert_eq!(shot.phase, SurfaceShot::Idle);
        assert!(!shot.open);
        assert_eq!(shot.grabs, 0, "nothing is captured before the tab opens");
        assert!(!shot.still);
    }

    #[test]
    fn opening_arms_one_grab_and_never_a_stream() {
        let mut shot = ScreenSurfaceState::default();
        let epoch = shot.on_open().expect("first open arms a grab");
        assert_eq!(shot.grabs, 1);
        assert_eq!(shot.phase, SurfaceShot::Grabbing);
        // Every later ask sees it already open: no second grab, and nothing
        // has started streaming.
        for _ in 0..5 {
            assert_eq!(shot.on_open(), None);
        }
        assert_eq!(shot.grabs, 1);
        assert_ne!(shot.phase, SurfaceShot::Streaming);
        assert!(shot.apply_still(epoch));
        assert_eq!(shot.phase, SurfaceShot::Still);
        assert_eq!(shot.grabs, 1);
    }

    #[test]
    fn going_live_needs_a_click_and_leaving_stops_it() {
        let mut shot = ScreenSurfaceState::default();
        let epoch = shot.on_open().expect("open");
        // A still cannot be toggled into video before it exists.
        assert_eq!(shot.toggle_live(), LiveAction::None);
        shot.apply_still(epoch);
        assert_eq!(shot.toggle_live(), LiveAction::Start);
        assert_eq!(shot.phase, SurfaceShot::Streaming);
        // Clicking again drops back to the still.
        assert_eq!(shot.toggle_live(), LiveAction::Stop);
        assert_eq!(shot.phase, SurfaceShot::Still);
        // Leaving mid-stream stops the encode.
        assert_eq!(shot.toggle_live(), LiveAction::Start);
        assert_eq!(shot.on_close(), LeaveAction::StopLive);
        assert_eq!(shot.phase, SurfaceShot::Idle);
        assert!(!shot.still);
        assert!(!shot.open);
    }

    #[test]
    fn leaving_a_still_stops_nothing() {
        let mut shot = ScreenSurfaceState::default();
        let epoch = shot.on_open().expect("open");
        shot.apply_still(epoch);
        assert_eq!(shot.on_close(), LeaveAction::None, "a still has no encode");
        assert_eq!(shot.on_close(), LeaveAction::None, "closing twice no-ops");
    }

    #[test]
    fn a_frame_for_a_visit_the_user_left_is_dropped() {
        let mut shot = ScreenSurfaceState::default();
        let stale = shot.on_open().expect("open");
        shot.on_close();
        assert!(!shot.apply_still(stale));
        assert!(!shot.still);
        // Re-entry is a genuine refresh: new epoch, new grab, still no stream.
        let fresh = shot.on_open().expect("re-open");
        assert_ne!(fresh, stale);
        assert_eq!(shot.grabs, 2);
        assert_eq!(shot.phase, SurfaceShot::Grabbing);
        assert!(!shot.apply_still(stale));
        assert!(shot.apply_still(fresh));
    }

    #[test]
    fn a_stream_the_host_ends_falls_back_to_the_still() {
        let mut shot = ScreenSurfaceState::default();
        let epoch = shot.on_open().expect("open");
        shot.apply_still(epoch);
        assert_eq!(shot.toggle_live(), LiveAction::Start);
        shot.stream_ended();
        assert_eq!(shot.phase, SurfaceShot::Still);
        assert!(shot.still);
        // Nothing to end when not streaming.
        shot.stream_ended();
        assert_eq!(shot.phase, SurfaceShot::Still);
    }

    #[test]
    fn a_failed_grab_shows_a_line_never_a_picture() {
        let mut shot = ScreenSurfaceState::default();
        let epoch = shot.on_open().expect("open");
        assert!(shot.fail(epoch, Note::Code("permission")));
        assert_eq!(shot.phase, SurfaceShot::Unavailable(Note::Code("permission")));
        assert!(!shot.still);
        assert_eq!(shot.toggle_live(), LiveAction::None, "nothing to stream");
    }

    #[test]
    fn only_a_host_with_a_display_is_grabbed() {
        assert!(screen_host_shareable(Some(&ScreenCapability::granted(1))));
        // Headless: capture backend, zero displays.
        assert!(!screen_host_shareable(Some(&ScreenCapability::granted(0))));
        assert!(!screen_host_shareable(Some(&ScreenCapability::unsupported())));
        assert!(!screen_host_shareable(Some(&ScreenCapability::denied())));
        assert!(!screen_host_shareable(None));
        // Legacy host: canShare with no displayCount still counts.
        assert!(screen_host_shareable(Some(&ScreenCapability {
            supported: true,
            permission: ScreenPermission::Granted,
            display_count: 0,
            can_share: true,
        })));
        // "Allow Screen Recording on this host" and "This host has no
        // display to share" (ui/locales, screen.note).
        assert_eq!(capability_note(&ScreenCapability::denied()), Note::Code("permission_host"));
        assert_eq!(capability_note(&ScreenCapability::unsupported()), Note::Code("no_display"));
    }

    /// The lines are the interface's (ui/locales, `screen.note.<code>`;
    /// ui/tests/screen_tab.test.luau reads them as words): here, which line
    /// each failure gets.
    #[test]
    fn notes_stay_short_and_honest() {
        assert_eq!(shot_note("screen-recording permission is denied"), Note::Code("permission"));
        assert_eq!(shot_note("CaptureScreenFrame timed out"), Note::Code("timed_out"));
        assert_eq!(shot_note("relay closed"), Note::Code("unavailable"));
        assert_eq!(shot_note("unknown method: GetScreenCapability"), Note::Code("outdated"));
        let off = format!("failed: {}", zeron_proto::screen::SHARING_OFF_ERROR);
        assert_eq!(shot_note(&off), Note::Code("sharing_off"));
    }

    /// A still stands alone: its parameter sets travel with it.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_still_decodes_on_its_own() {
        let bytes = include_bytes!("fixtures/a.h264");
        let (mut sets, mut frame) = (Vec::new(), Vec::new());
        for unit in super::super::decode::units(bytes) {
            match unit[0] & 0x1F {
                7 | 8 => sets.push(BASE64.encode(unit)),
                kind => {
                    frame.extend_from_slice(&[0, 0, 0, 1]);
                    frame.extend_from_slice(unit);
                    if kind == 5 {
                        break;
                    }
                }
            }
        }
        let still = json!({
            "codec": "h264", "width": 64, "height": 48, "ptsMicros": 0, "keyframe": true,
            "data": BASE64.encode(&frame), "parameterSets": sets,
        });
        assert_eq!(decode_screen_frame(&still).expect("a picture").size(), (64, 48));
        // Without its parameter sets, or its data, there is no picture.
        let mut bare = still.clone();
        bare["parameterSets"] = json!([]);
        assert!(decode_screen_frame(&bare).is_none());
        let mut empty = still;
        empty["data"] = json!("");
        assert!(decode_screen_frame(&empty).is_none());
    }
}

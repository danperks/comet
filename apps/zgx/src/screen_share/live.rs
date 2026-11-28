//! One live share of a host's screen (the old desktop's
//! shell/screen_live.rs): started through this computer's engine, which
//! dials the host peer-to-peer and hands over its frames, decoded here off
//! the interface's thread.
//!
//! A share is one thread ([`Live::start`]) with a connection of its own to
//! the engine (conn.rs). It starts the share on the host (`StartScreenShare`,
//! forwarded by `targetDeviceId`), has the engine connect to it
//! (`ConnectScreen`), watches the view (`WatchScreen`), decodes what comes
//! and tells the interface's thread each change as a whole [`Report`], the
//! newest picture in it. Pointer and key events go the other way
//! (`SendScreenInput`), and what the decoder saw (`ScreenViewFeedback`): a
//! keyframe asked for after a gap, frames that made no picture.
//!
//! Letting go of the [`Live`] ends it: the view is disconnected and the
//! share stopped on the host, which also removes a display the host made
//! for it. [`settle`] waits for that as the app quits, so no share outlives
//! the window that showed it.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Map, Value as Json, json};
use zeron_proto::screen::{SHARING_OFF_MARKER, ScreenInput, ScreenStart, ScreenViewport, ScreenVirtualDisplay};

use super::conn::Conn;
use super::decode::{Codec, Decoder, Picture};

/// How long a live view may take to reach the host before it counts as failed.
pub const VIEW_READY_TIMEOUT: Duration = Duration::from_secs(6);
/// How long the host may take to start a share (a relay hop each way, and a
/// display made for it).
const START_TIMEOUT: Duration = Duration::from_secs(20);
/// How long the engine may take to dial the host.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
/// How long any other call may take.
const CALL_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the worker waits for a frame before it looks for input to send.
const TICK: Duration = Duration::from_millis(4);
/// The least time between two asks for a keyframe.
const KEYFRAME_EVERY: Duration = Duration::from_millis(250);
/// How often what the decoder dropped is told.
const FEEDBACK_EVERY: Duration = Duration::from_secs(1);

/// What a view says where it has no picture: a line the interface has words
/// for (ui/locales, `screen.note.<code>`), or a transport's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Note {
    Code(&'static str),
    Words(String),
}

/// A live view's failure: the transport's own words, except the opt-in.
pub fn live_note(error: &str) -> Note {
    if error.to_ascii_lowercase().contains(SHARING_OFF_MARKER) { Note::Code("sharing_off") } else { Note::Words(error.to_string()) }
}

/// What a share is asked to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareTarget {
    /// Whatever the host shares by default, joining a share already running
    /// whatever it shows. The chat's Screen tab.
    Default,
    /// One of the host's monitors, by display id.
    Monitor(u32),
    /// A display the host makes to fit this view.
    NewDisplay(ScreenViewport),
    /// A display the host makes to fit this view, which the monitor named
    /// (else its main one) mirrors: the host's own desktop, in this shape.
    FittedMirror(ScreenViewport, Option<u32>),
}

impl ShareTarget {
    /// `StartScreenShare` params on top of the device target.
    pub fn start_params(self, mut params: Map<String, Json>) -> Map<String, Json> {
        match self {
            Self::Default => {}
            Self::Monitor(id) => {
                params.insert("displayId".into(), id.into());
            }
            Self::NewDisplay(viewport) => {
                params.insert("viewport".into(), serde_json::to_value(viewport).unwrap_or_default());
            }
            Self::FittedMirror(viewport, monitor) => {
                params.insert("viewport".into(), serde_json::to_value(viewport).unwrap_or_default());
                params.insert("fitPhysical".into(), true.into());
                if let Some(id) = monitor {
                    params.insert("displayId".into(), id.into());
                }
            }
        }
        params
    }

    /// The host handed back a share of the other kind: one already running
    /// (another viewer's, or this one's last inside its grace) that this start
    /// joined. Only an explicit ask is worth ending it for, once.
    pub fn mismatched(self, start: &ScreenStart) -> bool {
        match self {
            Self::Default => false,
            Self::Monitor(_) => start.virtual_display.is_some(),
            Self::NewDisplay(_) => start.virtual_display.is_none() || start.fitted_mirror,
            Self::FittedMirror(..) => start.virtual_display.is_none() || !start.fitted_mirror,
        }
    }
}

/// The call params that name the host: `targetDeviceId`, or none for this
/// computer.
pub fn target_params(device: Option<&str>) -> Map<String, Json> {
    let mut params = Map::new();
    if let Some(device) = device {
        params.insert("targetDeviceId".into(), device.into());
    }
    params
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Phase {
    /// Starting on the host, or dialing it.
    #[default]
    Connecting,
    Live,
    Failed(Note),
    /// The host ended the share on its own (sharing turned off, capture
    /// died, the other end hung up).
    Ended,
}

/// The link's last measured second (a QUIC view's).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Link {
    /// The round trip, once one was measured.
    pub rtt_micros: Option<u64>,
    pub frames_complete: u64,
    pub frames_dropped: u64,
}

/// A share as it stands, told whole each time anything changes.
#[derive(Debug, Default)]
pub struct Report {
    pub phase: Phase,
    /// The view rides a transport that carries input (QUIC), rather than
    /// being watch-only.
    pub carries_input: bool,
    /// The stream's size in pixels, once a picture has come.
    pub size: Option<(u32, u32)>,
    /// The display the host made for this share, while it is on one.
    pub display: Option<ScreenVirtualDisplay>,
    /// That display is also on one of the host's monitors.
    pub fitted: bool,
    pub link: Option<Link>,
    /// The newest picture since the last report read.
    pub picture: Option<Picture>,
}

enum Command {
    Input(Vec<ScreenInput>),
    Resize(ScreenViewport),
}

/// What a share is started with.
pub struct Ask {
    /// This computer's engine: its port, and the folder its token is in.
    pub port: u16,
    pub data_dir: PathBuf,
    /// The host's device id; `None` for this computer.
    pub device: Option<String>,
    pub share: ShareTarget,
}

/// A running share. Dropped, it ends.
pub struct Live {
    commands: mpsc::Sender<Command>,
    /// A picture was told and not yet shown.
    waiting: Arc<AtomicBool>,
}

/// The shares' threads, for [`settle`].
static WORKERS: Mutex<Vec<std::thread::JoinHandle<()>>> = Mutex::new(Vec::new());

impl Live {
    /// Starts the share on a thread of its own. `tell` hears each
    /// [`Report`] there (hand it to the interface's thread); false from it
    /// ends the share.
    pub fn start(ask: Ask, tell: impl FnMut(Report) -> bool + Send + 'static) -> Self {
        let (commands, heard) = mpsc::channel();
        let waiting = Arc::new(AtomicBool::new(false));
        let shown = waiting.clone();
        let worker = std::thread::Builder::new()
            .name("zeron-screen".into())
            .spawn(move || run(ask, heard, shown, tell));
        if let Ok(worker) = worker {
            let mut workers = WORKERS.lock().unwrap();
            workers.retain(|worker| !worker.is_finished());
            workers.push(worker);
        }
        Self { commands, waiting }
    }

    /// Pointer and key events for the host, in order.
    pub fn input(&self, events: Vec<ScreenInput>) {
        if !events.is_empty() {
            let _ = self.commands.send(Command::Input(events));
        }
    }

    /// Refit the share's own display to a view that changed size. A share
    /// mirroring a monitor has nothing to refit.
    pub fn resize(&self, viewport: ScreenViewport) {
        let _ = self.commands.send(Command::Resize(viewport));
    }

    /// The interface took the report's picture.
    pub fn shown(&self) {
        self.waiting.store(false, Ordering::Release);
    }
}

/// Waits (at most `within`) for every share let go to have ended on its
/// host: as the app quits, after its windows closed.
pub fn settle(within: Duration) {
    let workers = std::mem::take(&mut *WORKERS.lock().unwrap());
    let until = Instant::now() + within;
    while workers.iter().any(|worker| !worker.is_finished()) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// `StartScreenShare`, and once more when the host handed back a share of
/// the other kind than was asked for.
fn start_share(conn: &mut Conn, target: &Map<String, Json>, share: ShareTarget) -> Result<ScreenStart, String> {
    let call = |conn: &mut Conn| {
        let value = conn.call("StartScreenShare", Json::Object(share.start_params(target.clone())), START_TIMEOUT)?;
        serde_json::from_value::<ScreenStart>(value).map_err(|error| error.to_string())
    };
    let first = call(conn)?;
    if !share.mismatched(&first) {
        return Ok(first);
    }
    let mut stop = target.clone();
    stop.insert("sessionId".into(), first.session_id.into());
    let _ = conn.call("StopScreenShare", Json::Object(stop), CALL_TIMEOUT);
    call(conn)
}

/// What the decoder saw, for the host: told at most every
/// [`FEEDBACK_EVERY`], a keyframe asked for at most every [`KEYFRAME_EVERY`].
#[derive(Default)]
struct Feedback {
    keyframe: bool,
    decode_dropped: u32,
    render_dropped: u32,
    decode_latency_micros: Option<u32>,
    asked: Option<Instant>,
    told: Option<Instant>,
}

impl Feedback {
    /// The `ScreenViewFeedback` params due at `now`, if any.
    fn due(&mut self, view: &str, now: Instant) -> Option<Json> {
        let past = |at: Option<Instant>, every| at.is_none_or(|at| now.duration_since(at) >= every);
        let ask = self.keyframe && past(self.asked, KEYFRAME_EVERY);
        let counts = self.decode_dropped > 0 || self.render_dropped > 0 || self.decode_latency_micros.is_some();
        // (The first counts wait their second from the first look.)
        let told = *self.told.get_or_insert(now);
        if !ask && !(counts && past(Some(told), FEEDBACK_EVERY)) {
            return None;
        }
        let mut params = json!({
            "sessionId": view,
            "keyframe": ask,
            "decodeDropped": std::mem::take(&mut self.decode_dropped),
            "renderDropped": std::mem::take(&mut self.render_dropped),
        });
        if let Some(micros) = self.decode_latency_micros.take() {
            params["decodeLatencyMicros"] = micros.into();
        }
        if ask {
            self.keyframe = false;
            self.asked = Some(now);
        }
        self.told = Some(now);
        Some(params)
    }
}

/// A view's frames as they come off `WatchScreen`, decoded in order. A frame
/// the stream skipped past leaves the decoder without what the next one
/// stands on, so it waits for a keyframe, and asks for one.
#[derive(Default)]
struct Stream {
    decoder: Decoder,
    /// The last frame seen: its id (an engine before `frameId`: its time).
    last: Option<u64>,
    sets: Vec<Vec<u8>>,
    awaiting_keyframe: bool,
}

impl Stream {
    fn new() -> Self {
        Self { awaiting_keyframe: true, ..Self::default() }
    }

    /// The picture of an item's frame, if it carries one not seen yet and
    /// it decodes. (An item is the view's status and its latest frame: a
    /// status change repeats the frame.)
    fn take(&mut self, item: &Json, feedback: &mut Feedback) -> Option<Picture> {
        let data = item["data"].as_str()?;
        let numbered = item["frameId"].as_u64();
        let id = numbered.or_else(|| item["ptsMicros"].as_u64())?;
        if self.last == Some(id) {
            return None;
        }
        let keyframe = item["keyframe"].as_bool().unwrap_or(false);
        let gap = numbered.is_some() && self.last.is_some_and(|last| id > last && id - last > 1) && !keyframe;
        self.last = Some(id);
        let started = Instant::now();
        let sets: Vec<Vec<u8>> = item["parameterSets"]
            .as_array()
            .map(|sets| sets.iter().filter_map(|set| BASE64.decode(set.as_str()?).ok()).collect())
            .unwrap_or_default();
        let mut configured = true;
        if !sets.is_empty() && sets != self.sets {
            configured = self.decoder.configure(Codec::named(item["codec"].as_str().unwrap_or("h264")), &sets).is_ok();
            if configured {
                self.sets = sets;
                self.awaiting_keyframe = true;
            }
        }
        if gap {
            self.awaiting_keyframe = true;
        }
        let picture = if self.awaiting_keyframe && !keyframe {
            feedback.keyframe = true;
            None
        } else if configured {
            BASE64.decode(data).ok().and_then(|bytes| self.decoder.decode(&bytes))
        } else {
            None
        };
        let micros = u32::try_from(started.elapsed().as_micros()).unwrap_or(u32::MAX);
        feedback.decode_latency_micros = Some(feedback.decode_latency_micros.map_or(micros, |slowest| slowest.max(micros)));
        if picture.is_none() {
            feedback.decode_dropped += 1;
            if keyframe {
                self.awaiting_keyframe = true;
                feedback.keyframe = true;
            }
        } else if keyframe {
            self.awaiting_keyframe = false;
        }
        picture
    }
}

/// Events as they are sent: of pointer moves in a row, only the last (the
/// host's pointer has one place to be).
fn coalesced(events: Vec<ScreenInput>) -> Vec<ScreenInput> {
    let mut out: Vec<ScreenInput> = Vec::with_capacity(events.len());
    for event in events {
        if matches!(event, ScreenInput::PointerMove { .. }) && matches!(out.last(), Some(ScreenInput::PointerMove { .. })) {
            out.pop();
        }
        out.push(event);
    }
    out
}

/// How a share's watch ended.
enum End {
    /// Let go here.
    Stopped,
    /// The host ended it.
    Ended,
    Failed(Note),
}

/// The share, start to end, on its own thread.
fn run(ask: Ask, commands: mpsc::Receiver<Command>, waiting: Arc<AtomicBool>, mut tell: impl FnMut(Report) -> bool) {
    fn failed(tell: &mut impl FnMut(Report) -> bool, note: Note) {
        tell(Report { phase: Phase::Failed(note), ..Report::default() });
    }
    let mut conn = match Conn::dial(ask.port, &ask.data_dir) {
        Ok(conn) => conn,
        Err(error) => return failed(&mut tell, live_note(&error)),
    };
    let target = target_params(ask.device.as_deref());
    let start = match start_share(&mut conn, &target, ask.share) {
        Ok(start) => start,
        Err(error) => {
            // A start that never answered may hold a host session whose id
            // never got here; then the stop is unaddressed. One the host
            // refused holds nothing, and another viewer's share is not this
            // one's to end.
            if error.ends_with("timed out") {
                let _ = conn.call("StopScreenShare", Json::Object(target), CALL_TIMEOUT);
            }
            return failed(&mut tell, live_note(&error));
        }
    };
    let stop_host = |conn: &mut Conn| {
        let mut stop = target.clone();
        stop.insert("sessionId".into(), start.session_id.clone().into());
        let _ = conn.call("StopScreenShare", Json::Object(stop), CALL_TIMEOUT);
    };
    // Let go while the host was starting: end what it just made.
    if matches!(commands.try_recv(), Err(mpsc::TryRecvError::Disconnected)) {
        return stop_host(&mut conn);
    }
    let view = match conn.call("ConnectScreen", json!({ "sdp": start.offer.sdp }), CONNECT_TIMEOUT) {
        Ok(view) => view["sessionId"].as_str().unwrap_or_default().to_string(),
        Err(error) => {
            stop_host(&mut conn);
            return failed(&mut tell, live_note(&error));
        }
    };
    let mut report = Report { display: start.virtual_display, fitted: start.fitted_mirror, ..Report::default() };
    let end = watch(&mut conn, &target, &start.session_id, &view, &commands, &waiting, &mut report, &mut tell);
    let _ = conn.call("DisconnectScreen", json!({ "sessionId": view }), CALL_TIMEOUT);
    stop_host(&mut conn);
    match end {
        End::Stopped => {}
        End::Ended => {
            tell(Report { phase: Phase::Ended, ..Report::default() });
        }
        End::Failed(note) => failed(&mut tell, note),
    }
}

/// Watches the view until it ends: frames in, input and feedback out.
#[allow(clippy::too_many_arguments)]
fn watch(
    conn: &mut Conn,
    target: &Map<String, Json>,
    host_session: &str,
    view: &str,
    commands: &mpsc::Receiver<Command>,
    waiting: &AtomicBool,
    report: &mut Report,
    tell: &mut impl FnMut(Report) -> bool,
) -> End {
    let Ok(watching) = conn.send("WatchScreen", json!({ "sessionId": view })) else {
        return End::Failed(Note::Words("closed".into()));
    };
    let (mut stream, mut feedback) = (Stream::new(), Feedback::default());
    let opened = Instant::now();
    let mut resizing: Option<u64> = None;
    // The first report says the share's display, before any frame.
    let mut changed = true;
    let end = loop {
        let mut input = Vec::new();
        let mut let_go = false;
        loop {
            match commands.try_recv() {
                Ok(Command::Input(events)) => input.extend(events),
                Ok(Command::Resize(viewport)) => {
                    if report.display.is_some() {
                        let mut params = target.clone();
                        params.insert("sessionId".into(), host_session.into());
                        params.insert("viewport".into(), serde_json::to_value(viewport).unwrap_or_default());
                        resizing = conn.send("ResizeScreenDisplay", Json::Object(params)).ok();
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    let_go = true;
                    break;
                }
            }
        }
        // (What was sent before the share was let go still goes: the keys
        // and buttons it lets up.)
        if !input.is_empty() {
            let _ = conn.send("SendScreenInput", json!({ "sessionId": view, "events": coalesced(input) }));
        }
        if let_go {
            break End::Stopped;
        }
        if report.phase == Phase::Connecting && opened.elapsed() > VIEW_READY_TIMEOUT {
            break End::Failed(Note::Words("screen viewer connection timed out".into()));
        }
        let frame = match conn.next(TICK) {
            Ok(frame) => frame,
            Err(error) => break End::Failed(live_note(&error)),
        };
        if let Some(frame) = frame {
            let id = frame["id"].as_u64();
            if id == Some(watching) {
                let Some(item) = frame.get("item") else {
                    // The watch itself ended: its error, or done.
                    break match frame["err"].as_str() {
                        Some(error) => End::Failed(live_note(error)),
                        None => End::Ended,
                    };
                };
                let phase = match item["status"].as_str() {
                    Some("live") => Phase::Live,
                    Some("failed") => break End::Failed(live_note(item["error"].as_str().unwrap_or("failed"))),
                    Some("stopped") => break End::Ended,
                    _ => Phase::Connecting,
                };
                let carries_input = item["input"].as_bool().unwrap_or(false);
                let link = item.get("link").filter(|link| link.is_object()).map(|link| Link {
                    rtt_micros: link["rttMicros"].as_u64(),
                    frames_complete: link["framesComplete"].as_u64().unwrap_or(0),
                    frames_dropped: link["framesDropped"].as_u64().unwrap_or(0),
                });
                if (&phase, carries_input, link) != (&report.phase, report.carries_input, report.link) {
                    (report.phase, report.carries_input, report.link) = (phase, carries_input, link);
                    changed = true;
                }
                if let Some(picture) = stream.take(item, &mut feedback) {
                    let size = picture.size();
                    if report.size != Some(size) {
                        report.size = Some(size);
                    }
                    // One told and not yet shown is replaced by this one.
                    if waiting.swap(true, Ordering::AcqRel) {
                        feedback.render_dropped += 1;
                    }
                    report.picture = Some(picture);
                    changed = true;
                }
            } else if id.is_some() && id == resizing {
                resizing = None;
                if let Ok(display) = serde_json::from_value::<ScreenVirtualDisplay>(frame["ok"].clone()) {
                    report.display = Some(display);
                    changed = true;
                }
            }
            // (Any other answer is an input's or a feedback's: nothing to do.)
        }
        if let Some(params) = feedback.due(view, Instant::now()) {
            let _ = conn.send("ScreenViewFeedback", params);
        }
        if changed {
            changed = false;
            let told = Report {
                phase: report.phase.clone(),
                carries_input: report.carries_input,
                size: report.size,
                display: report.display,
                fitted: report.fitted,
                link: report.link,
                picture: report.picture.take(),
            };
            if !tell(told) {
                break End::Stopped;
            }
        }
    };
    conn.cancel(watching);
    end
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeron_proto::screen::{ScreenRole, SessionDescription};

    fn start(virtual_display: Option<ScreenVirtualDisplay>) -> ScreenStart {
        ScreenStart {
            session_id: "s1".into(),
            role: ScreenRole::Share,
            offer: SessionDescription { typ: "offer".into(), sdp: "v=0".into() },
            virtual_display,
            fitted_mirror: false,
        }
    }

    #[test]
    fn screen_share_targets_ask_for_what_they_name() {
        let device = target_params(Some("mini"));
        assert_eq!(Json::Object(ShareTarget::Default.start_params(device.clone())), json!({ "targetDeviceId": "mini" }));
        assert_eq!(Json::Object(ShareTarget::Monitor(3).start_params(device.clone())), json!({ "targetDeviceId": "mini", "displayId": 3 }));
        assert_eq!(
            Json::Object(ShareTarget::NewDisplay(ScreenViewport::desktop(1280, 760)).start_params(device.clone())),
            json!({
                "targetDeviceId": "mini",
                "viewport": { "width": 1280, "height": 760, "desktop": true }
            })
        );
        assert_eq!(
            Json::Object(ShareTarget::FittedMirror(ScreenViewport::desktop(1280, 760), Some(3)).start_params(device)),
            json!({
                "targetDeviceId": "mini",
                "viewport": { "width": 1280, "height": 760, "desktop": true },
                "fitPhysical": true,
                "displayId": 3
            })
        );
        // This computer's own screen names no device.
        assert_eq!(Json::Object(ShareTarget::Default.start_params(target_params(None))), json!({}));
    }

    #[test]
    fn only_an_explicit_screen_ask_restarts_a_joined_share() {
        let made = Some(ScreenVirtualDisplay { width: 1280, height: 760, scale: 2 });
        let viewport = ScreenViewport::desktop(1280, 760);
        // The chat tab takes whatever is running.
        assert!(!ShareTarget::Default.mismatched(&start(made)));
        assert!(!ShareTarget::Default.mismatched(&start(None)));
        // Asked to mirror, handed someone's own display: start over.
        assert!(ShareTarget::Monitor(1).mismatched(&start(made)));
        assert!(!ShareTarget::Monitor(1).mismatched(&start(None)));
        // Asked for a display, handed a mirror (or an old host's only kind).
        assert!(ShareTarget::NewDisplay(viewport).mismatched(&start(None)));
        assert!(!ShareTarget::NewDisplay(viewport).mismatched(&start(made)));
        // A fitted mirror and a plain new display are different shares.
        let fitted = ScreenStart { fitted_mirror: true, ..start(made) };
        assert!(ShareTarget::NewDisplay(viewport).mismatched(&fitted));
        assert!(!ShareTarget::FittedMirror(viewport, None).mismatched(&fitted));
        assert!(ShareTarget::FittedMirror(viewport, None).mismatched(&start(made)));
        assert!(ShareTarget::FittedMirror(viewport, None).mismatched(&start(None)));
        assert!(!ShareTarget::Default.mismatched(&fitted));
    }

    #[test]
    fn live_screen_notes_keep_the_opt_in_and_the_transport_words() {
        let off = format!("failed: {}", zeron_proto::screen::SHARING_OFF_ERROR);
        assert_eq!(live_note(&off), Note::Code("sharing_off"));
        assert_eq!(live_note("no private-network route to this screen"), Note::Words("no private-network route to this screen".into()));
    }

    #[test]
    fn pointer_moves_in_a_row_send_only_the_last() {
        let at = |x| ScreenInput::PointerMove { x, y: 0.5 };
        let key = ScreenInput::Key { keycode: 0, pressed: true, modifiers: 0 };
        assert_eq!(coalesced(vec![at(0.1), at(0.2), at(0.3), key, at(0.4), at(0.5)]), vec![at(0.3), key, at(0.5)]);
        assert!(coalesced(Vec::new()).is_empty());
    }

    /// A keyframe is asked for at once and then no more often than
    /// [`KEYFRAME_EVERY`]; counts wait for [`FEEDBACK_EVERY`]; nothing to
    /// say sends nothing.
    #[test]
    fn feedback_is_told_when_due_and_no_more() {
        let mut feedback = Feedback::default();
        let now = Instant::now();
        assert_eq!(feedback.due("v", now), None);
        feedback.keyframe = true;
        feedback.decode_dropped = 2;
        assert_eq!(feedback.due("v", now), Some(json!({ "sessionId": "v", "keyframe": true, "decodeDropped": 2, "renderDropped": 0 })));
        // Asked again at once: held back.
        feedback.keyframe = true;
        assert_eq!(feedback.due("v", now + Duration::from_millis(50)), None);
        let later = now + KEYFRAME_EVERY;
        assert_eq!(feedback.due("v", later), Some(json!({ "sessionId": "v", "keyframe": true, "decodeDropped": 0, "renderDropped": 0 })));
        // Counts alone wait their second.
        feedback.render_dropped = 1;
        feedback.decode_latency_micros = Some(900);
        assert_eq!(feedback.due("v", later + Duration::from_millis(100)), None);
        assert_eq!(
            feedback.due("v", later + FEEDBACK_EVERY),
            Some(json!({ "sessionId": "v", "keyframe": false, "decodeDropped": 0, "renderDropped": 1, "decodeLatencyMicros": 900 }))
        );
        assert_eq!(feedback.due("v", later + FEEDBACK_EVERY * 3), None);
    }
}

/// An engine that answers as the real one does, short of a screen: for the
/// tests here and the views' (mod.rs).
#[cfg(all(test, target_os = "macos"))]
pub(super) mod fake {
    use super::*;
    use std::sync::mpsc::RecvTimeoutError;

    /// The fixture stream (decode.rs's) as `WatchScreen` items: its
    /// parameter sets beside each frame, frames numbered from `first`.
    pub fn items(first: u64) -> Vec<Json> {
        let bytes = include_bytes!("fixtures/a.h264");
        let (mut sets, mut frames, mut pending) = (Vec::new(), Vec::new(), Vec::new());
        for unit in super::super::decode::units(bytes) {
            match unit[0] & 0x1F {
                7 | 8 => sets.push(BASE64.encode(unit)),
                kind => {
                    pending.extend_from_slice(&[0, 0, 0, 1]);
                    pending.extend_from_slice(unit);
                    if matches!(kind, 1 | 5) {
                        frames.push((kind == 5, std::mem::take(&mut pending)));
                    }
                }
            }
        }
        frames
            .into_iter()
            .enumerate()
            .map(|(index, (keyframe, data))| {
                json!({
                    "sessionId": "view-1", "status": "live", "error": null,
                    "codec": "h264", "width": 64, "height": 48,
                    "frameId": first + index as u64, "keyframe": keyframe, "ptsMicros": index * 16_000,
                    "data": BASE64.encode(data), "parameterSets": sets,
                    "input": true,
                    "link": { "rttMicros": 12_000, "framesComplete": 60, "framesDropped": 0 },
                })
            })
            .collect()
    }

    /// An engine on a port of its own (and the folder its token is in):
    /// every request it hears goes to the returned channel, and it answers a
    /// view's calls. A still is the stream's first frame; `WatchScreen` is
    /// answered with `stream`, then stays open.
    pub fn engine(start: Json, stream: Vec<Json>) -> (u16, PathBuf, mpsc::Receiver<(String, Json)>) {
        engine_listing(start, stream, json!({ "ok": true }))
    }

    /// That engine, its host answering `ListDisplays` with `listed`. A
    /// share asked for with a viewport is on a display the host made that
    /// size (a monitor's mirror too, where the ask says so).
    pub fn engine_listing(start: Json, stream: Vec<Json>, listed: Json) -> (u16, PathBuf, mpsc::Receiver<(String, Json)>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let dir = std::env::temp_dir().join(format!("zgx-screen-live-{port}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ipc-token"), "token").unwrap();
        let (heard, requests) = mpsc::channel();
        std::thread::spawn(move || {
            // (A grab and a share each dial for themselves.)
            for socket in listener.incoming() {
                let Ok(socket) = socket else { break };
                let (heard, start, stream, listed) = (heard.clone(), start.clone(), stream.clone(), listed.clone());
                std::thread::spawn(move || {
                    let Ok(mut socket) = tungstenite::accept(socket) else { return };
                    while let Ok(message) = socket.read() {
                        let tungstenite::Message::Text(text) = message else { continue };
                        let request: Json = serde_json::from_str(&text).unwrap();
                        let Some(method) = request["method"].as_str() else { continue };
                        let _ = heard.send((method.to_string(), request["params"].clone()));
                        let id = request["id"].clone();
                        let mut answer = |frame: Json| socket.send(tungstenite::Message::text(frame.to_string())).is_ok();
                        let ok = match method {
                            "GetScreenCapability" => {
                                answer(json!({ "id": id, "ok": zeron_proto::screen::ScreenCapability::granted(1) }))
                            }
                            "CaptureScreenFrame" => answer(json!({ "id": id, "ok": stream[0] })),
                            "StartScreenShare" => {
                                let mut start = start.clone();
                                let viewport = &request["params"]["viewport"];
                                if viewport.is_object() {
                                    start["virtualDisplay"] = json!({ "width": viewport["width"], "height": viewport["height"], "scale": 2 });
                                    if request["params"]["fitPhysical"] == true {
                                        start["fittedMirror"] = true.into();
                                    }
                                }
                                answer(json!({ "id": id, "ok": start }))
                            }
                            "ListDisplays" => answer(json!({ "id": id, "ok": listed })),
                            "ConnectScreen" => answer(json!({ "id": id, "ok": { "sessionId": "view-1" } })),
                            "WatchScreen" => stream.iter().all(|item| answer(json!({ "id": id, "item": item }))),
                            "SendScreenInput" => answer(json!({ "id": id, "ok": { "delivered": true } })),
                            _ => answer(json!({ "id": id, "ok": { "ok": true } })),
                        };
                        if !ok {
                            break;
                        }
                    }
                });
            }
        });
        (port, dir, requests)
    }

    pub fn started() -> Json {
        json!({ "sessionId": "host-1", "role": "share", "offer": { "type": "offer", "sdp": "v=0 fake" } })
    }

    /// The next request the engine heard that is `method`, skipping others.
    pub fn heard(requests: &mpsc::Receiver<(String, Json)>, method: &str) -> Json {
        loop {
            match requests.recv_timeout(Duration::from_secs(10)) {
                Ok((name, params)) if name == method => return params,
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => panic!("the engine never heard {method}"),
            }
        }
    }
}

/// The share against that engine: what the worker asks, in order, what it
/// tells, and that letting go ends the share on the host.
#[cfg(all(test, target_os = "macos"))]
mod engine_tests {
    use super::fake::{heard, items, started};
    use super::*;

    fn engine(start: Json, stream: Vec<Json>) -> (Ask, mpsc::Receiver<(String, Json)>) {
        let (port, data_dir, requests) = super::fake::engine(start, stream);
        (Ask { port, data_dir, device: Some("mini".into()), share: ShareTarget::Default }, requests)
    }

    #[test]
    fn a_share_starts_connects_shows_drives_and_ends_on_the_host() {
        let (ask, requests) = engine(started(), items(1));
        let (told, reports) = mpsc::channel();
        let live = Live::start(ask, move |report| told.send(report).is_ok());

        // Started on the host by its device id, then dialed with its offer.
        assert_eq!(heard(&requests, "StartScreenShare"), json!({ "targetDeviceId": "mini" }));
        assert_eq!(heard(&requests, "ConnectScreen"), json!({ "sdp": "v=0 fake" }));
        assert_eq!(heard(&requests, "WatchScreen"), json!({ "sessionId": "view-1" }));

        // Every frame becomes a picture, of the stream's size, on a view
        // that carries input and has measured its link.
        let mut pictures = 0;
        while pictures < 3 {
            let report = reports.recv_timeout(Duration::from_secs(10)).expect("a report");
            if let Some(picture) = report.picture {
                pictures += 1;
                live.shown();
                assert_eq!(picture.size(), (64, 48));
                assert_eq!(report.phase, Phase::Live);
                assert_eq!(report.size, Some((64, 48)));
                assert!(report.carries_input);
                assert_eq!(report.link, Some(Link { rtt_micros: Some(12_000), frames_complete: 60, frames_dropped: 0 }));
            }
        }

        // Input goes to the view, moves in a row as their last.
        live.input(vec![
            ScreenInput::PointerMove { x: 0.1, y: 0.1 },
            ScreenInput::PointerMove { x: 0.5, y: 0.25 },
            ScreenInput::Key { keycode: 0, pressed: true, modifiers: 8 },
        ]);
        let sent = heard(&requests, "SendScreenInput");
        assert_eq!(sent["sessionId"], "view-1");
        assert_eq!(
            sent["events"],
            json!([
                { "type": "pointerMove", "x": 0.5, "y": 0.25 },
                { "type": "key", "keycode": 0, "pressed": true, "modifiers": 8 },
            ])
        );

        // Let go: the view disconnects and the share stops on its host, by
        // its session.
        drop(live);
        assert_eq!(heard(&requests, "DisconnectScreen"), json!({ "sessionId": "view-1" }));
        assert_eq!(heard(&requests, "StopScreenShare"), json!({ "targetDeviceId": "mini", "sessionId": "host-1" }));
        settle(Duration::from_secs(5));
    }

    /// A frame the stream skipped past: the next one makes no picture, and
    /// a keyframe is asked for.
    #[test]
    fn a_gap_in_the_stream_waits_for_a_keyframe_and_asks_for_one() {
        let mut stream = items(1);
        // (Frame 2 never came: frame 3 has nothing to stand on.)
        stream.remove(1);
        let (ask, requests) = engine(started(), stream);
        let (told, reports) = mpsc::channel();
        let live = Live::start(ask, move |report| told.send(report).is_ok());
        let asked = heard(&requests, "ScreenViewFeedback");
        assert_eq!(asked["sessionId"], "view-1");
        assert_eq!(asked["keyframe"], true);
        assert_eq!(asked["decodeDropped"], 1);
        let mut pictures = 0;
        while let Ok(report) = reports.recv_timeout(Duration::from_millis(300)) {
            pictures += usize::from(report.picture.is_some());
        }
        assert_eq!(pictures, 1, "only the keyframe made a picture");
        drop(live);
        heard(&requests, "StopScreenShare");
        settle(Duration::from_secs(5));
    }

    /// The host ending the share, and one it refuses, are told as they are:
    /// and each still leaves nothing running on the host.
    #[test]
    fn a_share_the_host_ends_or_refuses_says_so() {
        let mut stream = items(1);
        stream.push(json!({ "sessionId": "view-1", "status": "stopped" }));
        let (ask, requests) = engine(started(), stream);
        let (told, reports) = mpsc::channel();
        let _live = Live::start(ask, move |report| told.send(report).is_ok());
        let ended = loop {
            let report = reports.recv_timeout(Duration::from_secs(10)).expect("a report");
            if report.phase != Phase::Live && report.phase != Phase::Connecting {
                break report.phase;
            }
        };
        assert_eq!(ended, Phase::Ended);
        assert_eq!(heard(&requests, "StopScreenShare")["sessionId"], "host-1");

        // No engine to ask at all.
        let (told, reports) = mpsc::channel();
        let nobody = Ask { port: 1, data_dir: std::env::temp_dir(), device: None, share: ShareTarget::Default };
        let _live = Live::start(nobody, move |report| told.send(report).is_ok());
        let report = reports.recv_timeout(Duration::from_secs(10)).expect("a report");
        assert_eq!(report.phase, Phase::Failed(Note::Words("offline".into())));
    }
}

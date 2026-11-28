//! Forge: screen sharing (the `screen-share` patch and what stands on it).
//! The engine does the sharing; these are its calls for the interface
//! (ui/account/screen.luau). Each rejects with an outcome word as its
//! `message` (offline, outdated, failed).
//!
//!   fork.screen.sharing                 whether this computer lets your other
//!                                       devices see and control its screen
//!                                       (the engine's `GetScreenShareSettings`,
//!                                       off until someone turns it on here)
//!   fork.screen.set_sharing({ allow })  that, changed (`SetScreenShareSettings`):
//!                                       what the engine kept
//!
//! Both ask the engine this window talks to, never another device: the
//! engine itself refuses the change from anywhere but this computer.
//!
//! And a host's screen, seen from here. A view is one place a screen shows
//! (a Screen tab in the right pane), named by a `key` the interface makes:
//!
//!   fork.screen.open({ key, device? })  the view is on screen: one still is
//!                                       grabbed from `device` (none: this
//!                                       computer), once a visit (surface.rs)
//!   fork.screen.close({ key })          it left the screen: the grab is let
//!                                       go and any live video stopped
//!   fork.screen.live({ key })           live video on, or off again: whether
//!                                       it is on now (live.rs)
//!   fork.screen.input({ key, kind, … }) the pointer, the wheel or a key over
//!                                       the live picture, for the host
//!                                       (input.rs)
//!   fork.screen.views (shared)          each view as it stands, by key:
//!                                       { phase, note, words, picture, live,
//!                                       linking, controllable, failure,
//!                                       width, height, display, fitted, link }
//!   host:fork.screen.<key> (an image)   its picture: the still, then each
//!                                       live frame, as the decoder made it
//!
//! Nothing is asked of a host until a view opens, and nothing runs once it
//! closes: a window closing closes its views, and [`after_quit`] waits for
//! their shares to end on their hosts.
//!
//! What acts for the person is refused to a template still in preview
//! (`plugins::preview::BLOCKED`): the switch, a grab, going live, input.
//!
//! Remote control (remote.rs) is a device's desktop in a window of its own:
//! one view, live from its start, on that window's own host.

mod conn;
mod decode;
mod input;
mod live;
mod remote;
mod surface;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value as Json, json};
use zeron_proto::screen::ScreenInput;
use zgx_desktop::WindowContext;
use zgx_script::{ScriptHost, Shared, Value};

use crate::engine;
use crate::plugins::{json_value, preview, value_json};
use decode::Picture;
use input::{Held, Modifiers, Rect};
use live::{Ask, Link, Live, Note, Phase, Report, ShareTarget};
use surface::{LeaveAction, LiveAction, ScreenSurfaceState, SurfaceShot};

/// The engine's answer (`{ allowRemote }`) as the switch's value.
fn allows(answer: &Json) -> bool {
    answer.get("allowRemote").and_then(Json::as_bool).unwrap_or(false)
}

/// An engine error as the interface's word for it.
fn word(error: &str) -> String {
    // An engine too old for the method: said as what to do.
    if error.to_ascii_lowercase().contains("unknown method") { "outdated".into() } else { engine::outcome(error).into() }
}

/// What a view's threads tell the interface's: a grab's answer, by the
/// visit it was for, or a live share as it stands, by its run.
enum Event {
    Still(u64, Result<Picture, Note>),
    Live(u64, Report),
}

/// The events not yet taken, by view.
type Inbox = Arc<Mutex<Vec<(String, Event)>>>;

/// `event` for the view `key`, in line. A live share's report takes the
/// place of one of the same run still waiting (it is the newer whole), and
/// keeps that one's picture if it brings none of its own.
fn post(inbox: &Inbox, key: &str, event: Event) {
    let mut waiting = inbox.lock().unwrap();
    if let Event::Live(run, mut report) = event {
        let same = waiting.iter().position(|(k, e)| k == key && matches!(e, Event::Live(r, _) if *r == run));
        if let Some(at) = same {
            if let (_, Event::Live(_, before)) = waiting.remove(at)
                && report.picture.is_none()
            {
                report.picture = before.picture;
            }
        }
        waiting.push((key.to_string(), Event::Live(run, report)));
    } else {
        waiting.push((key.to_string(), event));
    }
}

/// This computer's engine, for a view's threads to dial: its port and the
/// folder its token is in. None while there is no engine.
type Endpoint = Rc<dyn Fn() -> Option<(u16, PathBuf)>>;

/// One place a screen shows.
#[derive(Default)]
struct View {
    /// The host; `None` for this computer.
    device: Option<String>,
    shot: ScreenSurfaceState,
    /// This visit's grab is told the visit is over.
    left: Arc<AtomicBool>,
    live: Option<Live>,
    /// Which start of the share `live` is: a report of one before is stale.
    run: u64,
    /// The live share, as last reported.
    phase: Phase,
    carries_input: bool,
    display: Option<zeron_proto::screen::ScreenVirtualDisplay>,
    fitted: bool,
    link: Option<Link>,
    /// A live frame is what shows.
    live_picture: bool,
    /// The size of the picture showing, in pixels.
    size: Option<(u32, u32)>,
    /// Why the last live share ended, until the next try.
    failure: Option<Note>,
    /// What the host holds down for this view.
    held: Held,
    sent: Modifiers,
    /// The view as the interface last heard it.
    told: Json,
}

impl View {
    /// True while the stage can drive the host: the stream is live, its
    /// size is known, and the view rides a transport that carries input.
    fn controllable(&self) -> bool {
        self.live.is_some() && self.phase == Phase::Live && self.live_picture && self.size.is_some() && self.carries_input
    }

    /// Let go of every key and modifier the host thinks is held: the stage
    /// lost the keyboard mid-chord, or the share is ending.
    fn release(&mut self) -> Vec<ScreenInput> {
        let bits = input::wire_modifier_bits(&self.sent);
        let mut events: Vec<ScreenInput> =
            self.held.release_all().into_iter().map(|keycode| ScreenInput::Key { keycode, pressed: false, modifiers: bits }).collect();
        events.extend(input::modifier_transitions(&self.sent, &Modifiers::default()));
        self.sent = Modifiers::default();
        events
    }

    /// End the share here at once and on the host in the background.
    fn stop_live(&mut self) {
        let events = self.release();
        if let Some(live) = self.live.take() {
            live.input(events);
        }
        (self.phase, self.carries_input, self.link, self.live_picture) = (Phase::Connecting, false, None, false);
        (self.display, self.fitted) = (None, false);
    }

    /// The view for the interface.
    fn snapshot(&self) -> Json {
        let (note, words): (Json, Json) = match &self.shot.phase {
            SurfaceShot::Unavailable(Note::Code(code)) => ((*code).into(), Json::Null),
            SurfaceShot::Unavailable(Note::Words(words)) => ("words".into(), words.clone().into()),
            _ => (Json::Null, Json::Null),
        };
        let streaming = self.shot.phase == SurfaceShot::Streaming;
        json!({
            "phase": match self.shot.phase {
                SurfaceShot::Idle => "idle",
                SurfaceShot::Grabbing => "grabbing",
                SurfaceShot::Still => "still",
                SurfaceShot::Streaming => "streaming",
                SurfaceShot::Unavailable(_) => "unavailable",
            },
            "note": note,
            "words": words,
            // A still, or a live frame: something is on the surface.
            "picture": self.shot.still || (streaming && self.live_picture),
            "live": streaming && self.live_picture,
            // Live video asked for, and the host not reached yet.
            "linking": streaming && self.phase == Phase::Connecting,
            "controllable": streaming && self.controllable(),
            "failure": self.failure.as_ref().map(|note| match note {
                Note::Code(code) => json!({ "note": code }),
                Note::Words(words) => json!({ "note": "words", "words": words }),
            }),
            "width": self.size.map(|size| size.0),
            "height": self.size.map(|size| size.1),
            "display": self.display.map(|display| json!({ "width": display.width, "height": display.height, "scale": display.scale })),
            "fitted": self.fitted,
            "link": self.link.map(|link| json!({
                "rttMicros": link.rtt_micros,
                "framesComplete": link.frames_complete,
                "framesDropped": link.frames_dropped,
                "quality": remote::link_quality(&link).name(),
            })),
        })
    }
}

/// A window's views.
struct Views {
    /// The window's scripts, for each view's picture; gone once it closes.
    host: RefCell<Option<ScriptHost>>,
    shared: Shared,
    endpoint: Endpoint,
    inbox: Inbox,
    /// Wakes the window's task for what the inbox holds.
    wake: zgx::task::LatestSender<()>,
    views: RefCell<HashMap<String, View>>,
    runs: std::cell::Cell<u64>,
}

/// A view's picture, by the name the interface draws it under.
fn picture_name(key: &str) -> String {
    format!("fork.screen.{key}")
}

impl Views {
    /// A view's picture, shown (or `None`: taken away).
    fn show(&self, key: &str, picture: Option<Picture>) {
        #[cfg(target_os = "macos")]
        if let Some(host) = &*self.host.borrow() {
            host.surface(&picture_name(key), picture.and_then(Picture::surface));
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (key, picture);
    }

    /// Tells the interface every view on screen that changed since it last
    /// heard. (One that left stays here, for its visits' count: a still
    /// that lands late is never the next visit's. The interface has none.)
    fn publish(&self) {
        let mut views = self.views.borrow_mut();
        let mut changed = false;
        for view in views.values_mut() {
            let now = if view.shot.open { view.snapshot() } else { Json::Null };
            if now != view.told {
                view.told = now;
                changed = true;
            }
        }
        if changed {
            let all: serde_json::Map<String, Json> =
                views.iter().filter(|(_, view)| !view.told.is_null()).map(|(key, view)| (key.clone(), view.told.clone())).collect();
            drop(views);
            self.shared.set(json_value(&Json::Object(all)));
        }
    }

    /// The view is on screen: grab a still unless this visit already did.
    fn open(self: &Rc<Self>, key: &str, device: Option<String>) -> Result<(), String> {
        // Before the engine is up there is nobody to ask; a later ask arms
        // the grab instead.
        let (port, data_dir) = (self.endpoint)().ok_or("offline")?;
        {
            let mut views = self.views.borrow_mut();
            let view = views.entry(key.to_string()).or_default();
            if let Some(epoch) = view.shot.on_open() {
                view.device = device.clone();
                view.failure = None;
                view.left = Arc::new(AtomicBool::new(false));
                let (left, inbox, wake, key) = (view.left.clone(), self.inbox.clone(), self.wake.clone(), key.to_string());
                let spawned = std::thread::Builder::new().name("zeron-screen-still".into()).spawn(move || {
                    let still = surface::grab(port, &data_dir, device.as_deref(), &left);
                    post(&inbox, &key, Event::Still(epoch, still));
                    wake.send(());
                });
                if spawned.is_err() {
                    view.shot.fail(epoch, Note::Code("unavailable"));
                }
            }
        }
        self.publish();
        Ok(())
    }

    /// The view left the screen: cancel the grab, stop the stream.
    fn close(&self, key: &str) {
        if let Some(view) = self.views.borrow_mut().get_mut(key) {
            view.left.store(true, Ordering::Release);
            if view.shot.on_close() == LeaveAction::StopLive {
                view.stop_live();
            }
            (view.size, view.failure) = (None, None);
        }
        self.show(key, None);
        self.publish();
    }

    /// Live video on, or off again: whether it is on now.
    fn toggle_live(self: &Rc<Self>, key: &str) -> bool {
        let streaming = {
            let mut views = self.views.borrow_mut();
            let Some(view) = views.get_mut(key) else { return false };
            match view.shot.toggle_live() {
                LiveAction::Start => self.start_live(key, view, ShareTarget::Default),
                LiveAction::Stop => view.stop_live(),
                LiveAction::None => {}
            }
            view.shot.phase == SurfaceShot::Streaming
        };
        self.publish();
        streaming
    }

    fn start_live(&self, key: &str, view: &mut View, share: ShareTarget) {
        view.failure = None;
        let Some((port, data_dir)) = (self.endpoint)() else {
            view.failure = Some(Note::Code("unavailable"));
            view.shot.stream_ended();
            return;
        };
        self.runs.set(self.runs.get() + 1);
        view.run = self.runs.get();
        view.phase = Phase::Connecting;
        let (run, inbox, wake, key) = (view.run, self.inbox.clone(), self.wake.clone(), key.to_string());
        view.live = Some(Live::start(Ask { port, data_dir, device: view.device.clone(), share }, move |report| {
            post(&inbox, &key, Event::Live(run, report));
            wake.send(())
        }));
    }

    /// The view shows `share` of `device`, live from the start with no
    /// still under it, in place of whatever share it had (remote control).
    fn start(&self, key: &str, device: Option<String>, share: ShareTarget) {
        {
            let mut views = self.views.borrow_mut();
            let view = views.entry(key.to_string()).or_default();
            view.left.store(true, Ordering::Release);
            view.stop_live();
            if !view.shot.open {
                view.shot.on_open();
            }
            (view.shot.phase, view.shot.still) = (SurfaceShot::Streaming, false);
            (view.device, view.size) = (device, None);
            self.start_live(key, view, share);
        }
        self.show(key, None);
        self.publish();
    }

    /// The view's share is on a display its host made for it.
    fn on_display(&self, key: &str) -> bool {
        self.views.borrow().get(key).is_some_and(|view| view.live.is_some() && view.display.is_some())
    }

    /// That display, refitted to a view that changed size.
    fn resize(&self, key: &str, viewport: zeron_proto::screen::ScreenViewport) {
        if let Some(live) = self.views.borrow().get(key).and_then(|view| view.live.as_ref()) {
            live.resize(viewport);
        }
    }

    /// Why the view's share is over, once it is.
    fn ended(&self, key: &str) -> Option<Note> {
        self.views.borrow().get(key).filter(|view| view.live.is_none()).and_then(|view| view.failure.clone())
    }

    /// What the views' threads told since the last look, applied.
    fn drain(&self) {
        let events = std::mem::take(&mut *self.inbox.lock().unwrap());
        for (key, event) in events {
            let mut views = self.views.borrow_mut();
            let Some(view) = views.get_mut(&key) else { continue };
            let shown = match event {
                Event::Still(epoch, Ok(picture)) => {
                    let size = picture.size();
                    if view.shot.apply_still(epoch) {
                        view.size = Some(size);
                        Some(picture)
                    } else {
                        None
                    }
                }
                Event::Still(epoch, Err(note)) => {
                    view.shot.fail(epoch, note);
                    None
                }
                Event::Live(run, _) if view.live.is_none() || view.run != run => None,
                Event::Live(_, report) => {
                    let Report { phase, carries_input, size, display, fitted, link, picture } = report;
                    (view.carries_input, view.display, view.fitted, view.link) = (carries_input, display, fitted, link);
                    if let (Some(live), Some(_)) = (&view.live, &picture) {
                        live.shown();
                        view.live_picture = true;
                        view.size = size;
                    }
                    match phase {
                        // The share is over: back to the still it started
                        // from, with why (a failure) beside it.
                        Phase::Failed(note) => {
                            view.stop_live();
                            view.failure = Some(note);
                            view.shot.stream_ended();
                        }
                        Phase::Ended => {
                            view.stop_live();
                            view.failure = Some(Note::Code("stream_ended"));
                            view.shot.stream_ended();
                        }
                        phase => view.phase = phase,
                    }
                    picture
                }
            };
            drop(views);
            if shown.is_some() {
                self.show(&key, shown);
            }
        }
        self.publish();
    }

    /// The pointer, the wheel or a key over the view's picture, for its host.
    fn input(&self, key: &str, event: &Json) {
        let mut views = self.views.borrow_mut();
        let Some(view) = views.get_mut(key) else { return };
        if !view.controllable() {
            return;
        }
        let Some(frame) = view.size else { return };
        let number = |name: &str| event[name].as_f64().unwrap_or(0.0) as f32;
        let flag = |name: &str| event[name].as_bool().unwrap_or(false);
        // The stage as the interface laid it out, positions from its corner.
        let stage = Rect { x: 0.0, y: 0.0, w: number("w"), h: number("h") };
        let at = (number("x"), number("y"));
        let modifiers = || Modifiers { shift: flag("shift"), control: flag("ctrl"), alt: flag("alt"), command: flag("meta") };
        let button = || input::wire_button(event["button"].as_str().unwrap_or("left"));
        let mut events = Vec::new();
        match event["kind"].as_str().unwrap_or_default() {
            "move" => {
                // Mid-drag the pointer may leave the picture; clamping keeps
                // the drag pinned to the edge instead of freezing it.
                let point = if flag("held") { input::normalize_clamped(at, stage, frame) } else { input::normalize(at, stage, frame) };
                if let Some((x, y)) = point {
                    events.push(ScreenInput::PointerMove { x, y });
                }
            }
            "down" => {
                if let (Some(button), Some((x, y))) = (button(), input::normalize(at, stage, frame)) {
                    events.push(ScreenInput::PointerButton { button, pressed: true, x, y });
                }
            }
            // A release is never dropped: past the edge it clamps.
            "up" => {
                if let (Some(button), Some((x, y))) = (button(), input::normalize_clamped(at, stage, frame)) {
                    events.push(ScreenInput::PointerButton { button, pressed: false, x, y });
                }
            }
            // A button the interface hears only whole clicks of (the
            // secondary and the middle one): down and up where it clicked.
            "click" => {
                if let (Some(button), Some((x, y))) = (button(), input::normalize(at, stage, frame)) {
                    events.push(ScreenInput::PointerButton { button, pressed: true, x, y });
                    events.push(ScreenInput::PointerButton { button, pressed: false, x, y });
                }
            }
            "wheel" => {
                if let Some((x, y)) = input::normalize(at, stage, frame) {
                    let (dx, dy) = input::scroll_lines(number("dx"), number("dy"));
                    if dx != 0.0 || dy != 0.0 {
                        events.push(ScreenInput::Scroll { dx, dy, x, y });
                    }
                }
            }
            "key" => {
                let next = modifiers();
                events.extend(input::modifier_transitions(&view.sent, &next));
                view.sent = next;
                if let Some(keycode) = input::keycode_of(event["code"].as_str(), event["name"].as_str().unwrap_or_default()) {
                    view.held.press(event["name"].as_str().unwrap_or_default(), keycode);
                    events.push(ScreenInput::Key { keycode, pressed: true, modifiers: input::wire_modifier_bits(&next) });
                }
            }
            "key_up" => {
                if let Some(keycode) = view.held.release(event["name"].as_str().unwrap_or_default()) {
                    events.push(ScreenInput::Key { keycode, pressed: false, modifiers: input::wire_modifier_bits(&view.sent) });
                }
            }
            // Modifier-only transitions reach the host as key events for the
            // modifier keys themselves, so its injector tracks chord state
            // even when no character key is ever pressed.
            "modifiers" => {
                let next = modifiers();
                events.extend(input::modifier_transitions(&view.sent, &next));
                view.sent = next;
            }
            "blur" => events = view.release(),
            _ => {}
        }
        if let Some(live) = &view.live {
            live.input(events);
        }
    }

    /// The window closed: every view with it.
    fn shut(&self) {
        for view in self.views.borrow_mut().values_mut() {
            view.left.store(true, Ordering::Release);
            view.stop_live();
        }
        self.views.borrow_mut().clear();
        self.host.borrow_mut().take();
    }
}

/// After the app's windows have closed, as it quits: every share a view let
/// go has ended on its host, or has had its time to.
pub fn after_quit() {
    live::settle(Duration::from_secs(3));
}

pub fn install(cx: &mut WindowContext, host: &ScriptHost) {
    let endpoint: Endpoint = Rc::new(|| engine::get().ipc_endpoint());
    remote::install(cx, host, endpoint.clone());
    let (views, mut woke) = install_with(host, endpoint);
    let heard = views.clone();
    cx.tasks.spawn(async move {
        while woke.recv().await.is_some() {
            heard.drain();
        }
    });
    cx.on_closed(move || views.shut());
}

/// `install`, with the engine to dial and the views' events left to the
/// caller to drain (a window's task; a test, by hand).
fn install_with(host: &ScriptHost, endpoint: Endpoint) -> (Rc<Views>, zgx::task::LatestReceiver<()>) {
    let (views, woke) = views_on(host, endpoint);
    let key = key_of;
    let opening = views.clone();
    host.async_action("fork.screen.open", move |args| {
        let (views, args) = (opening.clone(), value_json(&args));
        async move {
            preview::refuse("fork.screen.open")?;
            let key = args["key"].as_str().filter(|key| !key.is_empty()).ok_or("failed")?;
            views.open(key, args["device"].as_str().map(str::to_string))?;
            Ok(Value::Nil)
        }
    });
    let closing = views.clone();
    host.action("fork.screen.close", move |args| closing.close(&key(&args)));
    let toggling = views.clone();
    host.async_action("fork.screen.live", move |args| {
        let (views, key) = (toggling.clone(), key(&args));
        async move {
            preview::refuse("fork.screen.live")?;
            Ok(Value::Bool(views.toggle_live(&key)))
        }
    });
    drive(host, &views, true);

    host.async_action("fork.screen.sharing", |_| async move {
        let answer = engine::get().call_soon("GetScreenShareSettings", json!({})).await.map_err(|e| word(&e))?;
        Ok(Value::Bool(allows(&answer)))
    });
    host.async_action("fork.screen.set_sharing", |args| {
        let allow = matches!(args.field("allow"), Some(Value::Bool(true)));
        async move {
            preview::refuse("fork.screen.set_sharing")?;
            let answer = engine::get().call_soon("SetScreenShareSettings", json!({ "allowRemote": allow })).await.map_err(|e| word(&e))?;
            Ok(Value::Bool(allows(&answer)))
        }
    });
    (views, woke)
}

/// The view an action names.
fn key_of(args: &Value) -> String {
    match args.field("key") {
        Some(Value::Str(key)) => key.to_string(),
        Some(Value::Text(key)) => key.to_string(),
        _ => String::new(),
    }
}

/// A host's views: what it is told of them (`fork.screen.views`) and their
/// pictures, with the engine to dial. Their events are the caller's to
/// drain as the receiver wakes.
fn views_on(host: &ScriptHost, endpoint: Endpoint) -> (Rc<Views>, zgx::task::LatestReceiver<()>) {
    let (wake, woke) = zgx::task::latest::<()>();
    let views = Rc::new(Views {
        host: RefCell::new(Some(host.clone())),
        shared: host.shared("fork.screen.views", json_value(&json!({}))),
        endpoint,
        inbox: Inbox::default(),
        wake,
        views: RefCell::default(),
        runs: std::cell::Cell::new(0),
    });
    (views, woke)
}

/// The pointer and the keys over a view's picture, for its host. `guarded`:
/// refused to a template still in preview (the main window's; a window
/// with a host of its own runs no template).
fn drive(host: &ScriptHost, views: &Rc<Views>, guarded: bool) {
    let driving = views.clone();
    host.action("fork.screen.input", move |args| {
        // (Never aloud: a pointer crossing the picture would say it a
        // hundred times.)
        if guarded && preview::refuse("fork.screen.input").is_err() {
            return;
        }
        driving.input(&key_of(&args), &value_json(&args));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::preview::{self, Preview};
    use zgx_script::testing::TestApp;

    /// The switch reads what the engine says, and nothing is on.
    #[test]
    fn sharing_is_what_the_engine_says_and_off_without_a_word() {
        assert!(allows(&json!({ "allowRemote": true })));
        assert!(!allows(&json!({ "allowRemote": false })));
        assert!(!allows(&json!({})));
        assert!(!allows(&json!({ "allowRemote": "yes" })));
        assert_eq!(word("unknown method SetScreenShareSettings"), "outdated");
        assert_eq!(word("offline"), "offline");
        assert_eq!(word("screen share settings can only be changed on this device"), "failed");
    }

    /// A template still in preview can't turn sharing on (or off): the real
    /// action, as it's installed, rejects with the preview's words before it
    /// asks the engine anything. Kept, it goes on to the engine (none here).
    #[test]
    fn a_preview_can_t_change_who_sees_this_screen() {
        let script = r#"
local out = ui.state("out", "")
ui.call("fork.screen.set_sharing", { allow = true }):after(function()
	out:set("ok")
end, function(e)
	out:set(`rejected {e}`)
end)
return ui.column { ui.text { id = "out", function() return out:get() end } }
"#;
        let app = || {
            TestApp::new(move |runtime| {
                let host = ScriptHost::inline(runtime, "app", script.to_string());
                install_with(&host, Rc::new(|| None));
                host
            })
        };
        preview::set(Some(Preview { id: "agent".into(), name: "Sleek".into() }));
        let mut refused = app();
        assert!(refused.wait_until(|app| !app.text("out").is_empty()), "no answer: {:?}", refused.error());
        let said = refused.text("out");
        preview::set(None);
        assert!(said.starts_with("rejected") && said.contains("Sleek is a preview"), "{said}");

        let mut kept = app();
        for _ in 0..20 {
            kept.frames(2);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(!kept.text("out").contains("is a preview"), "{}", kept.text("out"));
        assert_eq!(kept.error(), None);
    }
    /// A template still in preview reaches no one's screen: the real
    /// actions, as installed, reject with the preview's words (a grab, going
    /// live) or do nothing (input), before any engine is asked.
    #[test]
    fn a_preview_can_t_see_or_drive_a_screen() {
        let script = r#"
local out = ui.state("out", "")
local function say(name)
	return function(e)
		out:set(out:peek() .. name .. ":" .. tostring(e) .. "|")
	end
end
ui.call("fork.screen.open", { key = "t" }):after(say("open ok"), say("open"))
ui.call("fork.screen.live", { key = "t" }):after(say("live ok"), say("live"))
ui.invoke("fork.screen.input", { key = "t", kind = "down", x = 1, y = 1, w = 2, h = 2 })
return ui.column { ui.text { id = "out", function() return out:get() end } }
"#;
        preview::set(Some(Preview { id: "agent".into(), name: "Sleek".into() }));
        let mut app = TestApp::new(move |runtime| {
            let host = ScriptHost::inline(runtime, "app", script.to_string());
            // (An engine that would be asked, were anything let through.)
            install_with(&host, Rc::new(|| Some((1, std::env::temp_dir()))));
            host
        });
        let answered = app.wait_until(|app| app.text("out").matches('|').count() == 2);
        let said = app.text("out");
        preview::set(None);
        assert!(answered, "{said} {:?}", app.error());
        assert!(!said.contains(" ok:"), "{said}");
        assert_eq!(said.matches("Sleek is a preview").count(), 2, "{said}");
        assert_eq!(app.error(), None);
    }

    /// A view, start to end, against an engine that answers as the real one
    /// does (short of a screen): opened, it grabs one still from its host;
    /// asked, it goes live and its picture drives the host; closed, nothing
    /// is left running there.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_view_opens_on_a_still_goes_live_drives_its_host_and_closes() {
        use live::fake::{engine, heard, items, started};
        let script = r#"
local views = ui.shared("fork.screen.views", {})
local function field(name)
	return function()
		local v = views:get().t
		return if v then tostring(v[name]) else ""
	end
end
local function button(id, run)
	return ui.button { id = id, on_click = run, id }
end
return ui.column {
	ui.text { id = "phase", field("phase") },
	ui.text { id = "picture", field("picture") },
	ui.text { id = "live", field("live") },
	ui.text { id = "controllable", field("controllable") },
	ui.text { id = "width", field("width") },
	button("open", function() ui.call("fork.screen.open", { key = "t", device = "mini" }) end),
	button("go", function() ui.call("fork.screen.live", { key = "t" }) end),
	button("press", function()
		ui.invoke("fork.screen.input", { key = "t", kind = "down", button = "left", x = 200, y = 150, w = 400, h = 300 })
		ui.invoke("fork.screen.input", { key = "t", kind = "key", code = "KeyA", name = "a", meta = true })
	end),
	button("close", function() ui.invoke("fork.screen.close", { key = "t" }) end),
}
"#;
        let (port, dir, requests) = engine(started(), items(1));
        // (The wake's other end is kept: a share whose window is gone ends.)
        let views: Rc<RefCell<Option<(Rc<Views>, zgx::task::LatestReceiver<()>)>>> = Rc::default();
        let made = views.clone();
        let mut app = TestApp::new(move |runtime| {
            let host = ScriptHost::inline(runtime, "app", script.to_string());
            *made.borrow_mut() = Some(install_with(&host, Rc::new(move || Some((port, dir.clone())))));
            host
        });
        let (views, _woke) = views.borrow_mut().take().unwrap();
        let until = |app: &mut TestApp, id: &str, is: &str| {
            let ok = app.wait_until(|app| {
                views.drain();
                app.text(id) == is
            });
            assert!(ok, "#{id} is {:?}, not {is:?} ({:?})", app.text(id), app.error());
        };

        // Nothing is asked of a host before the view opens.
        assert!(requests.try_recv().is_err());
        app.click("open");
        until(&mut app, "phase", "still");
        assert_eq!(heard(&requests, "GetScreenCapability"), json!({ "targetDeviceId": "mini" }));
        assert_eq!(heard(&requests, "CaptureScreenFrame"), json!({ "targetDeviceId": "mini" }));
        assert_eq!((app.text("picture"), app.text("live"), app.text("width")), ("true".into(), "false".into(), "64".into()));
        // Opened again in the same visit: no second grab. Input over a
        // still goes nowhere.
        app.click("open");
        app.click("press");
        app.frames(5);
        assert!(requests.try_recv().is_err(), "a still asks nothing more");

        app.click("go");
        until(&mut app, "controllable", "true");
        assert_eq!(heard(&requests, "StartScreenShare"), json!({ "targetDeviceId": "mini" }));
        assert_eq!((app.text("phase"), app.text("live")), ("streaming".into(), "true".into()));

        // A press at the middle of a stage the picture fills, then ⌘A: the
        // host hears the button, the modifier going down, then the key.
        app.click("press");
        let sent = heard(&requests, "SendScreenInput");
        assert_eq!(
            sent["events"],
            json!([
                { "type": "pointerButton", "button": "left", "pressed": true, "x": 0.5, "y": 0.5 },
                { "type": "key", "keycode": 0x37, "pressed": true, "modifiers": 8 },
                { "type": "key", "keycode": 0, "pressed": true, "modifiers": 8 },
            ])
        );

        // Closed: what the host held is let go, the view disconnects and
        // the share stops on its host.
        app.click("close");
        let let_go = heard(&requests, "SendScreenInput");
        assert_eq!(
            let_go["events"],
            json!([
                { "type": "key", "keycode": 0, "pressed": false, "modifiers": 8 },
                { "type": "key", "keycode": 0x37, "pressed": false, "modifiers": 0 },
            ])
        );
        assert_eq!(heard(&requests, "DisconnectScreen"), json!({ "sessionId": "view-1" }));
        assert_eq!(heard(&requests, "StopScreenShare"), json!({ "targetDeviceId": "mini", "sessionId": "host-1" }));
        until(&mut app, "phase", "");
        after_quit();
        assert_eq!(app.error(), None);
    }
}

//! Forge: remote control (the `desktop-remote-control` patch): any of your
//! devices' desktops in a window of its own, not tied to a chat. The old
//! desktop's shell/remote_control.rs.
//!
//! Opening asks the host what it has (`ListDisplays`), then mirrors one of
//! its monitors, has it make a display the size of this window, or (the
//! `ios-screen-share-overhaul` patch, where the host can) has it make that
//! display with a monitor mirroring it: its own desktop, in the window's
//! shape. By the same rule as the iOS viewer: a host that can't make displays mirrors, one
//! with no monitor gets a display, and otherwise the person picks,
//! optionally remembered per host. A made display follows the window as it
//! resizes, once the size has held still.
//!
//! The share itself is a view like the Screen tab's (mod.rs `Views`, key
//! [`KEY`]), live from its start. Closing the window lets it go, which ends
//! the share and frees the host's display.
//!
//! The main window opens one (ui/account/remote.luau):
//!
//!   fork.remote.open({ device, name, here })  that device's window, made or
//!                                             brought forward (one a device)
//!   fork.remote.forget({ device })            its remembered display, gone:
//!                                             remote control asks again
//!   fork.remote.choices (shared)              the display remembered for
//!                                             each device, by id
//!
//! Both are refused to a template still in preview. The window is a host of
//! its own (ui/remote_control.luau: no plugin, no template), and what
//! chooses a display, drives the host and ends the share is its alone:
//!
//!   fork.remote (shared)                { device, name, phase, note, words,
//!                                       choice, choices, can_choose, several }
//!                                       (a choice: "mirror", "mirrorFitted",
//!                                       "newDisplay")
//!   fork.remote.choose({ choice, remember })   the prompt's answer
//!   fork.remote.switch({ choice })      the toolbar's: another kind of display
//!   fork.remote.next_display            the next monitor, mirroring one of several
//!   fork.remote.reconnect               again, after the host ended the share
//!   fork.remote.stage({ w, h })         the stage's size, as it changes
//!   fork.remote.fit                     … held still: a made display refits
//!   fork.remote.disconnect              the share ended, the window closed
//!   fork.screen.input, fork.screen.views, host:fork.screen.remote
//!                                       the view, as the Screen tab's
//!
//! What is remembered is `screenDisplayChoices` in the engine's
//! `ui-settings.json`, by device id, as the old desktop kept it.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value as Json, json};
use zeron_proto::screen::{ListDisplaysResult, ScreenDisplay, ScreenViewport};
use zgx_desktop::{WindowContext, WindowFactory, WindowHandle, WindowOptions};
use zgx_script::{ScriptHost, Shared, Value};

use super::conn::Conn;
use super::live::{Link, Note, ShareTarget, target_params};
use super::surface::{capability_note, shot_note};
use super::{Endpoint, Views};
use crate::plugins::{json_value, preview, value_json};

/// The remote control window's one view.
pub const KEY: &str = "remote";

const LIST_TIMEOUT: Duration = Duration::from_secs(12);
/// The window, in points, and the least it resizes to.
const SIZE: (f64, f64) = (1280., 800.);
const MIN_SIZE: (f64, f64) = (480., 320.);
/// The display asked for before the stage has been laid out.
const FIRST_VIEWPORT: ScreenViewport = ScreenViewport::desktop(1280, 760);
/// A device's name in the window's title, at most.
const NAME: usize = 60;

/// Which display of a host remote control shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayChoice {
    /// One of its monitors, as it is.
    Mirror,
    /// One of its monitors, mirroring a display the host makes the size of
    /// the window: its own desktop, in the window's shape.
    MirrorFitted,
    /// A display it makes, the size of the window.
    NewDisplay,
}

impl DisplayChoice {
    /// As `ui-settings.json` and the interface name it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Mirror => "mirror",
            Self::MirrorFitted => "mirrorFitted",
            Self::NewDisplay => "newDisplay",
        }
    }

    pub fn named(name: &str) -> Option<Self> {
        [Self::Mirror, Self::MirrorFitted, Self::NewDisplay].into_iter().find(|choice| choice.name() == name)
    }
}

/// What opening a window does about which display to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayPlan {
    Use(DisplayChoice),
    Ask,
}

/// The iOS viewer's rule, so a remembered choice means the same on both.
pub fn plan_display(listed: &ListDisplaysResult, remembered: Option<DisplayChoice>) -> DisplayPlan {
    if !listed.virtual_displays {
        return DisplayPlan::Use(DisplayChoice::Mirror);
    }
    if !listed.displays.iter().any(|display| !display.is_virtual) {
        return DisplayPlan::Use(DisplayChoice::NewDisplay);
    }
    remembered.filter(|choice| display_choices(listed).contains(choice)).map_or(DisplayPlan::Ask, DisplayPlan::Use)
}

/// What the prompt offers a host, in order: a fitted mirror only where it
/// says it can.
pub fn display_choices(listed: &ListDisplaysResult) -> Vec<DisplayChoice> {
    use DisplayChoice::{Mirror, MirrorFitted, NewDisplay};
    [Mirror, MirrorFitted, NewDisplay].into_iter().filter(|choice| *choice != MirrorFitted || listed.fitted_mirror).collect()
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum RemotePhase {
    /// Asking the host what it can show.
    #[default]
    Listing,
    /// Waiting on the person: mirror, mirror fitted or new display.
    Choosing,
    /// A share is running (or starting); its view says which.
    Sharing,
    /// One honest line instead of a picture.
    Unavailable(Note),
    /// The host ended the share; the window stays, to reconnect.
    Ended,
}

/// The window's lifecycle, without a window: what the host listed, what was
/// chosen, and what to start.
#[derive(Debug, Default)]
pub struct RemoteSession {
    pub phase: RemotePhase,
    /// The host's own monitors, default first. Displays it made are not here.
    pub monitors: Vec<ScreenDisplay>,
    pub can_make_display: bool,
    pub can_fit_mirror: bool,
    /// What the prompt and the toolbar offer this host.
    pub choices: Vec<DisplayChoice>,
    pub choice: Option<DisplayChoice>,
    /// The monitor mirrored (or fitted), when mirroring one by id.
    pub monitor: Option<u32>,
}

impl RemoteSession {
    /// The host's `ListDisplays` answer. `Some` is the share to start now;
    /// `None` is a prompt or a dead end, as `phase` says.
    pub fn listed(&mut self, listed: Result<ListDisplaysResult, String>, remembered: Option<DisplayChoice>) -> Option<DisplayChoice> {
        let listed = match listed {
            Ok(listed) => listed,
            // A host from before displays were listed: it mirrors, as it
            // always did.
            Err(err) if err.to_ascii_lowercase().contains("unknown method") => {
                return Some(self.decide(DisplayChoice::Mirror));
            }
            Err(err) => {
                self.phase = RemotePhase::Unavailable(shot_note(&err));
                return None;
            }
        };
        if !listed.capability.can_share && !listed.virtual_displays {
            self.phase = RemotePhase::Unavailable(capability_note(&listed.capability));
            return None;
        }
        let mut monitors: Vec<_> = listed.displays.iter().filter(|display| !display.is_virtual).cloned().collect();
        monitors.sort_by_key(|display| (!display.is_default, display.id));
        self.monitors = monitors;
        self.can_make_display = listed.virtual_displays;
        self.can_fit_mirror = listed.fitted_mirror;
        self.choices = display_choices(&listed);
        match plan_display(&listed, remembered) {
            DisplayPlan::Use(choice) => Some(self.decide(choice)),
            DisplayPlan::Ask => {
                self.phase = RemotePhase::Choosing;
                None
            }
        }
    }

    /// Settle on `choice` and start sharing it.
    pub fn decide(&mut self, choice: DisplayChoice) -> DisplayChoice {
        self.choice = Some(choice);
        if choice != DisplayChoice::NewDisplay && !self.monitors.iter().any(|m| Some(m.id) == self.monitor) {
            self.monitor = self.monitors.first().map(|m| m.id);
        }
        self.phase = RemotePhase::Sharing;
        choice
    }

    /// The share to ask for, a made display at `viewport`.
    pub fn target(&self, viewport: ScreenViewport) -> ShareTarget {
        match (self.choice, self.monitor) {
            (Some(DisplayChoice::NewDisplay), _) => ShareTarget::NewDisplay(viewport),
            (Some(DisplayChoice::MirrorFitted), monitor) => ShareTarget::FittedMirror(viewport, monitor),
            (_, Some(id)) => ShareTarget::Monitor(id),
            (_, None) => ShareTarget::Default,
        }
    }

    /// The toolbar may switch between kinds of display: the host has a
    /// monitor and can make one.
    pub fn can_choose(&self) -> bool {
        self.phase == RemotePhase::Sharing && self.can_make_display && !self.monitors.is_empty()
    }

    /// Mirroring one of several monitors. (Only plain mirroring steps
    /// through them.)
    pub fn several(&self) -> bool {
        self.choice == Some(DisplayChoice::Mirror) && self.monitors.len() > 1
    }

    /// The next monitor along, when mirroring one of several.
    pub fn next_monitor(&mut self) -> bool {
        if !self.several() {
            return false;
        }
        let at = self.monitors.iter().position(|m| Some(m.id) == self.monitor).unwrap_or(0);
        self.monitor = Some(self.monitors[(at + 1) % self.monitors.len()].id);
        true
    }

    pub fn ended(&mut self) {
        if self.phase == RemotePhase::Sharing {
            self.phase = RemotePhase::Ended;
        }
    }

    /// Back to sharing what was chosen. False before anything was.
    pub fn reconnect(&mut self) -> bool {
        match self.choice {
            Some(choice) if self.phase == RemotePhase::Ended => {
                self.decide(choice);
                true
            }
            _ => false,
        }
    }
}

/// The stage's size as a made display should fit it, and the size the host
/// was last asked for.
#[derive(Debug, Default)]
pub struct ViewportTracker {
    current: Option<ScreenViewport>,
    sent: Option<ScreenViewport>,
}

impl ViewportTracker {
    /// The stage laid out at `width` by `height` points. True when that is
    /// a new size.
    pub fn observe(&mut self, width: f64, height: f64) -> bool {
        let (width, height) = (width.round(), height.round());
        if width < 1.0 || height < 1.0 || !width.is_finite() || !height.is_finite() {
            return false;
        }
        // Whole points, in range by the check above.
        let next = ScreenViewport::desktop(width as u32, height as u32);
        if self.current == Some(next) {
            return false;
        }
        self.current = Some(next);
        true
    }

    pub fn current(&self) -> Option<ScreenViewport> {
        self.current
    }

    /// The host was asked for `viewport` (a start with it).
    pub fn sent(&mut self, viewport: ScreenViewport) {
        self.sent = Some(viewport);
    }

    /// The size to refit to, if it moved since the host was last asked.
    pub fn due(&mut self) -> Option<ScreenViewport> {
        let current = self.current?;
        if self.sent == Some(current) {
            return None;
        }
        self.sent = Some(current);
        Some(current)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkQuality {
    Good,
    Fair,
    Poor,
}

impl LinkQuality {
    pub fn name(self) -> &'static str {
        match self {
            Self::Good => "good",
            Self::Fair => "fair",
            Self::Poor => "poor",
        }
    }
}

/// Round trip and lost frames over the last second, as one word.
pub fn link_quality(link: &Link) -> LinkQuality {
    let total = link.frames_complete + link.frames_dropped;
    let loss = if total == 0 { 0.0 } else { link.frames_dropped as f64 / total as f64 };
    let rtt_ms = link.rtt_micros.map_or(0, |rtt| rtt / 1000);
    if rtt_ms <= 40 && loss < 0.02 {
        LinkQuality::Good
    } else if rtt_ms <= 120 && loss < 0.1 {
        LinkQuality::Fair
    } else {
        LinkQuality::Poor
    }
}

/// The display remembered for each device: `screenDisplayChoices` in the
/// engine's `ui-settings.json`, every other key of the file kept.
#[derive(Clone)]
pub struct Choices {
    endpoint: Endpoint,
}

const CHOICES: &str = "screenDisplayChoices";

impl Choices {
    fn path(&self) -> Option<PathBuf> {
        (self.endpoint)().map(|(_, dir)| dir.join("ui-settings.json"))
    }

    /// What is remembered, by device id, as the file names each.
    fn all(&self) -> serde_json::Map<String, Json> {
        self.path()
            .and_then(|path| crate::settings::read_settings_at(&path).ok().flatten())
            .and_then(|settings| settings.get(CHOICES).and_then(Json::as_object).cloned())
            .unwrap_or_default()
    }

    pub fn of(&self, device: &str) -> Option<DisplayChoice> {
        self.all().get(device).and_then(Json::as_str).and_then(DisplayChoice::named)
    }

    /// `device`'s choice remembered, or (`None`) forgotten.
    pub fn set(&self, device: &str, choice: Option<DisplayChoice>) -> Result<(), ()> {
        let path = self.path().ok_or(())?;
        let mut all = self.all();
        match choice {
            Some(choice) => {
                all.insert(device.to_string(), choice.name().into());
            }
            None => {
                if all.remove(device).is_none() {
                    return Ok(());
                }
            }
        }
        let mut changes = serde_json::Map::new();
        changes.insert(CHOICES.into(), Json::Object(all));
        crate::settings::write_settings_at(&path, changes)
    }

    /// For the interface: each device with a choice it knows.
    fn told(&self) -> Value {
        let known: serde_json::Map<String, Json> =
            self.all().into_iter().filter(|(_, choice)| choice.as_str().is_some_and(|name| DisplayChoice::named(name).is_some())).collect();
        json_value(&Json::Object(known))
    }
}

/// A `ListDisplays` answer, by the ask it was for.
type Listed = Arc<Mutex<Vec<(u64, Result<Json, String>)>>>;

/// One remote control window's share: the session, and the view it drives.
pub struct Remote {
    device: String,
    name: String,
    /// The device is this computer: no call names it.
    here: bool,
    views: Rc<Views>,
    shared: Shared,
    session: RefCell<RemoteSession>,
    viewport: RefCell<ViewportTracker>,
    /// Which ask of the host's displays is the one waited on.
    asked: Cell<u64>,
    listed: Listed,
    choices: Choices,
    /// A choice was remembered: whoever lists them hears.
    remembered: Box<dyn Fn()>,
}

impl Remote {
    fn target(&self) -> Option<String> {
        (!self.here).then(|| self.device.clone())
    }

    fn publish(&self) {
        let session = self.session.borrow();
        let (phase, note) = match &session.phase {
            RemotePhase::Listing => ("listing", None),
            RemotePhase::Choosing => ("choosing", None),
            RemotePhase::Sharing => ("sharing", None),
            RemotePhase::Unavailable(note) => ("unavailable", Some(note)),
            RemotePhase::Ended => ("ended", None),
        };
        let (code, words) = match note {
            Some(Note::Code(code)) => (Json::from(*code), Json::Null),
            Some(Note::Words(words)) => ("words".into(), words.clone().into()),
            None => (Json::Null, Json::Null),
        };
        let told = json!({
            "device": self.device,
            "name": self.name,
            "phase": phase,
            "note": code,
            "words": words,
            "choice": session.choice.map(DisplayChoice::name),
            "choices": session.choices.iter().map(|choice| choice.name()).collect::<Vec<_>>(),
            "can_choose": session.can_choose(),
            "several": session.several() && session.phase == RemotePhase::Sharing,
        });
        drop(session);
        self.shared.set(json_value(&told));
    }

    /// Ask the host what it has, then start or ask.
    fn list(&self) {
        self.views.close(KEY);
        self.session.borrow_mut().phase = RemotePhase::Listing;
        self.asked.set(self.asked.get() + 1);
        let ask = self.asked.get();
        let Some((port, data_dir)) = (self.views.endpoint)() else {
            self.session.borrow_mut().phase = RemotePhase::Unavailable(Note::Code("starting"));
            self.publish();
            return;
        };
        let (device, listed, wake) = (self.target(), self.listed.clone(), self.views.wake.clone());
        let tell = listed.clone();
        let spawned = std::thread::Builder::new().name("zeron-screen-displays".into()).spawn(move || {
            let answer = Conn::dial(port, &data_dir)
                .and_then(|mut conn| conn.call("ListDisplays", Json::Object(target_params(device.as_deref())), LIST_TIMEOUT));
            tell.lock().unwrap().push((ask, answer));
            wake.send(());
        });
        if spawned.is_err() {
            listed.lock().unwrap().push((ask, Err("unavailable".into())));
        }
        self.publish();
    }

    /// What the window's threads told since the last look: the host's
    /// displays, the view's frames, the share's end.
    pub fn drain(&self) {
        let answers = std::mem::take(&mut *self.listed.lock().unwrap());
        for (ask, answer) in answers {
            if ask != self.asked.get() || self.session.borrow().phase != RemotePhase::Listing {
                continue;
            }
            let answer = answer.and_then(|value| serde_json::from_value::<ListDisplaysResult>(value).map_err(|e| e.to_string()));
            let remembered = self.choices.of(&self.device);
            let start = self.session.borrow_mut().listed(answer, remembered);
            if start.is_some() {
                self.start();
            }
        }
        self.views.drain();
        // The host hung up: the window waits to reconnect. (A share that
        // failed says why where its picture was.)
        if self.session.borrow().phase == RemotePhase::Sharing && self.views.ended(KEY) == Some(Note::Code("stream_ended")) {
            self.session.borrow_mut().ended();
        }
        self.publish();
    }

    /// Start sharing what the session settled on, replacing any share running.
    fn start(&self) {
        let viewport = self.viewport.borrow().current().unwrap_or(FIRST_VIEWPORT);
        let target = self.session.borrow().target(viewport);
        if matches!(target, ShareTarget::NewDisplay(_) | ShareTarget::FittedMirror(..)) {
            self.viewport.borrow_mut().sent(viewport);
        }
        self.views.start(KEY, self.target(), target);
    }

    /// The prompt's answer.
    fn choose(&self, choice: DisplayChoice, remember: bool) {
        {
            let session = self.session.borrow();
            if session.phase != RemotePhase::Choosing || !session.choices.contains(&choice) {
                return;
            }
        }
        if remember && self.choices.set(&self.device, Some(choice)).is_ok() {
            (self.remembered)();
        }
        self.session.borrow_mut().decide(choice);
        self.start();
        self.publish();
    }

    /// The toolbar: another kind of display.
    fn switch(&self, choice: DisplayChoice) {
        {
            let session = self.session.borrow();
            if !session.can_choose() || !session.choices.contains(&choice) || session.choice == Some(choice) {
                return;
            }
        }
        self.session.borrow_mut().decide(choice);
        self.start();
        self.publish();
    }

    fn next_monitor(&self) {
        if self.session.borrow().phase == RemotePhase::Sharing && self.session.borrow_mut().next_monitor() {
            self.start();
            self.publish();
        }
    }

    /// Again: what was chosen, after the host ended it; else from the start.
    fn reconnect(&self) {
        if self.session.borrow_mut().reconnect() {
            self.start();
            self.publish();
        } else {
            self.list();
        }
    }

    /// The stage laid out at this size.
    fn stage(&self, width: f64, height: f64) {
        self.viewport.borrow_mut().observe(width, height);
    }

    /// The stage's size has held still: a made display follows it.
    fn fit(&self) {
        if !self.views.on_display(KEY) {
            return;
        }
        if let Some(viewport) = self.viewport.borrow_mut().due() {
            self.views.resize(KEY, viewport);
        }
    }

    /// The window closed (or Disconnect): the share with it.
    fn shut(&self) {
        self.asked.set(self.asked.get() + 1);
        self.views.shut();
    }
}

/// `text` as a device's name in a title: one line of what prints.
fn plain(text: &str) -> String {
    let name: String = text.chars().filter(|c| !c.is_control()).take(NAME).collect();
    let name = name.trim();
    if name.is_empty() { "Remote device".into() } else { name.to_string() }
}

/// A window's share, on `host`: its actions and what it tells. `closed`
/// runs on Disconnect (the window's to close).
fn remote_on(
    host: &ScriptHost,
    endpoint: Endpoint,
    device: String,
    name: String,
    here: bool,
    remembered: Box<dyn Fn()>,
    close: Box<dyn Fn()>,
) -> (Rc<Remote>, zgx::task::LatestReceiver<()>) {
    let (views, woke) = super::views_on(host, endpoint.clone());
    super::drive(host, &views, false);
    let remote = Rc::new(Remote {
        device,
        name,
        here,
        views,
        shared: host.shared("fork.remote", Value::Nil),
        session: RefCell::default(),
        viewport: RefCell::default(),
        asked: Cell::new(0),
        listed: Listed::default(),
        choices: Choices { endpoint },
        remembered,
    });
    let choice = |args: &Value| value_json(args)["choice"].as_str().and_then(DisplayChoice::named);
    let r = remote.clone();
    host.action("fork.remote.choose", move |args| {
        if let Some(choice) = choice(&args) {
            r.choose(choice, matches!(args.field("remember"), Some(Value::Bool(true))));
        }
    });
    let r = remote.clone();
    host.action("fork.remote.switch", move |args| {
        if let Some(choice) = choice(&args) {
            r.switch(choice);
        }
    });
    let r = remote.clone();
    host.action("fork.remote.next_display", move |_| r.next_monitor());
    let r = remote.clone();
    host.action("fork.remote.reconnect", move |_| r.reconnect());
    let r = remote.clone();
    host.action("fork.remote.stage", move |args| {
        let side = |name| args.field(name).and_then(Value::as_f64).unwrap_or(0.);
        r.stage(side("w"), side("h"));
    });
    let r = remote.clone();
    host.action("fork.remote.fit", move |_| r.fit());
    let r = remote.clone();
    host.action("fork.remote.disconnect", move |_| {
        r.shut();
        close();
    });
    remote.list();
    (remote, woke)
}

/// The main window's side: the remote control windows it opened, by device.
struct Remotes {
    windows: WindowFactory,
    open: RefCell<HashMap<String, WindowHandle>>,
    choices: Choices,
    /// `fork.remote.choices`, the main window's.
    told: Shared,
}

impl Remotes {
    fn open(self: &Rc<Self>, device: String, name: String, here: bool) {
        if let Some(window) = self.open.borrow().get(&device) {
            window.set_visible(true);
            window.request_focus();
            return;
        }
        let options = WindowOptions {
            title: format!("{name} \u{2014} Remote control"),
            width: SIZE.0,
            height: SIZE.1,
            min_size: Some(MIN_SIZE),
            ..Default::default()
        };
        let (weak, key, at) = (Rc::downgrade(self), device.clone(), device.clone());
        let window = self.windows.open(options, move |cx| {
            let Some(remotes) = weak.upgrade() else { return };
            let host = window_host(cx);
            let window = cx.window.clone();
            let told = Rc::downgrade(&remotes);
            let (remote, mut woke) = remote_on(
                &host,
                remotes.choices.endpoint.clone(),
                device.clone(),
                name.clone(),
                here,
                Box::new(move || {
                    if let Some(remotes) = told.upgrade() {
                        remotes.told.set(remotes.choices.told());
                    }
                }),
                Box::new(move || window.close()),
            );
            let heard = remote.clone();
            cx.tasks.spawn(async move {
                while woke.recv().await.is_some() {
                    heard.drain();
                }
            });
            crate::serve_sheet(cx, host, "remote_control.luau", false);
            let (weak, key) = (Rc::downgrade(&remotes), key.clone());
            cx.on_closed(move || {
                remote.shut();
                if let Some(remotes) = weak.upgrade() {
                    remotes.open.borrow_mut().remove(&key);
                }
            });
        });
        self.open.borrow_mut().insert(at, window);
    }
}

/// The window's scripts: `ui/remote_control.luau`, with a window's own
/// (its look, full screen, closing) and nothing of the main window's.
fn window_host(cx: &mut WindowContext) -> ScriptHost {
    let host = ScriptHost::new(&cx.ui.runtime, crate::ui_dir().join("remote_control.luau")).app_id(crate::APP_ID);
    host.window_zoom(&cx.ui);
    host.window_size(cx.viewport.clone());
    let transition = cx.full_screen_transition.clone();
    host.window_full_screen(cx.window_info.fullscreen.clone(), move || {
        transition.get().map(|transition| match transition {
            zgx_desktop::FullScreenTransition::Entering(duration) => (true, duration.as_secs_f64()),
            zgx_desktop::FullScreenTransition::Leaving(duration) => (false, duration.as_secs_f64()),
        })
    });
    host.shared("platform", std::env::consts::OS);
    crate::transparency::install(cx, &host);
    let window = cx.window.clone();
    host.action("appearance", move |value| {
        crate::set_appearance(
            &window,
            match value {
                Value::Bool(dark) => Some(dark),
                _ => None,
            },
        )
    });
    let window = cx.window.clone();
    host.action("window.full_screen", move |on| window.set_fullscreen(matches!(on, Value::Bool(true))));
    host
}

/// The main window's actions: a device's window opened, its remembered
/// display forgotten.
pub fn install(cx: &mut WindowContext, host: &ScriptHost, endpoint: Endpoint) {
    let choices = Choices { endpoint };
    let told = host.shared("fork.remote.choices", choices.told());
    let remotes = Rc::new(Remotes { windows: cx.windows.clone(), open: RefCell::default(), told: told.clone(), choices: choices.clone() });
    let opening = remotes.clone();
    actions(host, choices, told, move |device, name, here| opening.open(device, name, here));
    // The main window gone, theirs go too: none is left with no way back
    // to it.
    cx.on_closed(move || {
        for (_, window) in remotes.open.borrow_mut().drain() {
            window.close();
        }
    });
}

/// `install`'s actions, with what opens a device's window left to the
/// caller (a window; a test, a note of what was asked).
fn actions(host: &ScriptHost, choices: Choices, told: Shared, open: impl Fn(String, String, bool) + 'static) {
    let open = Rc::new(open);
    let (opening, shown) = (choices.clone(), told.clone());
    host.async_action("fork.remote.open", move |args| {
        let (choices, told, open, args) = (opening.clone(), shown.clone(), open.clone(), value_json(&args));
        async move {
            preview::refuse("fork.remote.open")?;
            let device = args["device"].as_str().filter(|device| !device.is_empty()).ok_or("failed")?;
            // (The file may have changed under another window: what it
            // says now.)
            told.set(choices.told());
            open(device.to_string(), plain(args["name"].as_str().unwrap_or_default()), args["here"].as_bool() == Some(true));
            Ok(Value::Nil)
        }
    });
    host.async_action("fork.remote.forget", move |args| {
        let (choices, told, args) = (choices.clone(), told.clone(), value_json(&args));
        async move {
            preview::refuse("fork.remote.forget")?;
            let device = args["device"].as_str().ok_or("failed")?;
            let done = choices.set(device, None);
            told.set(choices.told());
            done.map(|()| Value::Nil).map_err(|()| "failed".to_string())
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeron_proto::screen::ScreenCapability;

    fn monitor(id: u32, is_default: bool) -> ScreenDisplay {
        ScreenDisplay { id, width: 1512, height: 982, is_default, is_virtual: false }
    }

    fn listed(displays: Vec<ScreenDisplay>, virtual_displays: bool) -> ListDisplaysResult {
        let count = displays.len() as u32;
        ListDisplaysResult { displays, capability: ScreenCapability::granted(count), virtual_displays, fitted_mirror: false }
    }

    fn fitting(displays: Vec<ScreenDisplay>) -> ListDisplaysResult {
        ListDisplaysResult { fitted_mirror: true, ..listed(displays, true) }
    }

    #[test]
    fn remote_screen_offers_a_fitted_mirror_only_where_the_host_can() {
        use DisplayChoice::{Mirror, MirrorFitted, NewDisplay};
        let fitted = fitting(vec![monitor(1, true)]);
        assert_eq!(display_choices(&fitted), vec![Mirror, MirrorFitted, NewDisplay]);
        assert_eq!(plan_display(&fitted, None), DisplayPlan::Ask);
        assert_eq!(plan_display(&fitted, Some(MirrorFitted)), DisplayPlan::Use(MirrorFitted));

        // A host from before fitted mirrors: remembered, but not offered, so ask.
        let older = listed(vec![monitor(1, true)], true);
        assert_eq!(display_choices(&older), vec![Mirror, NewDisplay]);
        assert_eq!(plan_display(&older, Some(MirrorFitted)), DisplayPlan::Ask);
        // No virtual displays at all: mirror. Headless: a new display.
        assert_eq!(plan_display(&listed(vec![monitor(1, true)], false), Some(MirrorFitted)), DisplayPlan::Use(Mirror));
        assert_eq!(plan_display(&listed(Vec::new(), true), Some(MirrorFitted)), DisplayPlan::Use(NewDisplay));
    }

    #[test]
    fn remote_screen_fitted_mirror_targets_the_chosen_monitor() {
        let mut session = RemoteSession::default();
        assert_eq!(
            session.listed(Ok(fitting(vec![monitor(2, false), monitor(1, true)])), Some(DisplayChoice::MirrorFitted)),
            Some(DisplayChoice::MirrorFitted)
        );
        assert!(session.can_fit_mirror);
        let viewport = ScreenViewport::desktop(1280, 764);
        assert_eq!(session.target(viewport), ShareTarget::FittedMirror(viewport, Some(1)));
        // Only plain mirroring cycles monitors.
        assert!(!session.next_monitor());
        session.decide(DisplayChoice::NewDisplay);
        assert_eq!(session.target(viewport), ShareTarget::NewDisplay(viewport));
    }

    #[test]
    fn remote_screen_display_plan_matches_the_ios_rule() {
        use DisplayChoice::{Mirror, NewDisplay};
        // A host that can't make displays mirrors, whatever was remembered.
        assert_eq!(plan_display(&listed(vec![monitor(1, true)], false), Some(NewDisplay)), DisplayPlan::Use(Mirror));
        // Headless: nothing to mirror. The share's own display doesn't count.
        let made = ScreenDisplay { is_virtual: true, ..monitor(9, false) };
        assert_eq!(plan_display(&listed(vec![made], true), Some(Mirror)), DisplayPlan::Use(NewDisplay));
        // Both possible: what was remembered, else ask.
        let both = listed(vec![monitor(1, true)], true);
        assert_eq!(plan_display(&both, None), DisplayPlan::Ask);
        assert_eq!(plan_display(&both, Some(Mirror)), DisplayPlan::Use(Mirror));
        assert_eq!(plan_display(&both, Some(NewDisplay)), DisplayPlan::Use(NewDisplay));
    }

    #[test]
    fn remote_screen_session_lists_then_asks_then_starts() {
        let mut session = RemoteSession::default();
        assert_eq!(session.phase, RemotePhase::Listing);
        let both = listed(vec![monitor(2, false), monitor(1, true)], true);
        assert_eq!(session.listed(Ok(both), None), None);
        assert_eq!(session.phase, RemotePhase::Choosing);
        assert_eq!(session.monitors.iter().map(|m| m.id).collect::<Vec<_>>(), vec![1, 2], "default monitor first");
        let viewport = ScreenViewport::desktop(1280, 764);
        session.decide(DisplayChoice::NewDisplay);
        assert_eq!(session.phase, RemotePhase::Sharing);
        assert_eq!(session.target(viewport), ShareTarget::NewDisplay(viewport));
        // Switching to mirror picks the default monitor, then cycles.
        session.decide(DisplayChoice::Mirror);
        assert_eq!(session.target(viewport), ShareTarget::Monitor(1));
        assert!(session.next_monitor());
        assert_eq!(session.target(viewport), ShareTarget::Monitor(2));
        assert!(session.next_monitor());
        assert_eq!(session.target(viewport), ShareTarget::Monitor(1));
        // The host hangs up: the window waits to reconnect to the same thing.
        session.ended();
        assert_eq!(session.phase, RemotePhase::Ended);
        assert!(session.reconnect());
        assert_eq!(session.phase, RemotePhase::Sharing);
        assert_eq!(session.target(viewport), ShareTarget::Monitor(1));
    }

    #[test]
    fn remote_screen_session_explains_hosts_it_cannot_show() {
        let mut session = RemoteSession::default();
        let off = format!("failed: {}", zeron_proto::screen::SHARING_OFF_ERROR);
        assert_eq!(session.listed(Err(off), None), None);
        assert_eq!(session.phase, RemotePhase::Unavailable(Note::Code("sharing_off")));

        let mut session = RemoteSession::default();
        let denied = ListDisplaysResult { displays: Vec::new(), capability: ScreenCapability::denied(), virtual_displays: false, fitted_mirror: false };
        assert_eq!(session.listed(Ok(denied), None), None);
        assert_eq!(session.phase, RemotePhase::Unavailable(Note::Code("permission_host")));

        // A host from before ListDisplays: mirror whatever it shares.
        let mut session = RemoteSession::default();
        assert_eq!(session.listed(Err("unknown method: ListDisplays".into()), None), Some(DisplayChoice::Mirror));
        assert_eq!(session.target(ScreenViewport::desktop(1, 1)), ShareTarget::Default);
        // Not ended, so nothing to reconnect.
        assert!(!session.reconnect());
    }

    #[test]
    fn remote_screen_viewport_reports_whole_new_sizes_once() {
        let mut viewport = ViewportTracker::default();
        assert_eq!(viewport.due(), None, "nothing laid out yet");
        assert!(viewport.observe(1280.4, 763.6));
        assert_eq!(viewport.current(), Some(ScreenViewport::desktop(1280, 764)));
        assert!(!viewport.observe(1280.2, 764.0), "same whole size");
        assert!(!viewport.observe(0.0, 764.0), "collapsed");
        viewport.sent(ScreenViewport::desktop(1280, 764));
        assert_eq!(viewport.due(), None, "the host already has it");
        // A drag-resize: many sizes, one refit to the last.
        assert!(viewport.observe(1300.0, 764.0));
        assert!(viewport.observe(1440.0, 900.0));
        assert_eq!(viewport.due(), Some(ScreenViewport::desktop(1440, 900)));
        assert_eq!(viewport.due(), None);
    }

    #[test]
    fn remote_screen_link_quality_reads_rtt_and_loss() {
        let stats = |rtt_ms: Option<u64>, complete, dropped| Link { rtt_micros: rtt_ms.map(|ms| ms * 1000), frames_complete: complete, frames_dropped: dropped };
        assert_eq!(link_quality(&stats(Some(8), 60, 0)), LinkQuality::Good);
        assert_eq!(link_quality(&stats(None, 60, 0)), LinkQuality::Good);
        assert_eq!(link_quality(&stats(Some(80), 60, 0)), LinkQuality::Fair);
        assert_eq!(link_quality(&stats(Some(8), 54, 6)), LinkQuality::Poor);
        assert_eq!(link_quality(&stats(Some(300), 60, 0)), LinkQuality::Poor);
        assert_eq!(link_quality(&stats(Some(8), 0, 0)), LinkQuality::Good);
    }

    /// What is remembered is the old desktop's own key in the engine's
    /// settings file, beside whatever else the file holds; a choice this
    /// build doesn't know is left there, and reads as none.
    #[test]
    fn a_display_is_remembered_by_device_in_the_engine_s_settings() {
        let dir = std::env::temp_dir().join(format!("zgx-remote-choices-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ui-settings.json");
        std::fs::write(&path, r#"{ "notificationsEnabled": false, "screenDisplayChoices": { "old": "somethingElse" } }"#).unwrap();
        let at = dir.clone();
        let choices = Choices { endpoint: Rc::new(move || Some((1, at.clone()))) };
        assert_eq!(choices.of("mini"), None);
        assert_eq!(choices.of("old"), None);
        choices.set("mini", Some(DisplayChoice::NewDisplay)).unwrap();
        assert_eq!(choices.of("mini"), Some(DisplayChoice::NewDisplay));
        let kept: Json = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(kept, json!({ "notificationsEnabled": false, "screenDisplayChoices": { "old": "somethingElse", "mini": "newDisplay" } }));
        assert_eq!(value_json(&choices.told()), json!({ "mini": "newDisplay" }));
        choices.set("mini", None).unwrap();
        assert_eq!(choices.of("mini"), None);
        // No engine, nowhere to keep one: said, not dropped silently.
        let nowhere = Choices { endpoint: Rc::new(|| None) };
        assert_eq!(nowhere.set("mini", Some(DisplayChoice::Mirror)), Err(()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A template still in preview opens no one's desktop and forgets
    /// nothing: the real actions, as installed, reject with the preview's
    /// words before anything is asked. Kept, they go through.
    #[test]
    fn a_preview_can_t_open_remote_control_or_forget_a_display() {
        use crate::plugins::preview::{self, Preview};
        use zgx_script::testing::TestApp;
        let script = r#"
local out = ui.state("out", "")
local function say(name)
	return function(e)
		out:set(out:peek() .. name .. ":" .. tostring(e) .. "|")
	end
end
ui.call("fork.remote.open", { device = "mini", name = "Studio Mini" }):after(say("open ok"), say("open"))
ui.call("fork.remote.forget", { device = "mini" }):after(say("forget ok"), say("forget"))
return ui.column { ui.text { id = "out", function() return out:get() end } }
"#;
        let dir = std::env::temp_dir().join(format!("zgx-remote-preview-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ui-settings.json"), r#"{ "screenDisplayChoices": { "mini": "mirror" } }"#).unwrap();
        let opened: Rc<RefCell<Vec<(String, String, bool)>>> = Rc::default();
        let app = |dir: PathBuf, opened: Rc<RefCell<Vec<(String, String, bool)>>>| {
            TestApp::new(move |runtime| {
                let host = ScriptHost::inline(runtime, "app", script.to_string());
                let choices = Choices { endpoint: Rc::new(move || Some((1, dir.clone()))) };
                let told = host.shared("fork.remote.choices", choices.told());
                actions(&host, choices, told, move |device, name, here| opened.borrow_mut().push((device, name, here)));
                host
            })
        };
        let at = Choices { endpoint: Rc::new({
            let dir = dir.clone();
            move || Some((1, dir.clone()))
        }) };

        preview::set(Some(Preview { id: "agent".into(), name: "Sleek".into() }));
        let mut refused = app(dir.clone(), opened.clone());
        let answered = refused.wait_until(|app| app.text("out").matches('|').count() == 2);
        let said = refused.text("out");
        preview::set(None);
        assert!(answered, "{said} {:?}", refused.error());
        assert_eq!(said.matches("Sleek is a preview").count(), 2, "{said}");
        assert!(opened.borrow().is_empty());
        assert_eq!(at.of("mini"), Some(DisplayChoice::Mirror));

        let mut kept = app(dir.clone(), opened.clone());
        assert!(kept.wait_until(|app| app.text("out").matches('|').count() == 2), "{}", kept.text("out"));
        assert_eq!(kept.text("out").matches(" ok:").count(), 2, "{}", kept.text("out"));
        assert_eq!(*opened.borrow(), vec![("mini".to_string(), "Studio Mini".to_string(), false)]);
        assert_eq!(at.of("mini"), None);
        assert_eq!(kept.error(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What the window's scripts are told, shown as text for the tests.
    #[cfg(target_os = "macos")]
    const WINDOW: &str = r#"
local session = ui.shared("fork.remote", nil)
local views = ui.shared("fork.screen.views", {})
local function of(name)
	return function()
		local s = session:get()
		return if s then tostring(s[name]) else ""
	end
end
local function view(name)
	return function()
		local v = views:get().remote
		return if v then tostring(v[name]) else ""
	end
end
local function button(id, run)
	return ui.button { id = id, on_click = run, id }
end
return ui.column {
	ui.text { id = "phase", of("phase") },
	ui.text { id = "choice", of("choice") },
	ui.text { id = "choices", function()
		local s = session:get()
		return if s then table.concat(s.choices, ",") else ""
	end },
	ui.text { id = "can_choose", of("can_choose") },
	ui.text { id = "live", view("live") },
	ui.text { id = "display", function()
		local v = views:get().remote
		return if v and v.display then `{v.display.width}x{v.display.height}` else ""
	end },
	ui.text { id = "quality", function()
		local v = views:get().remote
		return if v and v.link then v.link.quality else ""
	end },
	-- (Side by side: a test host's window is short.)
	ui.row {
	button("stage", function() ui.invoke("fork.remote.stage", { w = 1024, h = 700 }) end),
	button("new", function() ui.invoke("fork.remote.choose", { choice = "newDisplay", remember = true }) end),
	button("grow", function()
		ui.invoke("fork.remote.stage", { w = 1300, h = 800 })
		ui.invoke("fork.remote.stage", { w = 1440, h = 900 })
	end),
	button("fit", function() ui.invoke("fork.remote.fit") end),
	button("mirror", function() ui.invoke("fork.remote.switch", { choice = "mirror" }) end),
	button("disconnect", function() ui.invoke("fork.remote.disconnect") end),
	},
}
"#;

    /// A window's share on a test host, against the engine at `port`.
    #[cfg(target_os = "macos")]
    #[allow(clippy::type_complexity)]
    fn window(port: u16, dir: PathBuf) -> (zgx_script::testing::TestApp, Rc<Remote>, zgx::task::LatestReceiver<()>, Rc<Cell<u32>>, Rc<Cell<u32>>) {
        let made: Rc<RefCell<Option<(Rc<Remote>, zgx::task::LatestReceiver<()>)>>> = Rc::default();
        let (remembered, closed) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
        let (slot, on_remembered, on_closed) = (made.clone(), remembered.clone(), closed.clone());
        let app = zgx_script::testing::TestApp::new(move |runtime| {
            let host = ScriptHost::inline(runtime, "app", WINDOW.to_string());
            let dir = dir.clone();
            let (on_remembered, on_closed) = (on_remembered.clone(), on_closed.clone());
            *slot.borrow_mut() = Some(remote_on(
                &host,
                Rc::new(move || Some((port, dir.clone()))),
                "mini".into(),
                "Studio Mini".into(),
                false,
                Box::new(move || on_remembered.set(on_remembered.get() + 1)),
                Box::new(move || on_closed.set(on_closed.get() + 1)),
            ));
            host
        });
        let (remote, woke) = made.borrow_mut().take().unwrap();
        (app, remote, woke, remembered, closed)
    }

    #[cfg(target_os = "macos")]
    fn one_monitor_and_displays() -> Json {
        serde_json::to_value(listed(vec![monitor(1, true)], true)).unwrap()
    }

    /// A window, start to end, against an engine that answers as the real
    /// one does (short of a screen): it asks the host for its displays,
    /// asks the person, starts a display the size of its stage and
    /// remembers the choice; the display follows the stage once, to its
    /// last size; the toolbar switches to the monitor; Disconnect leaves
    /// nothing running on the host.
    #[cfg(target_os = "macos")]
    #[test]
    fn remote_screen_window_asks_then_starts_a_new_display_follows_its_size_and_ends() {
        use super::super::live::fake::{engine_listing, heard, items, started};
        let (port, dir, requests) = engine_listing(started(), items(1), one_monitor_and_displays());
        let (mut app, remote, _woke, remembered, closed) = window(port, dir.clone());
        let until = |app: &mut zgx_script::testing::TestApp, id: &str, is: &str| {
            let ok = app.wait_until(|app| {
                remote.drain();
                app.text(id) == is
            });
            assert!(ok, "#{id} is {:?}, not {is:?} ({:?})", app.text(id), app.error());
        };
        let choices = Choices { endpoint: Rc::new({
            let dir = dir.clone();
            move || Some((port, dir.clone()))
        }) };

        // The host is asked what it has, by its id, and the person which.
        until(&mut app, "phase", "choosing");
        assert_eq!(heard(&requests, "ListDisplays"), json!({ "targetDeviceId": "mini" }));
        assert_eq!(app.text("choices"), "mirror,newDisplay");
        assert!(requests.try_recv().is_err(), "nothing starts before the answer");

        // A new display, remembered: the size of the stage, as a desktop.
        app.click("stage");
        app.click("new");
        until(&mut app, "live", "true");
        assert_eq!(
            heard(&requests, "StartScreenShare"),
            json!({ "targetDeviceId": "mini", "viewport": { "width": 1024, "height": 700, "desktop": true } })
        );
        assert_eq!((app.text("phase"), app.text("choice"), app.text("can_choose")), ("sharing".into(), "newDisplay".into(), "true".into()));
        assert_eq!((app.text("display"), app.text("quality")), ("1024x700".into(), "good".into()));
        assert_eq!(choices.of("mini"), Some(DisplayChoice::NewDisplay));
        assert_eq!(remembered.get(), 1);

        // Held still at the size asked for: nothing to refit. Dragged
        // through two sizes: one refit, to the last.
        app.click("fit");
        app.click("grow");
        app.click("fit");
        app.click("fit");
        assert_eq!(
            heard(&requests, "ResizeScreenDisplay"),
            json!({ "targetDeviceId": "mini", "sessionId": "host-1", "viewport": { "width": 1440, "height": 900, "desktop": true } })
        );

        // The toolbar, to the monitor: the display's share ends and the
        // monitor's starts, by its id, with no viewport.
        app.click("mirror");
        let mut between = Vec::new();
        let mirrored = loop {
            let Ok((method, params)) = requests.recv_timeout(Duration::from_secs(10)) else {
                panic!("the engine never heard the mirror start, only {between:?} (choice {:?})", app.text("choice"));
            };
            if method == "StartScreenShare" {
                break params;
            }
            between.push(method);
        };
        assert!(!between.iter().any(|method| method == "ResizeScreenDisplay"), "one refit only: {between:?}");
        assert_eq!(mirrored, json!({ "targetDeviceId": "mini", "displayId": 1 }));
        until(&mut app, "live", "true");
        assert_eq!((app.text("choice"), app.text("display")), ("mirror".into(), String::new()));

        // Disconnect: the window is told to close, and the host's share
        // is stopped by its id.
        app.click("disconnect");
        assert_eq!(closed.get(), 1);
        assert_eq!(heard(&requests, "StopScreenShare"), json!({ "targetDeviceId": "mini", "sessionId": "host-1" }));
        super::super::after_quit();
        assert_eq!(app.error(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A remembered mirror starts with no prompt, on the host's main
    /// monitor by its id; the window closed while it starts still ends the
    /// share on the host.
    #[cfg(target_os = "macos")]
    #[test]
    fn remote_screen_window_starts_a_remembered_mirror_and_closing_mid_start_stops_it() {
        use super::super::live::fake::{engine_listing, heard, items, started};
        let (port, dir, requests) = engine_listing(started(), items(1), one_monitor_and_displays());
        std::fs::write(dir.join("ui-settings.json"), r#"{ "screenDisplayChoices": { "mini": "mirror" } }"#).unwrap();
        let (mut app, remote, _woke, remembered, _closed) = window(port, dir.clone());
        let ok = app.wait_until(|app| {
            remote.drain();
            app.text("phase") == "sharing"
        });
        assert!(ok, "#phase is {:?} ({:?})", app.text("phase"), app.error());
        assert_eq!(heard(&requests, "ListDisplays"), json!({ "targetDeviceId": "mini" }));
        assert_eq!(heard(&requests, "StartScreenShare"), json!({ "targetDeviceId": "mini", "displayId": 1 }));
        assert_eq!(app.text("choice"), "mirror");
        assert_eq!(remembered.get(), 0);
        // The window closes.
        remote.shut();
        let stopped = heard(&requests, "StopScreenShare");
        assert_eq!(stopped["targetDeviceId"], "mini");
        super::super::after_quit();
        assert_eq!(app.error(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "macos")]
    fn one_monitor_that_fits() -> Json {
        serde_json::to_value(fitting(vec![monitor(1, true)])).unwrap()
    }

    /// A remembered fitted mirror on a host that can do it starts one the
    /// size of the window's stage, on the host's main monitor, and follows
    /// the stage as a made display does.
    #[cfg(target_os = "macos")]
    #[test]
    fn remote_screen_window_starts_a_remembered_fitted_mirror() {
        use super::super::live::fake::{engine_listing, heard, items, started};
        let (port, dir, requests) = engine_listing(started(), items(1), one_monitor_that_fits());
        std::fs::write(dir.join("ui-settings.json"), r#"{ "screenDisplayChoices": { "mini": "mirrorFitted" } }"#).unwrap();
        let (mut app, remote, _woke, _remembered, _closed) = window(port, dir.clone());
        let ok = app.wait_until(|app| {
            remote.drain();
            app.text("live") == "true"
        });
        assert!(ok, "#live is {:?} ({:?})", app.text("live"), app.error());
        assert_eq!(
            heard(&requests, "StartScreenShare"),
            json!({ "targetDeviceId": "mini", "displayId": 1, "fitPhysical": true, "viewport": { "width": 1280, "height": 760, "desktop": true } })
        );
        assert_eq!((app.text("choice"), app.text("choices")), ("mirrorFitted".into(), "mirror,mirrorFitted,newDisplay".into()));
        assert_eq!(app.text("display"), "1280x760");
        app.click("grow");
        app.click("fit");
        assert_eq!(
            heard(&requests, "ResizeScreenDisplay"),
            json!({ "targetDeviceId": "mini", "sessionId": "host-1", "viewport": { "width": 1440, "height": 900, "desktop": true } })
        );
        remote.shut();
        assert_eq!(heard(&requests, "StopScreenShare"), json!({ "targetDeviceId": "mini", "sessionId": "host-1" }));
        super::super::after_quit();
        assert_eq!(app.error(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Remembered where it worked, on a host that no longer can: ask, and
    /// start nothing.
    #[cfg(target_os = "macos")]
    #[test]
    fn remote_screen_window_asks_when_a_fitted_mirror_is_gone() {
        use super::super::live::fake::{engine_listing, heard, items, started};
        let (port, dir, requests) = engine_listing(started(), items(1), one_monitor_and_displays());
        std::fs::write(dir.join("ui-settings.json"), r#"{ "screenDisplayChoices": { "mini": "mirrorFitted" } }"#).unwrap();
        let (mut app, remote, _woke, _remembered, _closed) = window(port, dir.clone());
        let ok = app.wait_until(|app| {
            remote.drain();
            app.text("phase") == "choosing"
        });
        assert!(ok, "#phase is {:?} ({:?})", app.text("phase"), app.error());
        assert_eq!(heard(&requests, "ListDisplays"), json!({ "targetDeviceId": "mini" }));
        assert_eq!(app.text("choices"), "mirror,newDisplay");
        assert!(!remote.session.borrow().can_fit_mirror);
        app.frames(5);
        assert!(requests.try_recv().is_err(), "nothing starts before the answer");
        remote.shut();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The window's own scripts (ui/remote_control.luau, as the window
    /// loads them) on its share, against that engine: they ask which
    /// display, start the one picked at the stage's size, say how the link
    /// is, switch from the toolbar and end the share on Disconnect.
    #[cfg(target_os = "macos")]
    #[test]
    fn remote_screen_window_s_own_scripts_ask_start_switch_and_end_a_share() {
        use super::super::live::fake::{engine_listing, heard, items, started};
        let (port, dir, requests) = engine_listing(started(), items(1), one_monitor_that_fits());
        let made: Rc<RefCell<Option<(Rc<Remote>, zgx::task::LatestReceiver<()>)>>> = Rc::default();
        let closed = Rc::new(Cell::new(0));
        let (slot, on_closed, at) = (made.clone(), closed.clone(), dir.clone());
        let mut app = zgx_script::testing::TestApp::new(move |runtime| {
            let host = ScriptHost::new(runtime, crate::ui_dir().join("remote_control.luau"));
            // (What the window answers and a test host doesn't.)
            host.action("appearance", |_| {});
            host.action("window.full_screen", |_| {});
            let (at, on_closed) = (at.clone(), on_closed.clone());
            *slot.borrow_mut() = Some(remote_on(
                &host,
                Rc::new(move || Some((port, at.clone()))),
                "mini".into(),
                "Studio Mini".into(),
                false,
                Box::new(|| {}),
                Box::new(move || on_closed.set(on_closed.get() + 1)),
            ));
            host
        });
        let (remote, _woke) = made.borrow_mut().take().unwrap();
        app.ui.scene.borrow_mut().resize(1280., 800.);
        let until = |app: &mut zgx_script::testing::TestApp, what: &str, ok: &dyn Fn(&str) -> bool| {
            let done = app.wait_until(|app| {
                remote.drain();
                ok(&app.text("remote-status"))
            });
            assert!(done, "{what}: the toolbar says {:?} ({:?})", app.text("remote-status"), app.error());
        };

        until(&mut app, "the prompt", &|line| line == "Choose a display");
        assert_eq!(app.text("remote-name"), "Studio Mini");
        assert!(app.find("remote-choose-mirror").is_some() && app.find("remote-choose-new").is_some());

        // The host's own desktop, in the stage's shape: the window less its
        // toolbar.
        app.click("remote-choose-mirror-fitted");
        until(&mut app, "live", &|line| line == "Good · 12 ms · 1280×764");
        assert_eq!(
            heard(&requests, "StartScreenShare"),
            json!({ "targetDeviceId": "mini", "displayId": 1, "fitPhysical": true, "viewport": { "width": 1280, "height": 764, "desktop": true } })
        );
        assert!(app.find("remote-picture").is_some());

        // The toolbar, to a display of its own.
        app.click("remote-new-display");
        assert_eq!(
            heard(&requests, "StartScreenShare"),
            json!({ "targetDeviceId": "mini", "viewport": { "width": 1280, "height": 764, "desktop": true } })
        );
        until(&mut app, "live again", &|line| line == "Good · 12 ms · 1280×764");

        app.click("remote-disconnect");
        assert_eq!(closed.get(), 1);
        assert_eq!(heard(&requests, "StopScreenShare"), json!({ "targetDeviceId": "mini", "sessionId": "host-1" }));
        super::super::after_quit();
        assert_eq!(app.error(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

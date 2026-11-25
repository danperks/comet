//! Forge (sound-pack): the Cuelume sound pack (the fleet's GPUI app's
//! `crates/ui/src/cuelume.rs`). Interface cues (a tick as the pointer moves
//! over a menu's rows, a press and a release on a primary or danger button,
//! a switch's toggle, a new session's arrival) and Cuelume's versions of the
//! three session chimes.
//!
//! ```text
//! invoke  sound.cue    name                    an interface cue: "tick",
//!                                              "press", "release", "toggle",
//!                                              "arrival"
//! invoke  sound.pack   { cuelume, interface }  Settings → Notifications'
//!                                              two switches, as they stand
//! ```
//!
//! - WAVs in `sounds/cuelume/`, rendered offline from Cuelume 0.2.2 (MIT,
//!   © Daniel Belyi, https://github.com/Danilaa1/cuelume; the notice is in
//!   THIRD_PARTY_NOTICES.md).
//! - On a Mac a cue plays in the System Sound server, as every sound here
//!   does (src/system_sound.rs says why never in this process: the GPUI
//!   app's retained `NSSound` takes the audio assertion that can deadlock
//!   macOS against an agent's `exec`). The server opens each cue once, the
//!   first time it's wanted, from a file written once; a cue after that is
//!   one message to it from a thread of its own, never the window's, and
//!   nothing is waited for. That is what makes a tick a hover cheap.
//! - Elsewhere a cue goes the chimes' way (`settings::play`), on a thread.
//! - A menu's ticks come at most one every 150 ms, app-wide (Cuelume's own
//!   repeat guard), so sweeping a menu stays quiet.
//! - `ZERON_DISABLE_SOUND` silences all of it, the stock chimes too.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use zgx_script::{ScriptHost, Value};

const DISABLE_ENV: &str = "ZERON_DISABLE_SOUND";
/// The least time between two ticks.
pub(crate) const HOVER_THROTTLE: Duration = Duration::from_millis(150);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Cue {
    Tick,
    Press,
    Release,
    Toggle,
    Arrival,
    Success,
    Ready,
    Error,
}

impl Cue {
    #[cfg(test)]
    pub(crate) const ALL: [Cue; 8] =
        [Cue::Tick, Cue::Press, Cue::Release, Cue::Toggle, Cue::Arrival, Cue::Success, Cue::Ready, Cue::Error];

    /// Its file's name, and what `sound.cue` calls it.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Cue::Tick => "tick",
            Cue::Press => "press",
            Cue::Release => "release",
            Cue::Toggle => "toggle",
            Cue::Arrival => "arrival",
            Cue::Success => "success",
            Cue::Ready => "ready",
            Cue::Error => "error",
        }
    }

    pub(crate) fn bytes(self) -> &'static [u8] {
        match self {
            Cue::Tick => include_bytes!("../sounds/cuelume/tick.wav"),
            Cue::Press => include_bytes!("../sounds/cuelume/press.wav"),
            Cue::Release => include_bytes!("../sounds/cuelume/release.wav"),
            Cue::Toggle => include_bytes!("../sounds/cuelume/toggle.wav"),
            Cue::Arrival => include_bytes!("../sounds/cuelume/arrival.wav"),
            Cue::Success => include_bytes!("../sounds/cuelume/success.wav"),
            Cue::Ready => include_bytes!("../sounds/cuelume/ready.wav"),
            Cue::Error => include_bytes!("../sounds/cuelume/error.wav"),
        }
    }

    /// The interface cue `sound.cue` names. (The chimes' three aren't a
    /// script's to play this way: `sound.play` has their switches.)
    fn interface(name: &str) -> Option<Cue> {
        [Cue::Tick, Cue::Press, Cue::Release, Cue::Toggle, Cue::Arrival].into_iter().find(|cue| cue.name() == name)
    }

    /// Cuelume's version of a session chime (`sound.play`'s kinds).
    fn for_session(kind: &str) -> Option<Cue> {
        match kind {
            "done" => Some(Cue::Success),
            "request" => Some(Cue::Ready),
            "attention" => Some(Cue::Error),
            _ => None,
        }
    }
}

/// Settings → Notifications' two switches (on until said otherwise, as the
/// GPUI app's `cuelumeSounds` and `interfaceSounds`), and the last tick.
pub(crate) struct Pack {
    cuelume: AtomicBool,
    interface: AtomicBool,
    last_hover: Mutex<Option<Instant>>,
}

/// What a session's chime comes to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Chime {
    /// The pack is off: the stock chime, the caller's to play.
    Stock,
    /// Cuelume's.
    Cue(Cue),
    /// Nothing sounds.
    Silent,
}

impl Pack {
    pub(crate) const fn new() -> Self {
        Self { cuelume: AtomicBool::new(true), interface: AtomicBool::new(true), last_hover: Mutex::new(None) }
    }

    pub(crate) fn configure(&self, cuelume: bool, interface: bool) {
        self.cuelume.store(cuelume, Ordering::Relaxed);
        self.interface.store(interface, Ordering::Relaxed);
    }

    /// The interface cue `name` asks for at `now`, if it sounds: interface
    /// sounds on, nothing silenced, and a tick only [`HOVER_THROTTLE`] after
    /// the last.
    pub(crate) fn interface_cue(&self, name: &str, now: Instant, silenced: bool) -> Option<Cue> {
        let cue = Cue::interface(name)?;
        if silenced || !self.interface.load(Ordering::Relaxed) {
            return None;
        }
        if cue == Cue::Tick && !self.hover_gate(now) {
            return None;
        }
        Some(cue)
    }

    /// What the session chime `kind` comes to.
    pub(crate) fn session_chime(&self, kind: &str, silenced: bool) -> Chime {
        if silenced {
            return Chime::Silent;
        }
        match Cue::for_session(kind) {
            Some(cue) if self.cuelume.load(Ordering::Relaxed) => Chime::Cue(cue),
            _ => Chime::Stock,
        }
    }

    fn hover_gate(&self, now: Instant) -> bool {
        let Ok(mut last) = self.last_hover.lock() else {
            return false;
        };
        if last.is_some_and(|at| now.saturating_duration_since(at) < HOVER_THROTTLE) {
            return false;
        }
        *last = Some(now);
        true
    }
}

static PACK: Pack = Pack::new();

/// Whether `ZERON_DISABLE_SOUND` silences this run.
pub(crate) fn silenced() -> bool {
    std::env::var_os(DISABLE_ENV).is_some()
}

pub fn install(host: &ScriptHost) {
    host.action("sound.cue", |name| {
        if let Value::Str(name) = &name
            && let Some(cue) = PACK.interface_cue(name, Instant::now(), silenced())
        {
            play(cue);
        }
    });
    host.action("sound.pack", |args| {
        let flag = |field: &str| !matches!(args.field(field), Some(Value::Bool(false)));
        PACK.configure(flag("cuelume"), flag("interface"));
    });
}

/// A session's chime `kind`, for `sound.play` (src/settings.rs): played
/// here, or silenced, and true; false leaves the stock chime to the caller.
pub(crate) fn play_session(kind: &str) -> bool {
    match PACK.session_chime(kind, silenced()) {
        Chime::Stock => false,
        Chime::Silent => true,
        Chime::Cue(cue) => {
            play(cue);
            true
        }
    }
}

/// `cue`, now; nothing waited for.
fn play(cue: Cue) {
    #[cfg(test)]
    let _ = cue;
    #[cfg(all(not(test), target_os = "macos"))]
    macos::play(cue);
    #[cfg(all(not(test), not(target_os = "macos")))]
    std::thread::spawn(move || crate::settings::play(cue.bytes()));
}

/// Where the cues' files are kept for the sound server: one folder for
/// every run (eight small files, each written once and again only if it
/// isn't the cue it should be), so nothing piles up in the temp folder.
#[cfg(target_os = "macos")]
fn cue_file(dir: &std::path::Path, cue: Cue) -> Option<std::path::PathBuf> {
    let path = dir.join(format!("{}.wav", cue.name()));
    let data = cue.bytes();
    if std::fs::read(&path).is_ok_and(|kept| kept == data) {
        return Some(path);
    }
    std::fs::create_dir_all(dir).ok()?;
    // (Whole, then moved into place: another window's run may be reading.)
    let next = dir.join(format!("{}.wav.{}", cue.name(), std::process::id()));
    std::fs::write(&next, data).ok()?;
    if std::fs::rename(&next, &path).is_err() {
        let _ = std::fs::remove_file(&next);
        return None;
    }
    Some(path)
}

#[cfg(target_os = "macos")]
fn cue_dir() -> std::path::PathBuf {
    std::env::temp_dir().join("zeron-zgx-cues")
}

#[cfg(all(not(test), target_os = "macos"))]
mod macos {
    use super::{Cue, cue_dir, cue_file};
    use crate::system_sound::{self, SystemSound};
    use std::collections::HashMap;
    use std::sync::OnceLock;
    use std::sync::mpsc::{self, Sender};

    /// The cues' thread: it keeps each sound the server has opened, for as
    /// long as the app runs, and starts the one it's sent.
    static PLAYER: OnceLock<Option<Sender<Cue>>> = OnceLock::new();

    pub(super) fn play(cue: Cue) {
        let player = PLAYER.get_or_init(|| {
            let (tx, rx) = mpsc::channel::<Cue>();
            let run = move || {
                let dir = cue_dir();
                let mut opened: HashMap<Cue, Option<SystemSound>> = HashMap::new();
                for cue in rx {
                    // (One that couldn't be opened isn't tried again each
                    // hover.)
                    let sound = opened.entry(cue).or_insert_with(|| {
                        let registered = cue_file(&dir, cue)
                            .ok_or_else(|| format!("couldn't write {}", cue.name()))
                            .and_then(|path| system_sound::register(&path));
                        registered.map_err(|error| eprintln!("zeron-zgx: sound: {}: {error}", cue.name())).ok()
                    });
                    if let Some(sound) = sound {
                        sound.start();
                    }
                }
            };
            match std::thread::Builder::new().name("cues".into()).spawn(run) {
                Ok(_) => Some(tx),
                Err(error) => {
                    eprintln!("zeron-zgx: sound: couldn't start the cues' thread: {error}");
                    None
                }
            }
        });
        if let Some(player) = player {
            let _ = player.send(cue);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_s_chime_is_cuelume_s_while_the_pack_is_on() {
        let pack = Pack::new();
        assert_eq!(pack.session_chime("done", false), Chime::Cue(Cue::Success));
        assert_eq!(pack.session_chime("request", false), Chime::Cue(Cue::Ready));
        assert_eq!(pack.session_chime("attention", false), Chime::Cue(Cue::Error));
        // Not a chime: the caller's to ignore, as before.
        assert_eq!(pack.session_chime("tick", false), Chime::Stock);
    }

    #[test]
    fn the_stock_chime_plays_while_the_pack_is_off() {
        let pack = Pack::new();
        pack.configure(false, true);
        for kind in ["done", "request", "attention"] {
            assert_eq!(pack.session_chime(kind, false), Chime::Stock);
        }
        // Interface cues have their own switch.
        assert_eq!(pack.interface_cue("press", Instant::now(), false), Some(Cue::Press));
    }

    #[test]
    fn interface_cues_follow_their_switch() {
        let pack = Pack::new();
        let now = Instant::now();
        for (name, cue) in [("press", Cue::Press), ("release", Cue::Release), ("toggle", Cue::Toggle), ("arrival", Cue::Arrival)] {
            assert_eq!(pack.interface_cue(name, now, false), Some(cue));
        }
        // The chimes' three, and anything else, aren't interface cues.
        for name in ["success", "ready", "error", "", "done"] {
            assert_eq!(pack.interface_cue(name, now, false), None);
        }
        pack.configure(true, false);
        for name in ["tick", "press", "release", "toggle", "arrival"] {
            assert_eq!(pack.interface_cue(name, now, false), None);
        }
        // The chimes stay Cuelume's.
        assert_eq!(pack.session_chime("done", false), Chime::Cue(Cue::Success));
    }

    #[test]
    fn hover_ticks_are_throttled() {
        let pack = Pack::new();
        let t0 = Instant::now();
        assert_eq!(pack.interface_cue("tick", t0, false), Some(Cue::Tick));
        assert_eq!(pack.interface_cue("tick", t0 + Duration::from_millis(149), false), None);
        // Only ticks: a press between two is heard, and doesn't reset them.
        assert_eq!(pack.interface_cue("press", t0 + Duration::from_millis(10), false), Some(Cue::Press));
        assert_eq!(pack.interface_cue("tick", t0 + HOVER_THROTTLE, false), Some(Cue::Tick));
        // A tick that isn't heard (the switch off) doesn't hold the next back.
        pack.configure(true, false);
        assert_eq!(pack.interface_cue("tick", t0 + Duration::from_secs(1), false), None);
        pack.configure(true, true);
        assert_eq!(pack.interface_cue("tick", t0 + Duration::from_millis(1001), false), Some(Cue::Tick));
    }

    #[test]
    fn zeron_disable_sound_silences_every_sound() {
        let pack = Pack::new();
        let now = Instant::now();
        for name in ["tick", "press", "release", "toggle", "arrival"] {
            assert_eq!(pack.interface_cue(name, now, true), None);
        }
        // The chimes too, whichever they'd have been: nothing is left to the
        // caller to play.
        assert_eq!(pack.session_chime("done", true), Chime::Silent);
        pack.configure(false, false);
        assert_eq!(pack.session_chime("done", true), Chime::Silent);
    }

    #[test]
    fn embedded_cues_are_wav() {
        for cue in Cue::ALL {
            let data = cue.bytes();
            assert!(data.len() > 200, "{cue:?} too small");
            assert_eq!(&data[..4], b"RIFF", "{cue:?}");
            assert_eq!(&data[8..12], b"WAVE", "{cue:?}");
        }
        // The cues a hover or a press plays are short: a fraction of a
        // second, 44.1 kHz mono 16-bit.
        for cue in [Cue::Tick, Cue::Press, Cue::Release, Cue::Toggle] {
            assert!(cue.bytes().len() < 20_000, "{cue:?}");
        }
    }

    /// Registering is everything short of sounding: the sound server opens
    /// every cue from the file it's kept in, and a file already there is
    /// left as it is (nothing written a hover).
    #[cfg(target_os = "macos")]
    #[test]
    fn every_cue_registers_with_the_system_sound_server_from_a_file_written_once() {
        let dir = tempfile::tempdir().unwrap();
        for cue in Cue::ALL {
            let path = cue_file(dir.path(), cue).unwrap_or_else(|| panic!("{cue:?}: no file"));
            assert_eq!(std::fs::read(&path).unwrap(), cue.bytes());
            let written = std::fs::metadata(&path).unwrap().modified().unwrap();
            crate::system_sound::register(&path).unwrap_or_else(|error| panic!("{cue:?}: {error}"));
            assert_eq!(cue_file(dir.path(), cue), Some(path.clone()));
            assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), written, "{cue:?} written again");
        }
        // One that isn't the cue it should be is written again.
        let tick = dir.path().join("tick.wav");
        std::fs::write(&tick, b"not a sound").unwrap();
        assert_eq!(cue_file(dir.path(), Cue::Tick), Some(tick.clone()));
        assert_eq!(std::fs::read(&tick).unwrap(), Cue::Tick.bytes());
        // Nothing else is left in the folder.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), Cue::ALL.len());
        assert!(cue_dir().ends_with("zeron-zgx-cues"));
    }
}

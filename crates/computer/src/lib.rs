//! Synthetic input and window inspection for macOS computer use.
//!
//! Coordinates here are global Quartz points — the same space
//! `zeron_capture::DesktopGeometry` maps screenshot pixels into. Callers are
//! expected to have done that mapping already; nothing in this crate guesses
//! which display a bare pixel belongs to.
//!
//! Every entry point blocks, because posting an event and waiting for the UI
//! to react is inherently a sequence of small sleeps. Run them off the async
//! executor.

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub mod keys;
pub use keys::{KeyChord, Modifier, parse_chord};

pub mod remote;
pub use remote::{RemoteInput, RemoteModifiers};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(not(target_os = "macos"))]
mod unsupported;

#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(not(target_os = "macos"))]
use unsupported as platform;

pub type Result<T> = std::result::Result<T, ComputerError>;

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum ComputerError {
    #[error("computer use is only supported on macOS")]
    Unsupported,
    #[error(
        "accessibility permission is denied: grant it in System Settings › Privacy & Security › Accessibility"
    )]
    AccessibilityDenied,
    #[error("invalid computer action: {0}")]
    InvalidAction(String),
    #[error("macOS rejected the request: {0}")]
    Os(String),
}

impl ComputerError {
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported",
            Self::AccessibilityDenied => "accessibility_denied",
            Self::InvalidAction(_) => "invalid_action",
            Self::Os(_) => "os",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PermissionState {
    Granted,
    Denied,
}

impl PermissionState {
    #[must_use]
    pub const fn is_granted(self) -> bool {
        matches!(self, Self::Granted)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
}

impl MouseButton {
    /// # Errors
    ///
    /// Returns [`ComputerError::InvalidAction`] for an unrecognised name.
    pub fn parse(input: &str) -> Result<Self> {
        match input.trim().to_ascii_lowercase().as_str() {
            "left" | "" => Ok(Self::Left),
            "right" => Ok(Self::Right),
            "middle" | "center" => Ok(Self::Middle),
            other => Err(ComputerError::InvalidAction(format!(
                "unknown mouse button {other:?}; expected left, right, or middle"
            ))),
        }
    }
}

/// One on-screen window, as reported by the window server.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowInfo {
    /// Owning application's name, e.g. `Safari`.
    pub app: String,
    /// Window title. Often empty for utility windows.
    pub title: String,
    pub pid: i32,
    /// Window-server layer. `0` is a normal document window; menu bars, the
    /// Dock, and overlays sit above it.
    pub layer: i32,
    /// Frame in global Quartz points.
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl WindowInfo {
    /// Whether this looks like a window a person would interact with, as
    /// opposed to the Dock, the menu bar, or a status overlay.
    #[must_use]
    pub fn is_ordinary(&self) -> bool {
        self.layer == 0 && self.width >= 40.0 && self.height >= 40.0
    }
}

/// Reports whether this process may post synthetic input, without prompting.
#[must_use]
pub fn accessibility_permission() -> PermissionState {
    platform::accessibility_permission()
}

/// Asks macOS for accessibility access, which shows the system prompt the
/// first time and otherwise does nothing but report current state.
#[must_use]
pub fn request_accessibility_permission() -> PermissionState {
    platform::request_accessibility_permission()
}

/// Current cursor location in global Quartz points.
///
/// # Errors
///
/// Returns an error when the platform is unsupported or the event source
/// cannot be created.
pub fn cursor_position() -> Result<(f64, f64)> {
    platform::cursor_position()
}

/// Moves the cursor without pressing anything.
///
/// # Errors
///
/// Returns an error when permission is denied or the event cannot be posted.
pub fn move_cursor(x: f64, y: f64) -> Result<()> {
    platform::move_cursor(x, y)
}

/// Clicks at a point, optionally as a double or triple click.
///
/// # Errors
///
/// Returns an error when permission is denied, `count` is not 1–3, or the
/// event cannot be posted.
pub fn click(x: f64, y: f64, button: MouseButton, count: u8, modifiers: &[Modifier]) -> Result<()> {
    if !(1..=3).contains(&count) {
        return Err(ComputerError::InvalidAction(format!(
            "click count {count} is out of range; expected 1, 2, or 3"
        )));
    }
    platform::click(x, y, button, count, modifiers)
}

/// Presses at one point, moves in steps, and releases at another.
///
/// The intermediate moves matter: dragging with a single jump makes many
/// controls treat the gesture as a click, because they never see motion.
///
/// # Errors
///
/// Returns an error when permission is denied or an event cannot be posted.
pub fn drag(
    from: (f64, f64),
    to: (f64, f64),
    button: MouseButton,
    modifiers: &[Modifier],
) -> Result<()> {
    platform::drag(from, to, button, modifiers)
}

/// Scrolls at a point. Positive `dy` scrolls content up (a wheel push away
/// from the user); positive `dx` scrolls right.
///
/// # Errors
///
/// Returns an error when permission is denied or the event cannot be posted.
pub fn scroll(x: f64, y: f64, dx: i32, dy: i32) -> Result<()> {
    platform::scroll(x, y, dx, dy)
}

/// Types literal text into whatever holds focus. Newlines become Return.
///
/// # Errors
///
/// Returns an error when permission is denied, the text is empty, or an event
/// cannot be posted.
pub fn type_text(text: &str) -> Result<()> {
    if text.is_empty() {
        return Err(ComputerError::InvalidAction(
            "there is no text to type".into(),
        ));
    }
    platform::type_text(text)
}

/// Presses a chord, repeated `count` times.
///
/// # Errors
///
/// Returns an error when permission is denied, `count` is zero or above 20, or
/// an event cannot be posted.
pub fn press_chord(chord: &KeyChord, count: u8) -> Result<()> {
    if count == 0 || count > 20 {
        return Err(ComputerError::InvalidAction(format!(
            "key repeat {count} is out of range; expected 1 to 20"
        )));
    }
    platform::press_chord(chord, count)
}

/// Lists on-screen windows, front to back.
///
/// # Errors
///
/// Returns an error when the window list is unavailable or the platform is
/// unsupported.
pub fn windows() -> Result<Vec<WindowInfo>> {
    platform::windows()
}

/// The window holding focus: the frontmost ordinary window on screen.
///
/// This is where keystrokes go, which makes it the thing to check before
/// typing — a freshly launched app, a system dialog, or Spotlight may hold
/// focus instead of the app a caller believes it is addressing.
///
/// # Errors
///
/// Returns an error when the window list is unavailable or the platform is
/// unsupported.
pub fn frontmost_window() -> Result<Option<WindowInfo>> {
    Ok(platform::windows()?
        .into_iter()
        .find(WindowInfo::is_ordinary))
}

/// How long [`launch_app`] waits for the launched app to take focus.
const LAUNCH_FOCUS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(4);
const LAUNCH_FOCUS_POLL: std::time::Duration = std::time::Duration::from_millis(150);

/// Launches an application by name or bundle identifier, or brings it forward
/// when it is already running, and waits until one of its windows holds focus.
///
/// Waiting is the point: `open` returns as soon as the launch is requested,
/// long before the app is frontmost, and keystrokes sent in that gap land in
/// whatever was focused before.
///
/// # Errors
///
/// Returns an error when the name is empty, no such application exists, the
/// app never takes focus, or the platform is unsupported.
pub fn launch_app(name: &str) -> Result<()> {
    let name = name.trim();
    if name.is_empty() {
        return Err(ComputerError::InvalidAction(
            "an application name is required".into(),
        ));
    }
    platform::launch_app(name)?;

    let deadline = std::time::Instant::now() + LAUNCH_FOCUS_TIMEOUT;
    let mut front = None;
    loop {
        front = frontmost_window()?.or(front);
        if let Some(window) = &front
            && app_matches(&window.app, name)
        {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            let holder = front.map_or_else(
                || "no ordinary window holds focus".to_owned(),
                |window| format!("{:?} holds focus instead", window.app),
            );
            return Err(ComputerError::Os(format!(
                "{name:?} was launched but never took focus: {holder}. Do not type yet; look at \
                 the screen first"
            )));
        }
        std::thread::sleep(LAUNCH_FOCUS_POLL);
    }
}

/// Whether a window owner plausibly is the app a caller asked to launch.
/// Loose on purpose: the request may be a bundle identifier
/// (`com.apple.Safari`) while the window server reports a display name
/// (`Safari`).
fn app_matches(owner: &str, requested: &str) -> bool {
    let owner = owner.to_ascii_lowercase();
    let requested = requested.to_ascii_lowercase();
    owner == requested || requested.contains(&owner) || owner.contains(&requested)
}

/// Opens a URL in whatever the system considers its default handler — a web
/// page lands in the default browser, already navigated, without any address
/// bar interaction.
///
/// # Errors
///
/// Returns an error when the URL is not http(s), the handler refuses it, or
/// the platform is unsupported.
pub fn open_url(url: &str) -> Result<()> {
    let url = url.trim();
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(ComputerError::InvalidAction(format!(
            "url must start with http:// or https://; got {url:?}"
        )));
    }
    platform::open_url(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mouse_buttons_and_rejects_nonsense() {
        assert_eq!(MouseButton::parse("Left").expect("left"), MouseButton::Left);
        assert_eq!(MouseButton::parse("").expect("default"), MouseButton::Left);
        assert_eq!(
            MouseButton::parse("center").expect("middle"),
            MouseButton::Middle
        );
        assert!(matches!(
            MouseButton::parse("scroll"),
            Err(ComputerError::InvalidAction(_))
        ));
    }

    #[test]
    fn rejects_out_of_range_click_counts_before_touching_the_platform() {
        for count in [0, 4] {
            assert!(matches!(
                click(0.0, 0.0, MouseButton::Left, count, &[]),
                Err(ComputerError::InvalidAction(_))
            ));
        }
    }

    #[test]
    fn rejects_empty_typing_and_bad_repeats_before_touching_the_platform() {
        assert!(matches!(
            type_text(""),
            Err(ComputerError::InvalidAction(_))
        ));
        let chord = parse_chord("a").expect("chord");
        for count in [0, 21] {
            assert!(matches!(
                press_chord(&chord, count),
                Err(ComputerError::InvalidAction(_))
            ));
        }
    }

    #[test]
    fn rejects_launching_a_nameless_app() {
        assert!(matches!(
            launch_app("   "),
            Err(ComputerError::InvalidAction(_))
        ));
    }

    #[test]
    fn rejects_opening_anything_that_is_not_a_web_url() {
        for url in ["", "file:///etc/passwd", "example.com", "javascript:1"] {
            assert!(
                matches!(open_url(url), Err(ComputerError::InvalidAction(_))),
                "{url:?} should be refused"
            );
        }
    }

    #[test]
    fn matches_launched_apps_by_name_or_bundle_identifier() {
        assert!(app_matches("Safari", "Safari"));
        assert!(app_matches("Safari", "safari"));
        assert!(app_matches("Safari", "com.apple.Safari"));
        assert!(app_matches("Google Chrome", "Chrome"));
        assert!(!app_matches("Mac User Guide", "Safari"));
    }

    #[test]
    fn ordinary_windows_exclude_overlays_and_slivers() {
        let base = WindowInfo {
            app: "Safari".into(),
            title: "Zeron".into(),
            pid: 1,
            layer: 0,
            x: 0.0,
            y: 0.0,
            width: 800.0,
            height: 600.0,
        };
        assert!(base.is_ordinary());
        assert!(
            !WindowInfo {
                layer: 25,
                ..base.clone()
            }
            .is_ordinary()
        );
        assert!(
            !WindowInfo {
                height: 2.0,
                ..base
            }
            .is_ordinary()
        );
    }
}

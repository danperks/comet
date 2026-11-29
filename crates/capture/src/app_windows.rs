//! Running GUI application discovery and single-window staging onto a virtual
//! display (Screen Share App Mode).
//!
//! macOS: lists regular GUI apps (`NSWorkspace`) with cached 64×64 PNG icons
//! and standard windows (`CGWindowListCopyWindowInfo` augmented with
//! Accessibility attributes), and moves/resizes/restores a single window via
//! the `ApplicationServices` Accessibility API.
//!
//! Other platforms: typed [`CaptureError::Unsupported`].

use super::{Result, platform};

/// A regular GUI application running on the host.
#[derive(Clone, Debug, PartialEq)]
pub struct RunningApp {
    pub pid: i32,
    pub bundle_id: Option<String>,
    pub name: String,
    pub active: bool,
    /// Base64-encoded 64×64 PNG app icon.
    pub icon_png: Option<String>,
    pub windows: Vec<AppWindow>,
}

/// One standard window belonging to a [`RunningApp`].
#[derive(Clone, Debug, PartialEq)]
pub struct AppWindow {
    pub window_id: u32,
    pub title: String,
    pub width: f64,
    pub height: f64,
    pub minimized: bool,
}

/// Snapshot of running regular GUI apps and whether Accessibility permission
/// is granted to move/resize their windows.
#[derive(Clone, Debug, PartialEq)]
pub struct RunningAppsSnapshot {
    pub apps: Vec<RunningApp>,
    pub accessibility_granted: bool,
}

/// A window currently staged onto a virtual display, together with its
/// original host frame and minimized state so it can be restored intact.
#[derive(Clone, Debug, PartialEq)]
pub struct StagedWindow {
    pub pid: i32,
    pub window_id: Option<u32>,
    pub title: Option<String>,
    pub app_name: Option<String>,
    pub original_x: f64,
    pub original_y: f64,
    pub original_width: f64,
    pub original_height: f64,
    pub was_minimized: bool,
}

/// Lists running regular GUI apps, their cached icons, and their standard
/// windows. Blocks on AppKit / WindowServer / AX IPC; call off the async
/// executor.
///
/// # Errors
///
/// Returns [`super::CaptureError::Unsupported`] off macOS.
pub fn list_running_apps() -> Result<RunningAppsSnapshot> {
    platform::list_running_apps()
}

/// Moves and resizes a window belonging to `pid` (matching `window_id` when
/// given, else the app's primary standard window) to fill `display_id`'s
/// usable area, raising and activating it.
///
/// Blocks on Accessibility IPC; call off the async executor.
///
/// # Errors
///
/// Returns an error if Accessibility permission is not granted, the target
/// display or window cannot be found, or the platform is unsupported.
pub fn stage_window_on_display(
    pid: i32,
    window_id: Option<u32>,
    display_id: u32,
) -> Result<StagedWindow> {
    platform::stage_window_on_display(pid, window_id, display_id)
}

/// Re-fits an already-staged window onto a replacement display (for example
/// after a virtual display resize).
///
/// Blocks on Accessibility IPC; call off the async executor.
///
/// # Errors
///
/// Returns an error if Accessibility permission is not granted, the display or
/// window cannot be found, or the platform is unsupported.
pub fn refit_staged_window(staged: &StagedWindow, display_id: u32) -> Result<()> {
    platform::refit_staged_window(staged, display_id)
}

/// Restores a previously staged window back to its saved host position, size,
/// and minimized state. Closed windows and exited apps are tolerated
/// gracefully.
///
/// Blocks on Accessibility IPC; call off the async executor.
///
/// # Errors
///
/// Returns [`super::CaptureError::Unsupported`] off macOS.
pub fn restore_staged_window(staged: &StagedWindow) -> Result<()> {
    platform::restore_staged_window(staged)
}

#[cfg(all(test, not(target_os = "macos")))]
mod tests {
    use super::*;
    use crate::CaptureError;

    #[test]
    fn other_platforms_report_unsupported_for_app_windows() {
        assert_eq!(list_running_apps(), Err(CaptureError::Unsupported));
        assert_eq!(
            stage_window_on_display(1, None, 1),
            Err(CaptureError::Unsupported)
        );
        let staged = StagedWindow {
            pid: 1,
            window_id: Some(10),
            title: Some("Win".into()),
            app_name: Some("App".into()),
            original_x: 0.0,
            original_y: 0.0,
            original_width: 800.0,
            original_height: 600.0,
            was_minimized: false,
        };
        assert_eq!(
            refit_staged_window(&staged, 2),
            Err(CaptureError::Unsupported)
        );
        assert_eq!(restore_staged_window(&staged), Err(CaptureError::Unsupported));
    }
}

//! Pointing one of the host's monitors at a share's display, so the person at
//! the host sees (letterboxed) the desktop the viewer is driving, and every
//! window, the menu bar and the Dock move onto that viewer-shaped desktop.
//!
//! Public `CoreGraphics` display configuration, applied for the login session
//! only: nothing is written to the user's display preferences, and the
//! monitor mirrors nothing once its master display is gone.

use super::{Result, platform};

/// The monitor a fitted mirror takes over: `requested` when it names one of
/// the host's monitors, else the main one. `None` on a headless host, or
/// where the platform has no display configuration.
#[must_use]
pub fn mirror_target_display(requested: Option<u32>) -> Option<u32> {
    platform::mirror_target_display(requested)
}

/// Makes `physical` mirror `master`, for this login session.
///
/// Blocks until the window server reports the mirror (about a second).
///
/// # Errors
///
/// Returns the window server's refusal, or
/// [`super::CaptureError::Unsupported`] off macOS. Nothing is left
/// half-configured: a refused configuration is cancelled.
pub fn mirror_display(physical: u32, master: u32) -> Result<()> {
    platform::mirror_display(physical, master)
}

/// Makes `physical` show its own desktop again. A no-op when it mirrors
/// nothing.
///
/// # Errors
///
/// Returns the window server's refusal, or
/// [`super::CaptureError::Unsupported`] off macOS.
pub fn unmirror_display(physical: u32) -> Result<()> {
    platform::unmirror_display(physical)
}

/// The display `physical` mirrors right now, if any.
#[must_use]
pub fn mirrored_display(physical: u32) -> Option<u32> {
    platform::mirrored_display(physical)
}

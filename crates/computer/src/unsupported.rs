//! Every entry point reports [`ComputerError::Unsupported`] rather than
//! pretending to drive a desktop that isn't there.

use crate::{ComputerError, KeyChord, Modifier, MouseButton, PermissionState, Result, WindowInfo};

pub(crate) const fn accessibility_permission() -> PermissionState {
    PermissionState::Denied
}

pub(crate) const fn request_accessibility_permission() -> PermissionState {
    PermissionState::Denied
}

pub(crate) const fn cursor_position() -> Result<(f64, f64)> {
    Err(ComputerError::Unsupported)
}

pub(crate) const fn move_cursor(_x: f64, _y: f64) -> Result<()> {
    Err(ComputerError::Unsupported)
}

pub(crate) const fn click(
    _x: f64,
    _y: f64,
    _button: MouseButton,
    _count: u8,
    _modifiers: &[Modifier],
) -> Result<()> {
    Err(ComputerError::Unsupported)
}

pub(crate) const fn drag(
    _from: (f64, f64),
    _to: (f64, f64),
    _button: MouseButton,
    _modifiers: &[Modifier],
) -> Result<()> {
    Err(ComputerError::Unsupported)
}

pub(crate) const fn scroll(_x: f64, _y: f64, _dx: i32, _dy: i32) -> Result<()> {
    Err(ComputerError::Unsupported)
}

pub(crate) const fn type_text(_text: &str) -> Result<()> {
    Err(ComputerError::Unsupported)
}

pub(crate) const fn press_chord(_chord: &KeyChord, _count: u8) -> Result<()> {
    Err(ComputerError::Unsupported)
}

pub(crate) const fn windows() -> Result<Vec<WindowInfo>> {
    Err(ComputerError::Unsupported)
}

pub(crate) const fn launch_app(_name: &str) -> Result<()> {
    Err(ComputerError::Unsupported)
}

pub(crate) const fn open_url(_url: &str) -> Result<()> {
    Err(ComputerError::Unsupported)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_apis_report_unsupported() {
        assert_eq!(cursor_position(), Err(ComputerError::Unsupported));
        assert_eq!(windows(), Err(ComputerError::Unsupported));
        assert_eq!(launch_app("Safari"), Err(ComputerError::Unsupported));
        assert!(!accessibility_permission().is_granted());
    }
}

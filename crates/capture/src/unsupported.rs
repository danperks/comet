use tokio::sync::{mpsc, watch};

use super::app_windows::{RunningAppsSnapshot, StagedWindow};
use super::pixels::PixelFrame;
use super::virtual_display::VirtualDisplaySpec;
use super::{
    CaptureConfig, CaptureError, CaptureEvent, DisplayBounds, DisplayInfo, Result,
    ScreenCapturePermission,
};

#[derive(Debug)]
pub(super) struct PlatformCapture;

impl PlatformCapture {
    pub(super) const fn set_bitrate(&self, _bitrate_bps: u32) -> Result<()> {
        Err(CaptureError::Unsupported)
    }

    pub(super) const fn force_keyframe(&self) -> Result<()> {
        Err(CaptureError::Unsupported)
    }

    pub(super) const fn take_dropped_frames(&self) -> u64 {
        0
    }

    pub(super) const fn stop(self) -> Result<()> {
        Err(CaptureError::Unsupported)
    }
}

pub(super) fn start(
    _config: &CaptureConfig,
) -> Result<(
    PlatformCapture,
    mpsc::Receiver<CaptureEvent>,
    watch::Receiver<Option<PixelFrame>>,
)> {
    Err(CaptureError::Unsupported)
}

pub(super) const fn preflight_permission() -> Result<ScreenCapturePermission> {
    Err(CaptureError::Unsupported)
}

pub(super) const fn request_permission() -> Result<ScreenCapturePermission> {
    Err(CaptureError::Unsupported)
}

pub(super) fn available_displays() -> Result<Vec<DisplayInfo>> {
    Err(CaptureError::Unsupported)
}

pub(super) const fn wake_displays() -> Result<()> {
    Err(CaptureError::Unsupported)
}

pub(super) const fn resolve_capture_display(_requested: Option<u32>) -> Result<u32> {
    Err(CaptureError::Unsupported)
}

pub(super) const fn native_display_pixel_size(_display_id: Option<u32>) -> Result<(u32, u32)> {
    Err(CaptureError::Unsupported)
}

pub(super) const fn display_point_bounds(_display_id: Option<u32>) -> Result<DisplayBounds> {
    Err(CaptureError::Unsupported)
}

pub(super) const fn virtual_displays_supported() -> bool {
    false
}

pub(super) const fn mirror_target_display(_requested: Option<u32>) -> Option<u32> {
    None
}

pub(super) const fn mirror_display(_physical: u32, _master: u32) -> Result<()> {
    Err(CaptureError::Unsupported)
}

pub(super) const fn unmirror_display(_physical: u32) -> Result<()> {
    Err(CaptureError::Unsupported)
}

pub(super) const fn mirrored_display(_physical: u32) -> Option<u32> {
    None
}

pub(super) fn list_running_apps() -> Result<RunningAppsSnapshot> {
    Err(CaptureError::Unsupported)
}

pub(super) fn stage_window_on_display(
    _pid: i32,
    _window_id: Option<u32>,
    _display_id: u32,
) -> Result<StagedWindow> {
    Err(CaptureError::Unsupported)
}

pub(super) fn refit_staged_window(_staged: &StagedWindow, _display_id: u32) -> Result<()> {
    Err(CaptureError::Unsupported)
}

pub(super) fn restore_staged_window(_staged: &StagedWindow) -> Result<()> {
    Err(CaptureError::Unsupported)
}

/// Never constructed: no platform here has virtual displays.
#[derive(Debug)]
pub(super) struct PlatformVirtualDisplay(std::convert::Infallible);

impl PlatformVirtualDisplay {
    pub(super) const fn create(_spec: VirtualDisplaySpec) -> Result<Self> {
        Err(CaptureError::Unsupported)
    }

    pub(super) const fn display_id(&self) -> u32 {
        match self.0 {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_apis_report_unsupported() {
        assert_eq!(preflight_permission(), Err(CaptureError::Unsupported));
        assert_eq!(request_permission(), Err(CaptureError::Unsupported));
        assert_eq!(available_displays(), Err(CaptureError::Unsupported));
        assert_eq!(wake_displays(), Err(CaptureError::Unsupported));
        assert!(matches!(
            start(&CaptureConfig::default()),
            Err(CaptureError::Unsupported)
        ));
    }
}

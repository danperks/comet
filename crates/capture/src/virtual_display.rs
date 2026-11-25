//! A display that exists only for one screen share, shaped like the viewer's
//! own screen, so a phone gets a desktop that fills it instead of a letterboxed
//! copy of a monitor.

use super::{Result, platform};

/// macOS points per viewer point when the viewer's view is roomy enough.
///
/// A phone is held closer than a laptop screen, so a desktop drawn 1.25 points
/// to the phone's one reads at about the size it does on a `MacBook`: 13 pt
/// system text lands at roughly 10 pt on the glass.
const BASE_POINTS_PER_VIEW_POINT: f64 = 1.25;
/// The smallest desktop macOS apps still lay out sensibly in. Below this,
/// toolbars clip and sheets do not fit, so a narrow view gets a denser display
/// rather than a smaller one, and the viewer zooms to read.
const MIN_SHORT_SIDE: u32 = 640;
const MIN_LONG_SIDE: u32 = 960;
/// The longest side, in points: twice this is the encoder's widest frame.
const MAX_SIDE: u32 = super::SHARE_MAX_WIDTH / VirtualDisplaySpec::SCALE;

/// The mode a virtual display is created with.
///
/// The desktop is `width × height` points and always rendered at
/// [`VirtualDisplaySpec::SCALE`], so text stays sharp however far the viewer
/// zooms out to fit it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VirtualDisplaySpec {
    /// Desktop width in points.
    pub width: u32,
    /// Desktop height in points.
    pub height: u32,
}

impl VirtualDisplaySpec {
    /// Backing pixels per point. Always `HiDPI`.
    pub const SCALE: u32 = 2;

    /// The display to make for a viewer whose view is `view_width × view_height`
    /// of its own points.
    ///
    /// The rule: keep the view's aspect ratio, so the picture fills the view;
    /// give the desktop 1.25 points per view point; raise that until the short
    /// side reaches 640 points and the long side 960; lower it again if the
    /// long side would pass 2048. Sides are rounded to even numbers and clamped
    /// to `640..=2048`, and the display renders at 2x.
    ///
    /// So an iPad-sized view (820 × 1180) gets 1026 × 1476, and a phone-sized
    /// one (402 × 781) gets 640 × 1244: usable, with text the viewer may pinch
    /// to read. The clamp only bends the aspect ratio for slivers thinner than
    /// about 1:3.
    #[must_use]
    pub fn for_view(view_width: u32, view_height: u32) -> Self {
        Self::fit(view_width, view_height, BASE_POINTS_PER_VIEW_POINT)
    }

    /// The display to make for a desktop window of `view_width ×
    /// view_height` points: the same rule at one point per view point, so the
    /// picture is shown life-size, like a monitor of that shape.
    #[must_use]
    pub fn for_desktop_view(view_width: u32, view_height: u32) -> Self {
        Self::fit(view_width, view_height, 1.0)
    }

    fn fit(view_width: u32, view_height: u32, base: f64) -> Self {
        let width = f64::from(view_width.max(1));
        let height = f64::from(view_height.max(1));
        let short = width.min(height);
        let long = width.max(height);
        let factor = base
            .max(f64::from(MIN_SHORT_SIDE) / short)
            .max(f64::from(MIN_LONG_SIDE) / long)
            .min(f64::from(MAX_SIDE) / long);
        Self {
            width: even_side(width * factor),
            height: even_side(height * factor),
        }
    }

    /// Framebuffer width in pixels.
    #[must_use]
    pub const fn pixel_width(self) -> u32 {
        self.width * Self::SCALE
    }

    /// Framebuffer height in pixels.
    #[must_use]
    pub const fn pixel_height(self) -> u32 {
        self.height * Self::SCALE
    }
}

// In range by the clamp, so the cast cannot truncate or lose a sign.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn even_side(points: f64) -> u32 {
    let even = (points / 2.0).round() * 2.0;
    even.clamp(f64::from(MIN_SHORT_SIDE), f64::from(MAX_SIDE)) as u32
}

/// Whether this machine can create virtual displays.
#[must_use]
pub fn virtual_displays_supported() -> bool {
    platform::virtual_displays_supported()
}

/// A live virtual display. Dropping it removes the display.
///
/// The display belongs to this process: the window server removes it when the
/// handle is dropped and when the process exits, however it exits, so a crash
/// cannot leave one behind.
///
/// There is no resize. A display's mode cannot be changed reliably once it is
/// rendering at 2x, so a new size means dropping this one and creating another,
/// which gets a new display id.
#[derive(Debug)]
pub struct VirtualDisplay {
    spec: VirtualDisplaySpec,
    inner: platform::PlatformVirtualDisplay,
}

impl VirtualDisplay {
    /// Creates the display and waits for it to come online.
    ///
    /// Blocks for up to a few seconds; call it off the async executor.
    ///
    /// # Errors
    ///
    /// Returns [`super::CaptureError::Unsupported`] where virtual displays do
    /// not exist, and a capture error when the window server refuses the
    /// display or it never comes online.
    pub fn create(spec: VirtualDisplaySpec) -> Result<Self> {
        let inner = platform::PlatformVirtualDisplay::create(spec)?;
        Ok(Self { spec, inner })
    }

    /// The id other display APIs know this display by.
    #[must_use]
    pub const fn display_id(&self) -> u32 {
        self.inner.display_id()
    }

    /// The mode this display was created with.
    #[must_use]
    pub const fn spec(&self) -> VirtualDisplaySpec {
        self.spec
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(width: u32, height: u32) -> VirtualDisplaySpec {
        VirtualDisplaySpec { width, height }
    }

    #[test]
    fn roomy_screens_get_a_quarter_more_points_than_they_have() {
        assert_eq!(VirtualDisplaySpec::for_view(820, 1180), spec(1026, 1476));
        assert_eq!(VirtualDisplaySpec::for_view(1180, 820), spec(1476, 1026));
        assert_eq!(VirtualDisplaySpec::for_view(1024, 1366), spec(1280, 1708));
    }

    #[test]
    fn phone_screens_are_raised_to_a_usable_desktop() {
        // iPhone portrait and landscape safe areas: the short side sets the factor.
        assert_eq!(VirtualDisplaySpec::for_view(402, 781), spec(640, 1244));
        assert_eq!(VirtualDisplaySpec::for_view(750, 381), spec(1260, 640));
        // The smallest phone still gets the full 640.
        assert_eq!(VirtualDisplaySpec::for_view(320, 548), spec(640, 1096));
    }

    #[test]
    fn desktop_windows_get_a_display_their_own_size() {
        assert_eq!(
            VirtualDisplaySpec::for_desktop_view(1400, 900),
            spec(1400, 900)
        );
        assert_eq!(
            VirtualDisplaySpec::for_desktop_view(1511, 945),
            spec(1512, 946)
        );
        // A small window still gets a desktop apps can lay out in.
        assert_eq!(
            VirtualDisplaySpec::for_desktop_view(800, 600),
            spec(960, 720)
        );
        // A full-screen 5K window is capped at what the encoder carries.
        assert_eq!(
            VirtualDisplaySpec::for_desktop_view(2560, 1440),
            spec(2048, 1152)
        );
    }

    #[test]
    fn the_long_side_of_a_small_screen_is_raised_too() {
        // Nearly square and small: 640 on the short side would leave the long
        // side under 960.
        assert_eq!(VirtualDisplaySpec::for_view(600, 700), spec(822, 960));
    }

    #[test]
    fn the_aspect_ratio_of_the_screen_is_kept() {
        for (width, height) in [(402, 781), (750, 381), (820, 1180), (700, 1000), (390, 844)] {
            let display = VirtualDisplaySpec::for_view(width, height);
            let view = f64::from(width) / f64::from(height);
            let made = f64::from(display.width) / f64::from(display.height);
            assert!(
                (view - made).abs() / view < 0.01,
                "{width}x{height} became {display:?}"
            );
        }
    }

    #[test]
    fn sides_are_even_and_the_screen_renders_at_2x() {
        let display = VirtualDisplaySpec::for_view(701, 1001);
        assert_eq!(display.width % 2, 0);
        assert_eq!(display.height % 2, 0);
        assert_eq!(display.pixel_width(), display.width * 2);
        assert_eq!(display.pixel_height(), display.height * 2);
    }

    #[test]
    fn degenerate_screens_are_clamped() {
        assert_eq!(VirtualDisplaySpec::for_view(0, 0), spec(960, 960));
        assert_eq!(VirtualDisplaySpec::for_view(200, 4000), spec(640, 2048));
        assert_eq!(VirtualDisplaySpec::for_view(5000, 3000), spec(2048, 1228));
        assert!(VirtualDisplaySpec::for_view(5000, 3000).pixel_width() <= crate::SHARE_MAX_WIDTH);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn other_platforms_report_no_virtual_screens() {
        assert!(!virtual_displays_supported());
        assert!(matches!(
            VirtualDisplay::create(spec(640, 960)),
            Err(crate::CaptureError::Unsupported)
        ));
    }
}

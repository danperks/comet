/// Aspect-fit mapping between a captured macOS display (global Quartz points)
/// and the encoded framebuffer (pixels).
///
/// Both directions matter: capture reports the cursor in framebuffer pixels,
/// and computer use receives click targets in the same pixel space and has to
/// turn them back into the global points `CGEvent` expects.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DesktopGeometry {
    origin_x: f64,
    origin_y: f64,
    display_width: f64,
    display_height: f64,
    output_width: f64,
    output_height: f64,
}

impl DesktopGeometry {
    #[must_use]
    pub fn new(
        origin_x: f64,
        origin_y: f64,
        display_width: f64,
        display_height: f64,
        output_width: u32,
        output_height: u32,
    ) -> Option<Self> {
        let values = [origin_x, origin_y, display_width, display_height];
        if values.into_iter().any(|value| !value.is_finite())
            || display_width <= 0.0
            || display_height <= 0.0
            || output_width == 0
            || output_height == 0
        {
            return None;
        }
        Some(Self {
            origin_x,
            origin_y,
            display_width,
            display_height,
            output_width: f64::from(output_width),
            output_height: f64::from(output_height),
        })
    }

    #[must_use]
    pub fn with_output_size(self, width: u32, height: u32) -> Option<Self> {
        Self::new(
            self.origin_x,
            self.origin_y,
            self.display_width,
            self.display_height,
            width,
            height,
        )
    }

    /// Maps a global cursor location into the encoded framebuffer. `None`
    /// indicates that the cursor is on another display.
    #[must_use]
    pub fn display_to_output(self, x: f64, y: f64) -> Option<(f64, f64)> {
        if !x.is_finite()
            || !y.is_finite()
            || x < self.origin_x
            || y < self.origin_y
            || x > self.origin_x + self.display_width
            || y > self.origin_y + self.display_height
        {
            return None;
        }
        let (scale, inset_x, inset_y) = self.aspect_fit();
        Some((
            inset_x + (x - self.origin_x) * scale,
            inset_y + (y - self.origin_y) * scale,
        ))
    }

    /// Maps an encoded-framebuffer coordinate back into global Quartz points.
    /// Coordinates in an aspect-fit letterbox are clamped to the nearest
    /// display edge.
    #[must_use]
    pub fn output_to_display(self, x: f64, y: f64) -> (f64, f64) {
        let (scale, inset_x, inset_y) = self.aspect_fit();
        let content_max_x = inset_x + self.display_width * scale;
        let content_max_y = inset_y + self.display_height * scale;
        (
            self.origin_x + (x.clamp(inset_x, content_max_x) - inset_x) / scale,
            self.origin_y + (y.clamp(inset_y, content_max_y) - inset_y) / scale,
        )
    }

    /// Top-left of the captured display in the global Quartz plane, in points.
    #[must_use]
    pub const fn display_origin(self) -> (f64, f64) {
        (self.origin_x, self.origin_y)
    }

    /// Size of the captured display in points, which is what macOS reports to
    /// applications and therefore what a click coordinate ultimately means.
    #[must_use]
    pub const fn display_size(self) -> (f64, f64) {
        (self.display_width, self.display_height)
    }

    /// Size of the encoded framebuffer in pixels — the space screenshots are
    /// delivered in, and the space callers address when they click.
    #[must_use]
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub const fn output_size(self) -> (u32, u32) {
        (self.output_width as u32, self.output_height as u32)
    }

    fn aspect_fit(self) -> (f64, f64, f64) {
        let scale =
            (self.output_width / self.display_width).min(self.output_height / self.display_height);
        let inset_x = (self.output_width - self.display_width * scale) / 2.0;
        let inset_y = (self.output_height - self.display_height * scale) / 2.0;
        (scale, inset_x, inset_y)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_display_points_through_horizontal_letterboxing() {
        let geometry =
            DesktopGeometry::new(0.0, 0.0, 1600.0, 1000.0, 1920, 1080).expect("geometry");

        assert_eq!(geometry.display_to_output(0.0, 0.0), Some((96.0, 0.0)));
        assert_eq!(
            geometry.display_to_output(800.0, 500.0),
            Some((960.0, 540.0))
        );
        assert_eq!(
            geometry.display_to_output(1600.0, 1000.0),
            Some((1824.0, 1080.0))
        );
    }

    #[test]
    fn round_trips_coordinates_on_an_offset_display() {
        let geometry =
            DesktopGeometry::new(-1440.0, 220.0, 1440.0, 900.0, 1920, 1080).expect("geometry");
        let output = geometry
            .display_to_output(-375.5, 777.25)
            .expect("cursor on display");
        let restored = geometry.output_to_display(output.0, output.1);

        assert!((restored.0 - -375.5).abs() < 0.000_001);
        assert!((restored.1 - 777.25).abs() < 0.000_001);
    }

    #[test]
    fn clamps_framebuffer_letterbox_coordinates_to_display_edges() {
        let geometry =
            DesktopGeometry::new(10.0, 20.0, 1600.0, 1000.0, 1920, 1080).expect("geometry");

        assert_eq!(geometry.output_to_display(0.0, 540.0), (10.0, 520.0));
        assert_eq!(geometry.output_to_display(1920.0, 540.0), (1610.0, 520.0));
    }

    /// A crop is just a geometry over part of the display, and clicking inside
    /// one has to reach the same point on screen as clicking the same place in
    /// the full-screen shot it was cut from. If this drifts, zooming in to read
    /// something makes every click afterwards land somewhere else.
    #[test]
    fn a_crop_addresses_the_same_screen_as_the_shot_it_came_from() {
        let full = DesktopGeometry::new(0.0, 0.0, 1600.0, 1000.0, 1024, 640).expect("full");

        // A 300x150 window of the full shot, in the full shot's own pixels.
        let (left, top) = full.output_to_display(200.0, 120.0);
        let (right, bottom) = full.output_to_display(500.0, 270.0);
        let crop = DesktopGeometry::new(
            left,
            top,
            right - left,
            bottom - top,
            // Cut at native scale, so the crop arrives larger than the window
            // it occupied on the full shot.
            900,
            450,
        )
        .expect("crop");

        // The centre of the crop and the centre of that window on the full
        // shot are the same physical point.
        let from_crop = crop.output_to_display(450.0, 225.0);
        let from_full = full.output_to_display(350.0, 195.0);
        assert!((from_crop.0 - from_full.0).abs() < 0.001, "{from_crop:?}");
        assert!((from_crop.1 - from_full.1).abs() < 0.001, "{from_crop:?}");

        // And a point on screen inside the crop reads back at the crop's own
        // edges, not the display's.
        assert_eq!(crop.display_to_output(left, top), Some((0.0, 0.0)));
        let corner = crop.display_to_output(right, bottom).expect("bottom right");
        assert!((corner.0 - 900.0).abs() < 0.001, "{corner:?}");
        assert!((corner.1 - 450.0).abs() < 0.001, "{corner:?}");
    }

    #[test]
    fn marks_cursors_on_other_displays_as_not_visible() {
        let geometry =
            DesktopGeometry::new(0.0, 0.0, 1600.0, 1000.0, 1920, 1080).expect("geometry");

        assert_eq!(geometry.display_to_output(-0.1, 500.0), None);
        assert_eq!(geometry.display_to_output(800.0, 1000.1), None);
    }
}

//! SVG icons drawn into PNG on the host, for viewers that cannot render SVG
//! (the iOS app asks `GetSpaceIcon` with `raster: true`).

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use zeron_proto::space_icon::{SPACE_ICON_MAX_EDGE, SpaceIcon};

/// `icon` in a format the viewer can draw: rasters pass through, an SVG is
/// rendered at [`SPACE_ICON_MAX_EDGE`]. `None` when the SVG will not render,
/// which leaves the viewer on its monogram.
pub(super) fn drawable(icon: SpaceIcon) -> Option<SpaceIcon> {
    if icon.mime != "image/svg+xml" {
        return Some(icon);
    }
    let svg = BASE64.decode(&icon.base64).ok()?;
    let png = render(&svg)?;
    Some(SpaceIcon {
        mime: "image/png".into(),
        base64: BASE64.encode(png),
        ..icon
    })
}

fn render(svg: &[u8]) -> Option<Vec<u8>> {
    let tree = resvg::usvg::Tree::from_data(svg, &resvg::usvg::Options::default()).ok()?;
    let size = tree.size();
    let longest = size.width().max(size.height());
    if !(longest > 0.0) {
        return None;
    }
    let scale = SPACE_ICON_MAX_EDGE as f32 / longest;
    let width = (size.width() * scale).ceil().max(1.0) as u32;
    let height = (size.height() * scale).ceil().max(1.0) as u32;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(width, height)?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    pixmap.encode_png().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeron_proto::space_icon::SpaceIconKind;

    fn icon(mime: &str, bytes: &[u8]) -> SpaceIcon {
        SpaceIcon {
            kind: SpaceIconKind::Web,
            mime: mime.into(),
            base64: BASE64.encode(bytes),
            rel_path: "favicon.svg".into(),
        }
    }

    #[test]
    fn an_svg_comes_back_as_a_png_at_the_icon_edge() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="8"><rect width="16" height="8" fill="#f00"/></svg>"##;
        let drawn = drawable(icon("image/svg+xml", svg)).expect("rendered");
        assert_eq!(drawn.mime, "image/png");
        assert_eq!(drawn.rel_path, "favicon.svg");
        let png = image::load_from_memory(&BASE64.decode(drawn.base64).unwrap()).unwrap();
        assert_eq!(
            (png.width(), png.height()),
            (SPACE_ICON_MAX_EDGE, SPACE_ICON_MAX_EDGE / 2)
        );
    }

    #[test]
    fn rasters_pass_through_and_broken_svgs_are_dropped() {
        let png = icon("image/png", b"bytes");
        assert_eq!(drawable(png.clone()), Some(png));
        assert_eq!(drawable(icon("image/svg+xml", b"<not svg")), None);
    }
}

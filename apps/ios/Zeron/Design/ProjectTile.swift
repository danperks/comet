import UIKit

/// The desktop's project monogram: a squircle in the project's tone
/// (fill @ 0.08, letter @ 0.85, mono medium) — `ui/src/shell/project_icon.rs`.
/// Logos use the same squircle, the iOS app-icon curve.
enum ProjectTile {
    /// Continuous-corner squircle, the app-icon mask (~22% of the side).
    private static let squircle: CGFloat = 0.2237

    static func letter(_ name: String) -> String {
        String(name.trimmingCharacters(in: .whitespaces).first ?? "?").uppercased()
    }

    /// Point size that fits in `font`'s line with air around the curve.
    /// A tile that hangs on the x-height sticks out of the line fragment,
    /// and the session list clips the bottom flat.
    static func lineSide(wanted: CGFloat, font: UIFont) -> CGFloat {
        max(1, min(wanted, (font.lineHeight - 2).rounded(.down)))
    }

    /// Attachment bounds: the tile centered in the line box, bottom clear of the descender.
    static func lineBounds(side: CGFloat, font: UIFont) -> CGRect {
        let y = font.descender + (font.lineHeight - side) / 2
        return CGRect(x: 0, y: y, width: side, height: side)
    }

    /// The tile as an image (composer chips, session rows), light/dark aware.
    static func image(name: String, colorIndex: Int, side: CGFloat = 14) -> UIImage {
        let tone = Palette.projectDots[colorIndex % Palette.projectDots.count]
        let asset = UIImageAsset()
        let scale = UITraitCollection.current.displayScale > 0 ? UITraitCollection.current.displayScale : 3
        for style in [UIUserInterfaceStyle.light, .dark] {
            let traits = UITraitCollection { $0.userInterfaceStyle = style; $0.displayScale = scale }
            let t = tone.resolvedColor(with: traits)
            let k = side / 13
            let font = Fonts.exact(.monoMedium, 9 * k)
            let glyph = NSAttributedString(string: letter(name), attributes: [.font: font, .foregroundColor: t.withAlphaComponent(0.85)])
            let letterImage = raster(side: side, scale: scale) { _ in
                let size = glyph.size()
                glyph.draw(at: CGPoint(x: (side - size.width) / 2, y: side / 2 - (font.ascender - font.capHeight / 2)))
            }
            let img = inSquircle(side: side, scale: scale) { view in
                view.backgroundColor = t.withAlphaComponent(0.08)
                let mark = UIImageView(image: letterImage)
                mark.frame = view.bounds
                view.addSubview(mark)
            }
            asset.register(img, with: traits)
        }
        return asset.image(with: UITraitCollection { $0.userInterfaceStyle = UITraitCollection.current.userInterfaceStyle; $0.displayScale = scale })
    }

    /// The tile for a project that carries its own icon (`SpaceIconStore`):
    /// the image fitted inside the squircle, not cropped to fill it.
    static func image(icon: UIImage, side: CGFloat = 14) -> UIImage {
        let scale = UITraitCollection.current.displayScale > 0 ? UITraitCollection.current.displayScale : 3
        return inSquircle(side: side, scale: scale) { view in
            let mark = UIImageView(image: icon)
            mark.frame = view.bounds
            mark.contentMode = .scaleAspectFit
            view.addSubview(mark)
        }
    }

    /// Rasterize `view` as a continuous-corner squircle.
    private static func inSquircle(side: CGFloat, scale: CGFloat, _ fill: (UIView) -> Void) -> UIImage {
        let view = UIView(frame: CGRect(x: 0, y: 0, width: side, height: side))
        view.layer.cornerCurve = .continuous
        view.layer.cornerRadius = side * squircle
        view.layer.masksToBounds = true
        fill(view)
        return raster(side: side, scale: scale) { ctx in
            view.layer.render(in: ctx)
        }
    }

    private static func raster(side: CGFloat, scale: CGFloat, _ draw: (CGContext) -> Void) -> UIImage {
        let format = UIGraphicsImageRendererFormat()
        format.scale = scale
        format.opaque = false
        return UIGraphicsImageRenderer(size: CGSize(width: side, height: side), format: format).image { ctx in
            draw(ctx.cgContext)
        }.withRenderingMode(.alwaysOriginal)
    }
}

/// The desktop's `git-branch.svg` (template).
enum BranchIcon {
    static let image: UIImage? = UIImage(named: "tool-git-branch")
    private static var cache: [CGFloat: UIImage] = [:]

    /// Rasterized at `side` points (buttons size images intrinsically). One
    /// image per size: `ComposerChip` compares icons by identity, so a fresh
    /// raster per call made the branch chip (and the whole chip row) rebuild
    /// on every chrome refresh.
    static func sized(_ side: CGFloat = 13) -> UIImage? {
        if let hit = cache[side] { return hit }
        guard let image else { return nil }
        let sized = UIGraphicsImageRenderer(size: CGSize(width: side, height: side)).image { _ in
            image.draw(in: CGRect(x: 0, y: 0, width: side, height: side))
        }.withRenderingMode(.alwaysTemplate)
        cache[side] = sized
        return sized
    }
}

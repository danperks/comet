// Where a screen share's picture goes in its viewer, and the size the host
// is asked to make a display for. One rule for both, so a display made for
// the view comes back the view's shape and covers it.
//
// The viewer is the whole screen, not its safe area. The safe area is not
// centred (an iPhone Duo's outer screen keeps a strip down one side and the
// home indicator's along the bottom), so a picture fitted to it sat in a
// corner with black on two sides.
//
// Plain geometry, so it is unit-tested; `RemoteScreenSurfaceView` lays out.

import CoreGraphics

enum ScreenPictureLayout {
    /// How far off the view's shape a display made for it may be and still be
    /// stretched to cover it. The host rounds the display to even points and
    /// the stream to even pixels, which is a few tenths of a percent; without
    /// the stretch that is a hairline of black along two edges.
    static let fillTolerance: CGFloat = 0.01

    /// The room a picture has in a viewer of `bounds`: all of it, or the far
    /// half of a half-folded one.
    static func viewport(in bounds: CGRect, fold: ScreenFoldPanes?) -> CGRect {
        fold?.display ?? bounds
    }

    /// The picture's size in a viewport: the largest that fits with the
    /// video's shape kept. `madeForViewport` says the video is of a display
    /// the host made for this view: then a fit within `fillTolerance` of the
    /// viewport is the viewport. Anything further off is still fitted: the
    /// last display's picture until a rotation's new one arrives, or a view
    /// too thin for the host to match.
    static func pictureSize(video: CGSize, in viewport: CGSize, madeForViewport: Bool) -> CGSize {
        guard viewport.width > 0, viewport.height > 0, video.width > 0, video.height > 0 else { return .zero }
        let scale = min(viewport.width / video.width, viewport.height / video.height)
        let fitted = CGSize(width: video.width * scale, height: video.height * scale)
        let covers = fitted.width >= viewport.width * (1 - fillTolerance)
            && fitted.height >= viewport.height * (1 - fillTolerance)
        return madeForViewport && covers ? viewport : fitted
    }
}

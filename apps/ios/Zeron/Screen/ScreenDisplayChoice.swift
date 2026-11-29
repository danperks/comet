// Which display a screen share shows: a copy of one of the host's monitors,
// that monitor's desktop refitted to this screen, or a display the host makes
// to fit this screen. Asked once per share when more than one is possible,
// and remembered per host if the user says so.

import SwiftUI
import UIKit

enum ScreenDisplayChoice: String, Equatable, CaseIterable {
    /// What a share has always been: the host's own display.
    case mirror
    /// The host's own desktop (its windows, menu bar and Dock) on a display
    /// the shape of the viewer's view, which the host's monitor mirrors,
    /// letterboxed, while the share runs.
    case mirrorFitted
    /// A display made for the share, the shape of the viewer's view.
    case newDisplay
    /// A virtual display showing one Mac app window at a time with a floating
    /// iOS-style app dock at the bottom of the viewer.
    case appMode

    var title: String {
        switch self {
        case .mirror: "Mirror"
        case .mirrorFitted: "Mirror to fit"
        case .newDisplay: "New display"
        case .appMode: "App mode"
        }
    }

    var symbolName: String {
        switch self {
        case .mirror: "display"
        case .mirrorFitted: "aspectratio"
        case .newDisplay: "plus.rectangle.on.rectangle"
        case .appMode: "dock.rectangle"
        }
    }
}

/// What opening a share does about the choice.
enum ScreenDisplayPlan: Equatable {
    case use(ScreenDisplayChoice)
    case ask

    /// - A host that can't make displays (another platform, or an engine from
    ///   before they existed) mirrors, as it always did.
    /// - A remembered choice is used when the host can still do it (including
    ///   `.appMode` on headless virtual-display hosts).
    /// - A host with no monitor has nothing to mirror: it defaults to a new display.
    /// - Otherwise it's the user's call among `choices(for:)`. Where there's no
    ///   viewer to ask in (a launch straight into Picture in Picture), mirror.
    static func plan(
        listed: ListDisplaysResult?,
        remembered: ScreenDisplayChoice?,
        canAsk: Bool
    ) -> ScreenDisplayPlan {
        guard let listed, listed.virtualDisplays == true else { return .use(.mirror) }
        if let remembered, choices(for: listed).contains(remembered) { return .use(remembered) }
        guard listed.displays.contains(where: { $0.isVirtual != true }) else { return .use(.newDisplay) }
        return canAsk ? .ask : .use(.mirror)
    }

    /// What this host can do, in order. Hosts without virtual displays can only
    /// mirror; headless hosts with virtual displays can make a new display or
    /// use App mode; a fitted mirror is offered only where the host says it can
    /// point a monitor at a share's display.
    static func choices(for listed: ListDisplaysResult?) -> [ScreenDisplayChoice] {
        guard let listed, listed.virtualDisplays == true else { return [.mirror] }
        guard listed.displays.contains(where: { $0.isVirtual != true }) else { return [.newDisplay, .appMode] }
        return ScreenDisplayChoice.allCases.filter { $0 != .mirrorFitted || listed.fittedMirror == true }
    }
}

/// "Remember for this device": one choice per host device id.
enum ScreenDisplayPreferences {
    private static let key = "screenShare.displayChoices"

    static func choice(for deviceId: String, in defaults: UserDefaults = .standard) -> ScreenDisplayChoice? {
        stored(in: defaults)[deviceId].flatMap(ScreenDisplayChoice.init(rawValue:))
    }

    static func remember(_ choice: ScreenDisplayChoice, for deviceId: String, in defaults: UserDefaults = .standard) {
        var all = stored(in: defaults)
        all[deviceId] = choice.rawValue
        defaults.set(all, forKey: key)
    }

    /// How many hosts have a remembered choice.
    static func count(in defaults: UserDefaults = .standard) -> Int {
        stored(in: defaults).count
    }

    /// Forget them all: every host asks again.
    static func reset(in defaults: UserDefaults = .standard) {
        defaults.removeObject(forKey: key)
    }

    private static func stored(in defaults: UserDefaults) -> [String: String] {
        defaults.dictionary(forKey: key) as? [String: String] ?? [:]
    }
}

/// The size a new display is asked to fit: the room a share's picture has
/// (`ScreenPictureLayout.viewport`), in points.
enum ScreenViewport {
    /// What the host is sent. Whole points; a sliver is not a view.
    static func wire(_ size: CGSize) -> CGSize? {
        let rounded = CGSize(width: size.width.rounded(), height: size.height.rounded())
        guard rounded.width >= 1, rounded.height >= 1 else { return nil }
        return rounded
    }

    /// The whole window, which the viewer covers, for a share that starts
    /// before its viewer has been laid out (or with no viewer at all, straight
    /// into PiP).
    @MainActor
    static func ofKeyWindow() -> CGSize? {
        let windows = UIApplication.shared.connectedScenes
            .compactMap { $0 as? UIWindowScene }
            .flatMap(\.windows)
        guard let window = windows.first(where: \.isKeyWindow) ?? windows.first else { return nil }
        return wire(ScreenPictureLayout.viewport(in: window.bounds, fold: nil).size)
    }
}

// Models and icon cache for Screen Share App Mode: listing running Mac apps
// and staging a single app window onto the share's virtual display.

import Foundation
import UIKit

struct ScreenAppWindow: Decodable, Identifiable, Equatable, Hashable, Sendable {
    var windowId: UInt32
    var title: String
    var width: Double
    var height: Double
    var minimized: Bool
    var staged: Bool

    var id: UInt32 { windowId }
}

struct ScreenApp: Decodable, Identifiable, Equatable, Hashable, Sendable {
    var pid: Int32
    var bundleId: String?
    var name: String
    var active: Bool
    var iconPng: String?
    var windows: [ScreenAppWindow]

    var id: Int32 { pid }

    /// Stable key for decoded icon caching across refreshes.
    var iconCacheKey: String { bundleId ?? "\(pid)" }
}

struct ListScreenAppsResult: Decodable, Equatable, Sendable {
    var apps: [ScreenApp]
    var accessibilityGranted: Bool
}

struct FocusScreenAppResult: Decodable, Equatable, Sendable {
    var staged: Bool
    var pid: Int32?
    var windowId: UInt32?
    var title: String?
    var appName: String?
}

/// Caches decoded `UIImage` icons by `bundleId ?? "\(pid)"` so SwiftUI
/// re-renders and periodic 5s refreshes never re-decode PNGs.
@MainActor
final class ScreenAppIconCache {
    private var images: [String: UIImage] = [:]
    private var payloads: [String: String] = [:]

    /// Number of PNG payloads decoded since creation (or last `clear()`).
    private(set) var decodeCount = 0

    func image(for app: ScreenApp) -> UIImage? {
        let key = app.iconCacheKey
        guard let iconPng = app.iconPng, !iconPng.isEmpty else {
            return images[key]
        }
        if let cached = images[key], payloads[key] == iconPng {
            return cached
        }
        guard let data = Data(base64Encoded: iconPng),
              let decoded = UIImage(data: data)
        else {
            return images[key]
        }
        decodeCount += 1
        images[key] = decoded
        payloads[key] = iconPng
        return decoded
    }

    func warm(apps: [ScreenApp]) {
        for app in apps {
            _ = image(for: app)
        }
    }

    func clear() {
        images.removeAll()
        payloads.removeAll()
        decodeCount = 0
    }
}

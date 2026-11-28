// Project palette for the extension, which cannot see the app's `Palette`.
// Must match `Palette.projectDots` (the desktop's project tones), indexed by
// `ProjectRef.colorIndex`.

import SwiftUI
import UIKit

enum ZeronProjectTone {
    /// (light, dark) RGB.
    static let tones: [(UInt32, UInt32)] = [
        (0x475569, 0x94A3B8), (0x2563EB, 0x93C5FD), (0x7C3AED, 0xC4B5FD),
        (0xBE123C, 0xFDA4AF), (0xA16207, 0xFCD34D), (0x047857, 0x6EE7B7),
        (0x0F766E, 0x5EEAD4), (0xC2410C, 0xFDBA74),
    ]

    /// The tone for a palette slot, following the environment's appearance.
    static func color(_ index: Int) -> Color {
        let (light, dark) = tones[((index % tones.count) + tones.count) % tones.count]
        return Color(uiColor: UIColor { traits in
            rgb(traits.userInterfaceStyle == .dark ? dark : light)
        })
    }

    /// The dark-appearance tone, for surfaces that are always dark (the
    /// Dynamic Island).
    static func darkColor(_ index: Int) -> Color {
        Color(uiColor: rgb(tones[((index % tones.count) + tones.count) % tones.count].1))
    }

    private static func rgb(_ hex: UInt32) -> UIColor {
        UIColor(red: CGFloat((hex >> 16) & 0xFF) / 255,
                green: CGFloat((hex >> 8) & 0xFF) / 255,
                blue: CGFloat(hex & 0xFF) / 255,
                alpha: 1)
    }
}

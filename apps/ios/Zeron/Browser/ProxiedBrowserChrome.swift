import CoreGraphics
import Foundation

/// Formatted display strings for the collapsed floating browser pill.
struct ProxiedBrowserPillDisplay: Equatable {
    /// Page title to display before the domain, or `nil` when empty or redundant with `domain`.
    let title: String?
    /// Host/domain label (always shown when a URL is present).
    let domain: String

    static func format(pageTitle: String?, url: URL?) -> ProxiedBrowserPillDisplay {
        let domain = formattedDomain(for: url)
        let trimmedTitle = pageTitle?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        if trimmedTitle.isEmpty {
            return ProxiedBrowserPillDisplay(title: nil, domain: domain)
        }
        if !domain.isEmpty, trimmedTitle.caseInsensitiveCompare(domain) == .orderedSame {
            return ProxiedBrowserPillDisplay(title: nil, domain: domain)
        }
        if let absolute = url?.absoluteString,
           !absolute.isEmpty,
           trimmedTitle.caseInsensitiveCompare(absolute) == .orderedSame {
            return ProxiedBrowserPillDisplay(title: nil, domain: domain)
        }
        return ProxiedBrowserPillDisplay(title: trimmedTitle, domain: domain)
    }

    private static func formattedDomain(for url: URL?) -> String {
        guard let url else { return "" }
        if let host = url.host, !host.isEmpty {
            return host
        }
        return url.absoluteString
    }
}

/// Pure helpers for decoding favicon payloads and laying out top browser chrome.
enum ProxiedBrowserChrome {
    /// Decode a `data:<mime>;base64,<payload>` URL returned from `WKWebView` JS into raw bytes.
    static func decodeDataURLImageData(_ dataURL: String) -> Data? {
        guard dataURL.hasPrefix("data:"),
              let comma = dataURL.firstIndex(of: ",")
        else { return nil }
        let header = dataURL[..<comma].lowercased()
        guard header.contains(";base64") else { return nil }
        let payload = String(dataURL[dataURL.index(after: comma)...])
        guard !payload.isEmpty else { return nil }
        return Data(base64Encoded: payload, options: .ignoreUnknownCharacters)
    }
}

/// Top chrome positioning that reclaims the tall top-safe-area dead band on
/// unfolded iPhone Duo (where the status cluster sits only in the top-right corner)
/// while respecting full-width status bars / Dynamic Island on standard iPhone and iPad.
struct ProxiedBrowserTopLayout: Equatable {
    static let standardHorizontalMargin: CGFloat = 16
    static let duoMinLeadingMargin: CGFloat = 20
    static let duoTrailingClusterClearance: CGFloat = 148
    static let duoSymmetricMinBarWidth: CGFloat = 400

    let isDuoTopCornerMode: Bool
    let expandedTopOffset: CGFloat
    let expandedLeadingOffset: CGFloat
    let expandedTrailingOffset: CGFloat
    let collapsedTopOffset: CGFloat
    let collapsedMaxWidth: CGFloat

    static func compute(
        viewWidth: CGFloat,
        safeAreaTop: CGFloat,
        safeAreaLeft: CGFloat,
        safeAreaRight: CGFloat,
        isRegularHorizontal: Bool
    ) -> ProxiedBrowserTopLayout {
        // Unfolded iPhone Duo reports `.regular` horizontal size class with a tall
        // top safe area (>= 40pt) solely for its top-right status/camera cluster.
        // iPad reports `.regular` with a 20-24pt full-width status bar; standard iPhone
        // portrait reports `.compact`.
        let isDuoTopCorner = isRegularHorizontal && safeAreaTop >= 40
        let leftBase = max(safeAreaLeft, 0)
        let rightBase = max(safeAreaRight, 0)

        if isDuoTopCorner {
            let minLeadingInset = leftBase + duoMinLeadingMargin
            let trailingInset = rightBase + duoTrailingClusterClearance
            let symmetricLeadingInset = max(minLeadingInset, trailingInset)
            let expandedLeadingOffset = (viewWidth - symmetricLeadingInset - trailingInset) >= duoSymmetricMinBarWidth
                ? symmetricLeadingInset
                : minLeadingInset
            let centeredClearanceWidth = max(140, viewWidth - symmetricLeadingInset * 2)
            return ProxiedBrowserTopLayout(
                isDuoTopCornerMode: true,
                expandedTopOffset: 14,
                expandedLeadingOffset: expandedLeadingOffset,
                expandedTrailingOffset: trailingInset,
                collapsedTopOffset: 19,
                collapsedMaxWidth: min(viewWidth * 0.65, centeredClearanceWidth)
            )
        }

        return ProxiedBrowserTopLayout(
            isDuoTopCornerMode: false,
            expandedTopOffset: safeAreaTop > 0 ? safeAreaTop : 8,
            expandedLeadingOffset: leftBase + standardHorizontalMargin,
            expandedTrailingOffset: rightBase + standardHorizontalMargin,
            collapsedTopOffset: safeAreaTop > 0 ? safeAreaTop + 2 : 8,
            collapsedMaxWidth: max(140, viewWidth * 0.65)
        )
    }
}

/// Scroll-driven hysteresis state machine for collapsing/expanding the browser chrome.
struct ProxiedBrowserScrollChrome: Equatable {
    private(set) var isCollapsed = false
    private var lastOffsetY: CGFloat?
    private var accumulatedDelta: CGFloat = 0

    let collapseThreshold: CGFloat
    let expandThreshold: CGFloat
    let topRevealMargin: CGFloat

    init(
        collapseThreshold: CGFloat = 22,
        expandThreshold: CGFloat = 20,
        topRevealMargin: CGFloat = 8
    ) {
        self.collapseThreshold = collapseThreshold
        self.expandThreshold = expandThreshold
        self.topRevealMargin = topRevealMargin
    }

    mutating func reset() {
        isCollapsed = false
        lastOffsetY = nil
        accumulatedDelta = 0
    }

    mutating func setCollapsed(_ collapsed: Bool) {
        isCollapsed = collapsed
        accumulatedDelta = 0
    }

    @discardableResult
    mutating func didScroll(
        offsetY: CGFloat,
        contentHeight: CGFloat,
        boundsHeight: CGFloat,
        topInset: CGFloat,
        bottomInset: CGFloat,
        isEditingURL: Bool,
        isShowingError: Bool
    ) -> Bool {
        if isEditingURL || isShowingError {
            isCollapsed = false
            accumulatedDelta = 0
            lastOffsetY = offsetY
            return false
        }

        let minOffsetY = -topInset
        let maxOffsetY = max(minOffsetY, contentHeight + bottomInset - boundsHeight)
        let scrollableRange = maxOffsetY - minOffsetY

        // Never collapse pages that aren't tall enough to meaningfully scroll.
        guard scrollableRange > collapseThreshold + topRevealMargin else {
            isCollapsed = false
            accumulatedDelta = 0
            lastOffsetY = offsetY
            return false
        }

        // Near or above the top edge: always reveal full chrome.
        if offsetY <= minOffsetY + topRevealMargin {
            isCollapsed = false
            accumulatedDelta = 0
            lastOffsetY = offsetY
            return false
        }

        // Ignore rubber-band bounce past the bottom edge.
        if offsetY >= maxOffsetY {
            lastOffsetY = offsetY
            return isCollapsed
        }

        guard let previous = lastOffsetY else {
            lastOffsetY = offsetY
            return isCollapsed
        }

        let delta = offsetY - previous
        lastOffsetY = offsetY
        guard delta != 0 else { return isCollapsed }

        // Reset accumulation on direction reversal so micro-jiggles don't flicker.
        if (delta > 0 && accumulatedDelta < 0) || (delta < 0 && accumulatedDelta > 0) {
            accumulatedDelta = delta
        } else {
            accumulatedDelta += delta
        }

        if !isCollapsed, accumulatedDelta >= collapseThreshold {
            isCollapsed = true
            accumulatedDelta = 0
        } else if isCollapsed, accumulatedDelta <= -expandThreshold {
            isCollapsed = false
            accumulatedDelta = 0
        }

        return isCollapsed
    }
}

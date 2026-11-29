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

/// Pure helpers for decoding favicon payloads, resolving address-bar input,
/// and laying out top browser chrome.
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

    /// Resolve address-bar submission into either a direct `http`/`https` URL
    /// or a Google Search URL when the input looks like a search query.
    ///
    /// - Explicit `http://` / `https://` URLs (without whitespace) are kept as-is.
    /// - `localhost` (with optional `:port`/`/path`), IPv4/IPv6 addresses, explicit
    ///   `host:port` authorities, and dot-separated hostnames without whitespace
    ///   resolve as URLs (`http://` for localhost, `*.localhost`, `*.local`, private/local
    ///   IPs, and explicit non-443 `:port`; `https://` otherwise).
    /// - Anything else (contains whitespace, or bare word with no `.`, no `:`, and not
    ///   `localhost`) routes to `https://www.google.com/search?q=<encoded>`.
    static func resolveAddressBarInput(_ raw: String) -> URL? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }

        // Whitespace anywhere inside the input is always a search query.
        if trimmed.contains(where: \.isWhitespace) {
            return googleSearchURL(for: trimmed)
        }

        let lower = trimmed.lowercased()
        // Explicit http:// or https:// scheme.
        if lower.hasPrefix("http://") || lower.hasPrefix("https://") {
            if let url = URL(string: trimmed), let host = url.host, !host.isEmpty {
                return url
            }
            return googleSearchURL(for: trimmed)
        }

        // Bare unbracketed IPv6 loopback (`::1`, `::1/path`, `::1?q`, `::1#h`).
        if trimmed == "::1" || trimmed.hasPrefix("::1/") || trimmed.hasPrefix("::1?") || trimmed.hasPrefix("::1#") {
            let suffix = trimmed.dropFirst("::1".count)
            return URL(string: "http://[::1]\(suffix)")
        }

        let authorityEnd = trimmed.firstIndex(where: { $0 == "/" || $0 == "?" || $0 == "#" }) ?? trimmed.endIndex
        let authority = String(trimmed[..<authorityEnd])
        let suffix = String(trimmed[authorityEnd...])
        guard !authority.isEmpty else {
            return googleSearchURL(for: trimmed)
        }

        // Bracketed IPv6 literal, e.g. `[::1]`, `[::1]:5173/app`, `[2001:db8::1]`.
        if authority.hasPrefix("[") {
            guard let closeBracket = authority.firstIndex(of: "]") else {
                return googleSearchURL(for: trimmed)
            }
            let inner = String(authority[authority.index(after: authority.startIndex)..<closeBracket])
            guard isIPv6Literal(inner) else {
                return googleSearchURL(for: trimmed)
            }
            let afterBracket = authority[authority.index(after: closeBracket)...]
            var explicitPort: UInt16?
            if !afterBracket.isEmpty {
                guard afterBracket.hasPrefix(":"),
                      let port = parsePort(afterBracket.dropFirst())
                else {
                    return googleSearchURL(for: trimmed)
                }
                explicitPort = port
            }
            let scheme = prefersHTTPForIPv6(inner, explicitPort: explicitPort) ? "http" : "https"
            return URL(string: "\(scheme)://\(trimmed)") ?? googleSearchURL(for: trimmed)
        }

        // Unbracketed IPv6 literal (e.g. `fe80::1`, `2001:db8::1/status`).
        if isIPv6Literal(authority) {
            let scheme = prefersHTTPForIPv6(authority, explicitPort: nil) ? "http" : "https"
            return URL(string: "\(scheme)://[\(authority)]\(suffix)") ?? googleSearchURL(for: trimmed)
        }

        // Split optional `:port` (only valid if digits 1...65535 after the single `:`).
        let hostPart: String
        let explicitPort: UInt16?
        if let colon = authority.lastIndex(of: ":") {
            let candidateHost = String(authority[..<colon])
            let portSlice = authority[authority.index(after: colon)...]
            guard !candidateHost.isEmpty,
                  !candidateHost.contains(":"),
                  let port = parsePort(portSlice)
            else {
                return googleSearchURL(for: trimmed)
            }
            hostPart = candidateHost
            explicitPort = port
        } else {
            hostPart = authority
            explicitPort = nil
        }

        let normalizedHost = stripTrailingDots(hostPart.lowercased())
        guard !normalizedHost.isEmpty else {
            return googleSearchURL(for: trimmed)
        }

        // `localhost` (with optional `:port`/`/path`).
        if normalizedHost == "localhost" {
            let scheme = explicitPort == 443 ? "https" : "http"
            return URL(string: "\(scheme)://\(trimmed)") ?? googleSearchURL(for: trimmed)
        }

        // IPv4 address (e.g. `127.0.0.1`, `100.64.1.2`, `192.168.1.1:8080/api`).
        if let ipv4 = parseIPv4(normalizedHost) {
            let scheme: String
            if let port = explicitPort {
                scheme = port == 443 ? "https" : "http"
            } else {
                scheme = isPrivateOrLocalIPv4(ipv4) ? "http" : "https"
            }
            return URL(string: "\(scheme)://\(trimmed)") ?? googleSearchURL(for: trimmed)
        }

        // Explicit `host:port` (e.g. `dev-box:3000/status`) or dot-separated hostname (`atlas.int-x.ai/queue`).
        if let port = explicitPort {
            guard isValidHostLabelSequence(normalizedHost) else {
                return googleSearchURL(for: trimmed)
            }
            let scheme = port == 443 ? "https" : "http"
            return URL(string: "\(scheme)://\(trimmed)") ?? googleSearchURL(for: trimmed)
        }

        if normalizedHost.contains("."), isValidMultiLabelHostname(normalizedHost) {
            let scheme = (hasNonEmptyLabel(normalizedHost, suffix: ".localhost")
                || hasNonEmptyLabel(normalizedHost, suffix: ".local")) ? "http" : "https"
            return URL(string: "\(scheme)://\(trimmed)") ?? googleSearchURL(for: trimmed)
        }

        // Bare word without `.`, without `:port`, and not `localhost` -> Google Search.
        return googleSearchURL(for: trimmed)
    }

    /// Build a Google Search URL with RFC 3986 query-value percent encoding
    /// (including `+`, `&`, `=`, `#`, `%`, spaces, and non-ASCII UTF-8).
    static func googleSearchURL(for query: String) -> URL? {
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        guard let encoded = trimmed.addingPercentEncoding(withAllowedCharacters: queryValueAllowed) else {
            return nil
        }
        return URL(string: "https://www.google.com/search?q=\(encoded)")
    }

    private static let queryValueAllowed: CharacterSet = {
        var allowed = CharacterSet()
        allowed.insert(charactersIn: "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~")
        return allowed
    }()

    private static func parsePort(_ slice: Substring) -> UInt16? {
        guard !slice.isEmpty, slice.allSatisfy({ $0.isASCII && $0.isNumber }),
              let value = UInt16(slice), value > 0
        else { return nil }
        return value
    }

    private static func stripTrailingDots(_ host: String) -> String {
        var out = host
        while out.hasSuffix(".") {
            out.removeLast()
        }
        return out
    }

    private static func hasNonEmptyLabel(_ host: String, suffix: String) -> Bool {
        host.hasSuffix(suffix) && host.count > suffix.count
    }

    private static func isValidHostLabel(_ label: Substring) -> Bool {
        guard !label.isEmpty, !label.hasPrefix("-"), !label.hasSuffix("-") else { return false }
        return label.allSatisfy { ch in
            !ch.isASCII || ch.isLetter || ch.isNumber || ch == "-"
        }
    }

    private static func isValidHostLabelSequence(_ host: String) -> Bool {
        let labels = host.split(separator: ".", omittingEmptySubsequences: false)
        guard !labels.isEmpty else { return false }
        return labels.allSatisfy(isValidHostLabel)
    }

    private static func isValidMultiLabelHostname(_ host: String) -> Bool {
        let labels = host.split(separator: ".", omittingEmptySubsequences: false)
        guard labels.count >= 2 else { return false }
        return labels.allSatisfy(isValidHostLabel)
    }

    private static func parseIPv4(_ host: String) -> (UInt8, UInt8, UInt8, UInt8)? {
        let parts = host.split(separator: ".", omittingEmptySubsequences: false)
        guard parts.count == 4 else { return nil }
        var octets: [UInt8] = []
        octets.reserveCapacity(4)
        for part in parts {
            guard !part.isEmpty, part.allSatisfy(\.isASCII), part.allSatisfy(\.isNumber),
                  let value = UInt8(part)
            else { return nil }
            octets.append(value)
        }
        return (octets[0], octets[1], octets[2], octets[3])
    }

    private static func isPrivateOrLocalIPv4(_ ip: (UInt8, UInt8, UInt8, UInt8)) -> Bool {
        switch ip.0 {
        case 127, 10, 0:
            return true
        case 100:
            return (64...127).contains(ip.1)
        case 169:
            return ip.1 == 254
        case 172:
            return (16...31).contains(ip.1)
        case 192:
            return ip.1 == 168
        default:
            return false
        }
    }

    private static func isIPv6Literal(_ raw: String) -> Bool {
        let lower = raw.lowercased()
        let colonCount = lower.filter { $0 == ":" }.count
        guard colonCount >= 2 else { return false }
        return lower.allSatisfy { ch in
            (ch >= "0" && ch <= "9") || (ch >= "a" && ch <= "f") || ch == ":" || ch == "."
        }
    }

    private static func prefersHTTPForIPv6(_ raw: String, explicitPort: UInt16?) -> Bool {
        if let port = explicitPort {
            return port != 443
        }
        let lower = raw.lowercased()
        return lower == "::1"
            || lower == "0:0:0:0:0:0:0:1"
            || lower.hasPrefix("fe80:")
            || lower.hasPrefix("fc")
            || lower.hasPrefix("fd")
    }
}

/// Saved per-chat / per-agent browser state so reopening the browser pane
/// continues on the last visited URL and proxy host.
struct ProxiedBrowserSession: Codable, Equatable {
    let url: String
    /// `nil` represents Direct browsing (no proxy).
    let deviceId: String?
}

/// Resolved initial URL and proxy host when presenting `ProxiedBrowserViewController`.
struct ProxiedBrowserLaunchState: Equatable {
    let url: URL?
    let deviceId: String?
}

/// Lightweight `UserDefaults`-backed store persisting the last browser session
/// per `scopeKey` (chat ID, root chat ID, or `"global"`).
struct ProxiedBrowserSessionStore {
    private static let keyPrefix = "zeron.proxiedBrowser.session."
    private let defaults: UserDefaults

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
    }

    static func storageKey(for scopeKey: String) -> String {
        "\(keyPrefix)\(scopeKey)"
    }

    func load(scopeKey: String?) -> ProxiedBrowserSession? {
        guard let scope = normalizedScope(scopeKey),
              let data = defaults.data(forKey: Self.storageKey(for: scope))
        else { return nil }
        return try? JSONDecoder().decode(ProxiedBrowserSession.self, from: data)
    }

    func save(_ session: ProxiedBrowserSession, scopeKey: String?) {
        guard let scope = normalizedScope(scopeKey) else { return }
        let trimmedURL = session.url.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmedURL.isEmpty,
              let data = try? JSONEncoder().encode(ProxiedBrowserSession(url: trimmedURL, deviceId: session.deviceId))
        else { return }
        defaults.set(data, forKey: Self.storageKey(for: scope))
    }

    func clear(scopeKey: String?) {
        guard let scope = normalizedScope(scopeKey) else { return }
        defaults.removeObject(forKey: Self.storageKey(for: scope))
    }

    func resolveLaunchState(
        explicitURL: URL?,
        explicitDeviceId: String?,
        defaultDeviceId: String?,
        scopeKey: String?
    ) -> ProxiedBrowserLaunchState {
        if let explicitURL {
            return ProxiedBrowserLaunchState(
                url: explicitURL,
                deviceId: explicitDeviceId ?? defaultDeviceId
            )
        }
        if let saved = load(scopeKey: scopeKey),
           let savedURL = URL(string: saved.url),
           let scheme = savedURL.scheme?.lowercased(),
           scheme == "http" || scheme == "https" {
            return ProxiedBrowserLaunchState(
                url: savedURL,
                deviceId: explicitDeviceId ?? saved.deviceId
            )
        }
        return ProxiedBrowserLaunchState(
            url: nil,
            deviceId: explicitDeviceId ?? defaultDeviceId
        )
    }

    private func normalizedScope(_ scopeKey: String?) -> String? {
        guard let trimmed = scopeKey?.trimmingCharacters(in: .whitespacesAndNewlines),
              !trimmed.isEmpty
        else { return nil }
        return trimmed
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

        // Never auto-collapse pages that aren't tall enough to meaningfully scroll,
        // while preserving an explicit manual collapse (e.g. on 100vh SPAs).
        guard scrollableRange > collapseThreshold + topRevealMargin else {
            accumulatedDelta = 0
            lastOffsetY = offsetY
            return isCollapsed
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

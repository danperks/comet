import SafariServices
import UIKit

/// One ordered attempt to hand a Slack web link off to the native Slack iOS app.
enum SlackOpenTarget: Equatable {
    /// Opened with `UIApplication.shared.open(_:options:)` using `[.universalLinksOnly: true]`.
    case universalLink(URL)
    /// Opened with `UIApplication.shared.open(_:options:)` using `[:]` (e.g. `slack://...`).
    case deepLink(URL)

    var url: URL {
        switch self {
        case .universalLink(let url), .deepLink(let url): url
        }
    }
}

/// How a transcript or pill link should leave the app.
enum LinkHandoff: Equatable {
    /// In-app Safari. Universal links are not consulted.
    case inAppBrowser
    /// Ordered attempts to open Slack (`universalLinksOnly` and/or `slack://`),
    /// falling back to in-app Safari with `fallback` (the original web URL) if all fail.
    case slackApp(targets: [SlackOpenTarget], fallback: URL)
    /// Non-http schemes (custom, `mailto`, …).
    case system

    var isSlackApp: Bool {
        if case .slackApp = self { return true }
        return false
    }
}

enum SlackPermalink {
    /// Subdomains of `slack.com` that are non-app web/API surfaces and should stay in Safari.
    private static let excludedSubdomains: Set<String> = [
        "api", "hooks", "mcp", "status", "edgeapi", "files", "downloads", "get",
    ]

    /// Path prefixes covered by Slack's AASA that can open directly as universal links.
    private static let universalLinkPrefixes: Set<String> = [
        "canvas", "files", "lists", "huddle", "calls", "team",
    ]

    /// A Slack message permalink: `https://<workspace>.slack.com/archives/<C|G|D…>/p<digits>`
    /// with an optional `thread_ts` query. Enterprise Grid hosts (`*.enterprise.slack.com`) match.
    static func isMessagePermalink(_ url: URL) -> Bool {
        guard validSlackHost(for: url) != nil else { return false }
        let parts = pathSegments(of: url)
        guard parts.count == 3, parts[0] == "archives" else { return false }
        return isChannelID(parts[1]) && isMessagePermalinkSegment(parts[2])
    }

    static func handoff(for url: URL) -> LinkHandoff {
        let scheme = url.scheme?.lowercased()
        if scheme != "http" && scheme != "https" { return .system }
        guard let host = validSlackHost(for: url) else { return .inAppBrowser }

        let parts = pathSegments(of: url)
        guard let first = parts.first else { return .inAppBrowser }

        let queryItems = URLComponents(url: url, resolvingAgainstBaseURL: true)?.queryItems ?? []
        let isEnterpriseMultiLevel = isMultiLevelSlackHost(host)
        let universalURL = httpsURL(url)

        switch first {
        case "client":
            return clientHandoff(parts: parts, queryItems: queryItems, originalURL: url)
        case "app_redirect":
            return appRedirectHandoff(parts: parts, queryItems: queryItems, originalURL: url)
        case "archives":
            return archivesHandoff(
                parts: parts,
                queryItems: queryItems,
                universalURL: universalURL,
                isEnterpriseMultiLevel: isEnterpriseMultiLevel,
                originalURL: url
            )
        case "docs":
            return docsHandoff(
                parts: parts,
                universalURL: universalURL,
                isEnterpriseMultiLevel: isEnterpriseMultiLevel,
                originalURL: url
            )
        case "messages":
            return messagesHandoff(
                parts: parts,
                queryItems: queryItems,
                universalURL: universalURL,
                isEnterpriseMultiLevel: isEnterpriseMultiLevel,
                originalURL: url
            )
        default:
            guard parts.count >= 2, universalLinkPrefixes.contains(first) else {
                return .inAppBrowser
            }
            var targets: [SlackOpenTarget] = [.universalLink(universalURL)]
            if isEnterpriseMultiLevel, let normalized = normalizedToSlackHost(universalURL) {
                targets.append(.universalLink(normalized))
            }
            return .slackApp(targets: targets, fallback: url)
        }
    }

    /// Opens `url` using `handoff(for:)`: walks ordered Slack app targets asynchronously on
    /// the main queue and presents `SFSafariViewController` with the original URL only if all fail.
    @MainActor
    static func open(_ url: URL, from vc: UIViewController) {
        performHandoff(
            handoff(for: url),
            originalURL: url,
            tryOpen: { target, completion in
                let options: [UIApplication.OpenExternalURLOptionsKey: Any] = switch target {
                case .universalLink: [.universalLinksOnly: true]
                case .deepLink: [:]
                }
                UIApplication.shared.open(target.url, options: options) { opened in
                    DispatchQueue.main.async { completion(opened) }
                }
            },
            openSystem: { target in
                UIApplication.shared.open(target)
            },
            openInAppBrowser: { [weak vc] fallback in
                guard let vc else { return }
                presentBrowser(fallback, from: vc)
            }
        )
    }

    /// Executes a `LinkHandoff` with injectable openers (shared by `open(_:from:)` and tests).
    static func performHandoff(
        _ handoff: LinkHandoff,
        originalURL: URL,
        tryOpen: @escaping (SlackOpenTarget, @escaping (Bool) -> Void) -> Void,
        openSystem: (URL) -> Void,
        openInAppBrowser: @escaping (URL) -> Void
    ) {
        switch handoff {
        case .slackApp(let targets, let fallback):
            attempt(targets[...], fallback: fallback, tryOpen: tryOpen, openInAppBrowser: openInAppBrowser)
        case .inAppBrowser:
            openInAppBrowser(originalURL)
        case .system:
            openSystem(originalURL)
        }
    }

    private static func attempt(
        _ remaining: ArraySlice<SlackOpenTarget>,
        fallback: URL,
        tryOpen: @escaping (SlackOpenTarget, @escaping (Bool) -> Void) -> Void,
        openInAppBrowser: @escaping (URL) -> Void
    ) {
        guard let next = remaining.first else {
            openInAppBrowser(fallback)
            return
        }
        tryOpen(next) { opened in
            guard !opened else { return }
            attempt(remaining.dropFirst(), fallback: fallback, tryOpen: tryOpen, openInAppBrowser: openInAppBrowser)
        }
    }

    @MainActor
    private static func presentBrowser(_ url: URL, from vc: UIViewController) {
        let safari = SFSafariViewController(url: url)
        vc.present(safari, animated: true)
    }

    // MARK: - Route Handlers

    /// `https://app.slack.com/client/<team>[/<channel>[/thread/<chan>-<ts> | /<ts> | /p<digits>]]`
    /// `/client/*` is not in Slack's AASA, so rewrite to `slack://` deep links.
    private static func clientHandoff(parts: [String], queryItems: [URLQueryItem], originalURL: URL) -> LinkHandoff {
        guard parts.count >= 2, isTeamID(parts[1]) else { return .inAppBrowser }
        let team = parts[1]

        if parts.count == 2 {
            guard let deepLink = slackOpenURL(team: team) else { return .inAppBrowser }
            return .slackApp(targets: [.deepLink(deepLink)], fallback: originalURL)
        }

        let target = parts[2]

        if isChannelID(target) {
            if parts.count == 3 {
                let ts = queryTimestamp(queryItems)
                guard let deepLink = slackChannelURL(team: team, id: target, message: ts?.dotted) else {
                    return .inAppBrowser
                }
                return .slackApp(targets: [.deepLink(deepLink)], fallback: originalURL)
            }
            if parts.count == 4, let ts = SlackTimestamp.parse(parts[3]) {
                guard let deepLink = slackChannelURL(team: team, id: target, message: ts.dotted) else {
                    return .inAppBrowser
                }
                return .slackApp(targets: [.deepLink(deepLink)], fallback: originalURL)
            }
            if parts.count == 5, parts[3] == "thread", let (threadChannel, ts) = parseThreadSlug(parts[4]) {
                guard let deepLink = slackChannelURL(team: team, id: threadChannel, message: ts.dotted) else {
                    return .inAppBrowser
                }
                return .slackApp(targets: [.deepLink(deepLink)], fallback: originalURL)
            }
            return .inAppBrowser
        }

        if isUserID(target), parts.count == 3 {
            guard let deepLink = slackUserURL(team: team, id: target) else { return .inAppBrowser }
            return .slackApp(targets: [.deepLink(deepLink)], fallback: originalURL)
        }

        // Threads view: `/client/<team>/threads/thread/<threadChan>-<ts>`
        if parts.count == 5, parts[3] == "thread", let (threadChannel, ts) = parseThreadSlug(parts[4]) {
            guard let deepLink = slackChannelURL(team: team, id: threadChannel, message: ts.dotted) else {
                return .inAppBrowser
            }
            return .slackApp(targets: [.deepLink(deepLink)], fallback: originalURL)
        }

        return .inAppBrowser
    }

    /// `https://[*.]slack.com/app_redirect?channel=<id>[&team=<team>][&message_ts=<ts>|&thread_ts=<ts>]`
    /// `/app_redirect` is not in Slack's AASA, so rewrite to `slack://` (when `team` is present)
    /// and/or `https://slack.com/archives/<channel>[/p<nodot_ts>]`.
    private static func appRedirectHandoff(parts: [String], queryItems: [URLQueryItem], originalURL: URL) -> LinkHandoff {
        guard parts.count == 1 else { return .inAppBrowser }

        let channel = queryValue("channel", in: queryItems)
        let team = queryValue("team", in: queryItems).flatMap { isTeamID($0) ? $0 : nil }
        let messageTS = queryValue("message_ts", in: queryItems).flatMap(SlackTimestamp.parse)
        let threadTS = queryValue("thread_ts", in: queryItems).flatMap(SlackTimestamp.parse)
        let effectiveTS = messageTS ?? threadTS

        if let channel {
            if isChannelID(channel) {
                var targets: [SlackOpenTarget] = []
                if let team, let deepLink = slackChannelURL(team: team, id: channel, message: effectiveTS?.dotted) {
                    targets.append(.deepLink(deepLink))
                }
                let preservedThreadTS = (messageTS != nil && threadTS != nil && messageTS != threadTS) ? threadTS : nil
                if let archiveURL = slackArchiveURL(channel: channel, timestamp: effectiveTS, threadTS: preservedThreadTS) {
                    targets.append(.universalLink(archiveURL))
                }
                return targets.isEmpty ? .inAppBrowser : .slackApp(targets: targets, fallback: originalURL)
            }
            if isUserID(channel), let team, let deepLink = slackUserURL(team: team, id: channel) {
                return .slackApp(targets: [.deepLink(deepLink)], fallback: originalURL)
            }
            // Channel name (e.g. `channel=general`) or unrecognized ID: let Slack web resolve it.
            return .inAppBrowser
        }

        if let team, let deepLink = slackOpenURL(team: team) {
            return .slackApp(targets: [.deepLink(deepLink)], fallback: originalURL)
        }

        return .inAppBrowser
    }

    /// `/archives/<C|G|D…>` and `/archives/<C|G|D…>/p<digits>[?thread_ts=…]`
    private static func archivesHandoff(
        parts: [String],
        queryItems: [URLQueryItem],
        universalURL: URL,
        isEnterpriseMultiLevel: Bool,
        originalURL: URL
    ) -> LinkHandoff {
        guard parts.count == 2 || parts.count == 3 else { return .inAppBrowser }
        let channel = parts[1]
        guard isChannelID(channel) else { return .inAppBrowser }

        var messageTS: SlackTimestamp?
        if parts.count == 3 {
            guard isMessagePermalinkSegment(parts[2]), let parsed = SlackTimestamp.parse(parts[2]) else {
                return .inAppBrowser
            }
            messageTS = parsed
        }

        var targets: [SlackOpenTarget] = [.universalLink(universalURL)]
        if let team = queryValue("team", in: queryItems), isTeamID(team) {
            let ts = messageTS ?? queryTimestamp(queryItems)
            if let deepLink = slackChannelURL(team: team, id: channel, message: ts?.dotted) {
                targets.append(.deepLink(deepLink))
            }
        }
        if isEnterpriseMultiLevel, let normalized = normalizedToSlackHost(universalURL) {
            targets.append(.universalLink(normalized))
        }
        return .slackApp(targets: targets, fallback: originalURL)
    }

    /// `/docs/<team>/<fileId>[/...]`
    private static func docsHandoff(
        parts: [String],
        universalURL: URL,
        isEnterpriseMultiLevel: Bool,
        originalURL: URL
    ) -> LinkHandoff {
        guard parts.count >= 3, isTeamID(parts[1]), isFileID(parts[2]) else { return .inAppBrowser }
        let team = parts[1]
        let fileId = parts[2]

        var targets: [SlackOpenTarget] = [.universalLink(universalURL)]
        if let deepLink = slackFileURL(team: team, id: fileId) {
            targets.append(.deepLink(deepLink))
        }
        if isEnterpriseMultiLevel, let normalized = normalizedToSlackHost(universalURL) {
            targets.append(.universalLink(normalized))
        }
        return .slackApp(targets: targets, fallback: originalURL)
    }

    /// `/messages/<C|G|D…>[/...]`
    private static func messagesHandoff(
        parts: [String],
        queryItems: [URLQueryItem],
        universalURL: URL,
        isEnterpriseMultiLevel: Bool,
        originalURL: URL
    ) -> LinkHandoff {
        guard parts.count >= 2, isChannelID(parts[1]) else { return .inAppBrowser }
        let channel = parts[1]
        let messageSegment: String? = (parts.count >= 3 && isMessagePermalinkSegment(parts[2])) ? parts[2] : nil
        let messageTS = messageSegment.flatMap(SlackTimestamp.parse)

        var targets: [SlackOpenTarget] = [.universalLink(universalURL)]
        if let team = queryValue("team", in: queryItems), isTeamID(team) {
            let ts = messageTS ?? queryTimestamp(queryItems)
            if let deepLink = slackChannelURL(team: team, id: channel, message: ts?.dotted) {
                targets.append(.deepLink(deepLink))
            }
        }
        if isEnterpriseMultiLevel,
           let normalized = normalizedMessagesToSlackArchives(channel: channel, messageSegment: messageSegment, originalURL: universalURL) {
            targets.append(.universalLink(normalized))
        }
        return .slackApp(targets: targets, fallback: originalURL)
    }

    // MARK: - Validation & URL Builders

    private struct SlackTimestamp: Equatable {
        let dotted: String
        let permalinkSegment: String

        static func parse(_ raw: String) -> SlackTimestamp? {
            guard !raw.isEmpty else { return nil }
            if raw.first == "p" {
                let digits = raw.dropFirst()
                guard !digits.isEmpty, digits.allSatisfy(isASCIIDigit) else { return nil }
                let dotted: String = if digits.count > 6 {
                    "\(digits.dropLast(6)).\(digits.suffix(6))"
                } else {
                    String(digits)
                }
                return SlackTimestamp(dotted: dotted, permalinkSegment: raw)
            }
            if raw.contains(".") {
                let halves = raw.split(separator: ".", omittingEmptySubsequences: false)
                guard halves.count == 2,
                      !halves[0].isEmpty, !halves[1].isEmpty,
                      halves[0].allSatisfy(isASCIIDigit),
                      halves[1].allSatisfy(isASCIIDigit) else {
                    return nil
                }
                let fraction = String(halves[1])
                let paddedFraction = fraction.count < 6
                    ? fraction + String(repeating: "0", count: 6 - fraction.count)
                    : fraction
                return SlackTimestamp(dotted: raw, permalinkSegment: "p\(halves[0])\(paddedFraction)")
            }
            if raw.count >= 10, raw.allSatisfy(isASCIIDigit) {
                return SlackTimestamp(
                    dotted: "\(raw.dropLast(6)).\(raw.suffix(6))",
                    permalinkSegment: "p\(raw)"
                )
            }
            return nil
        }

        private static func isASCIIDigit(_ c: Character) -> Bool {
            c.isASCII && c.isNumber
        }
    }

    private static func validSlackHost(for url: URL) -> String? {
        guard let scheme = url.scheme?.lowercased(), scheme == "http" || scheme == "https" else {
            return nil
        }
        if let port = url.port {
            let expected = scheme == "https" ? 443 : 80
            guard port == expected else { return nil }
        }
        guard let host = url.host?.lowercased(), !host.isEmpty else { return nil }
        let labels = host.split(separator: ".", omittingEmptySubsequences: false).map(String.init)
        guard !labels.contains("") else { return nil }
        if labels == ["slack", "com"] { return host }
        guard labels.count >= 3, labels.suffix(2) == ["slack", "com"] else { return nil }
        if labels.count == 3, excludedSubdomains.contains(labels[0]) { return nil }
        return host
    }

    /// Enterprise Grid hosts (`<org>.enterprise.slack.com`) have 4+ DNS labels, which Apple's
    /// single-level `*.slack.com` universal-link wildcard does not match unless explicitly listed.
    private static func isMultiLevelSlackHost(_ host: String) -> Bool {
        host.split(separator: ".").count > 3
    }

    private static func pathSegments(of url: URL) -> [String] {
        url.path.split(separator: "/").map(String.init)
    }

    private static func isSlackID(_ value: String, prefixes: Set<Character>) -> Bool {
        guard value.count >= 2, let first = value.first, prefixes.contains(first) else { return false }
        return value.dropFirst().allSatisfy { $0.isASCII && ($0.isUppercase || $0.isNumber) }
    }

    private static func isTeamID(_ value: String) -> Bool { isSlackID(value, prefixes: ["T", "E"]) }
    private static func isChannelID(_ value: String) -> Bool { isSlackID(value, prefixes: ["C", "G", "D"]) }
    private static func isUserID(_ value: String) -> Bool { isSlackID(value, prefixes: ["U", "W"]) }
    private static func isFileID(_ value: String) -> Bool { isSlackID(value, prefixes: ["F"]) }

    private static func isMessagePermalinkSegment(_ value: String) -> Bool {
        guard value.count > 1, value.first == "p" else { return false }
        return value.dropFirst().allSatisfy { $0.isASCII && $0.isNumber }
    }

    private static func parseThreadSlug(_ slug: String) -> (channel: String, ts: SlackTimestamp)? {
        let pieces = slug.split(separator: "-", maxSplits: 1, omittingEmptySubsequences: false)
        guard pieces.count == 2 else { return nil }
        let channel = String(pieces[0])
        let rawTS = String(pieces[1])
        guard isChannelID(channel), let ts = SlackTimestamp.parse(rawTS) else { return nil }
        return (channel, ts)
    }

    private static func queryValue(_ name: String, in items: [URLQueryItem]) -> String? {
        guard let value = items.first(where: { $0.name == name })?.value, !value.isEmpty else {
            return nil
        }
        return value
    }

    private static func queryTimestamp(_ items: [URLQueryItem]) -> SlackTimestamp? {
        queryValue("message_ts", in: items).flatMap(SlackTimestamp.parse)
            ?? queryValue("thread_ts", in: items).flatMap(SlackTimestamp.parse)
    }

    private static func httpsURL(_ url: URL) -> URL {
        guard url.scheme != "https",
              var components = URLComponents(url: url, resolvingAgainstBaseURL: true) else {
            return url
        }
        components.scheme = "https"
        if components.port == 80 { components.port = nil }
        return components.url ?? url
    }

    private static func normalizedToSlackHost(_ url: URL) -> URL? {
        guard var components = URLComponents(url: url, resolvingAgainstBaseURL: true) else { return nil }
        components.scheme = "https"
        components.host = "slack.com"
        components.port = nil
        return components.url
    }

    private static func normalizedMessagesToSlackArchives(
        channel: String,
        messageSegment: String?,
        originalURL: URL
    ) -> URL? {
        guard var components = URLComponents(url: originalURL, resolvingAgainstBaseURL: true) else { return nil }
        components.scheme = "https"
        components.host = "slack.com"
        components.port = nil
        components.path = messageSegment.map { "/archives/\(channel)/\($0)" } ?? "/archives/\(channel)"
        return components.url
    }

    private static func slackArchiveURL(channel: String, timestamp: SlackTimestamp?, threadTS: SlackTimestamp?) -> URL? {
        var components = URLComponents()
        components.scheme = "https"
        components.host = "slack.com"
        components.path = timestamp.map { "/archives/\(channel)/\($0.permalinkSegment)" } ?? "/archives/\(channel)"
        if let threadTS {
            components.queryItems = [URLQueryItem(name: "thread_ts", value: threadTS.dotted)]
        }
        return components.url
    }

    private static func slackOpenURL(team: String) -> URL? {
        var components = URLComponents()
        components.scheme = "slack"
        components.host = "open"
        components.queryItems = [URLQueryItem(name: "team", value: team)]
        return components.url
    }

    private static func slackChannelURL(team: String, id: String, message: String?) -> URL? {
        var components = URLComponents()
        components.scheme = "slack"
        components.host = "channel"
        var items = [
            URLQueryItem(name: "team", value: team),
            URLQueryItem(name: "id", value: id),
        ]
        if let message {
            items.append(URLQueryItem(name: "message", value: message))
        }
        components.queryItems = items
        return components.url
    }

    private static func slackUserURL(team: String, id: String) -> URL? {
        var components = URLComponents()
        components.scheme = "slack"
        components.host = "user"
        components.queryItems = [
            URLQueryItem(name: "team", value: team),
            URLQueryItem(name: "id", value: id),
        ]
        return components.url
    }

    private static func slackFileURL(team: String, id: String) -> URL? {
        var components = URLComponents()
        components.scheme = "slack"
        components.host = "file"
        components.queryItems = [
            URLQueryItem(name: "team", value: team),
            URLQueryItem(name: "id", value: id),
        ]
        return components.url
    }
}

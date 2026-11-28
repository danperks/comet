import Foundation

/// How a transcript link should leave the app.
enum LinkHandoff: Equatable {
    /// In-app Safari. Universal links are not consulted.
    case inAppBrowser
    /// `UIApplication.open` with `universalLinksOnly`, then in-app Safari if Slack is not installed.
    case slackApp
    /// Non-http schemes (custom, `mailto`, …).
    case system
}

enum SlackPermalink {
    /// A Slack message permalink: `https://<workspace>.slack.com/archives/<C|G|D…>/p<digits>`
    /// with an optional `thread_ts` query. Enterprise Grid hosts (`*.enterprise.slack.com`) match.
    /// The workspace team id is not in the URL, so this does not build a `slack://` deep link.
    static func isMessagePermalink(_ url: URL) -> Bool {
        let scheme = url.scheme?.lowercased()
        guard scheme == "http" || scheme == "https" else { return false }
        guard let host = url.host?.lowercased() else { return false }
        guard host == "slack.com" || host.hasSuffix(".slack.com") else { return false }
        let parts = url.path.split(separator: "/").map(String.init)
        guard parts.count >= 3, parts[0] == "archives" else { return false }
        let channel = parts[1]
        guard let first = channel.first, first == "C" || first == "G" || first == "D" else { return false }
        let message = parts[2]
        guard message.count > 1, message.first == "p" else { return false }
        return message.dropFirst().allSatisfy(\.isNumber)
    }

    static func handoff(for url: URL) -> LinkHandoff {
        let scheme = url.scheme?.lowercased()
        if scheme != "http" && scheme != "https" { return .system }
        return isMessagePermalink(url) ? .slackApp : .inAppBrowser
    }
}

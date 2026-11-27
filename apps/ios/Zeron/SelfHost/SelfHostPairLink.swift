// `zeron://pair?v=1&origin=…` or `zeron://pair?v=2&origin=…&code=…&pin=…`
// opened from outside the app (the desktop's pairing QR scanned with the
// Camera app, or a shared link). Signed out, the phone asks before connecting
// to that self-hosted server, then signs in the same way the self-hosted
// sheet does. Signed in, it never switches servers on a link's say-so: it
// says so and leaves the session alone. The one exception is the same server:
// signed in there without a device key, a v2 link offers to pair one and
// restart on it in place, keeping everything on the phone.

import UIKit

enum SelfHostPairLink {
    /// Whether `url` is a pairing link at all (well formed or not).
    static func isPairLink(_ url: URL) -> Bool {
        url.scheme?.lowercased() == "zeron" && url.host?.lowercased() == "pair"
    }

    /// The server origin a pairing link carries.
    static func origin(_ url: URL) -> URL? {
        link(url)?.origin
    }

    /// The origin, and a v2 link's code and pin.
    static func link(_ url: URL) -> SelfHost.PairLink? {
        isPairLink(url) ? SelfHost.pairLink(url.absoluteString) : nil
    }

    /// What opening `link` does, given what the phone is signed in to.
    enum Action: Equatable {
        case malformed
        case connect
        case upgrade
        /// Already on that server (and nothing to upgrade).
        case alreadyThere
        case signedInElsewhere
    }

    static func action(for link: SelfHost.PairLink?, signedIn: Bool, stored: Credentials?, activeEdge: String?) -> Action {
        guard let link else { return .malformed }
        guard signedIn else { return .connect }
        if SelfHost.offersUpgrade(link, stored: stored, activeEdge: activeEdge) { return .upgrade }
        return activeEdge == link.origin.absoluteString ? .alreadyThere : .signedInElsewhere
    }

    /// Handle `url` if it is a pairing link. `false` for every other URL.
    @MainActor
    @discardableResult
    static func open(_ url: URL, app: AppModel?, window: UIWindow?) -> Bool {
        guard isPairLink(url) else { return false }
        let link = link(url)
        // A cold launch hands the link over before the root is on screen.
        DispatchQueue.main.async {
            guard let app, let host = topController(window) else { return }
            present(link: link, raw: url.absoluteString, app: app, from: host)
        }
        return true
    }

    @MainActor
    private static func present(link: SelfHost.PairLink?, raw: String, app: AppModel, from host: UIViewController) {
        let action = action(for: link, signedIn: app.isSignedIn, stored: Credentials.stored(), activeEdge: SelfHost.activeEdge)
        guard let link, action != .malformed else {
            alert("Pairing link not recognised", "It doesn't include a server address.", from: host)
            return
        }
        let name = SelfHost.displayHost(link.origin)
        switch action {
        case .malformed, .alreadyThere:
            return
        case .signedInElsewhere:
            alert("Already signed in", "Sign out in Settings first to connect to \(name).", from: host)
        case .upgrade:
            let confirm = UIAlertController(
                title: "Use a device key for \(name)?",
                message: "This phone gets its own key for this server, so it keeps working once the server requires one. Your chats and settings stay as they are.",
                preferredStyle: .alert
            )
            confirm.addAction(UIAlertAction(title: "Not Now", style: .cancel))
            confirm.addAction(UIAlertAction(title: "Upgrade", style: .default) { _ in
                run("Pairing…", failure: "Couldn't upgrade", from: host) { try await app.upgradeSelfHost(link) }
            })
            host.present(confirm, animated: true)
        case .connect:
            let confirm = UIAlertController(
                title: "Connect to \(name)?",
                message: "Only connect to a self-hosted server you run. It gets full access to your Zeron workspace on this phone.",
                preferredStyle: .alert
            )
            confirm.addAction(UIAlertAction(title: "Cancel", style: .cancel))
            confirm.addAction(UIAlertAction(title: "Connect", style: .default) { _ in
                run("Connecting…", failure: "Couldn't connect", from: host) { try await app.signInSelfHost(raw) }
            })
            host.present(confirm, animated: true)
        }
    }

    @MainActor
    private static func run(_ title: String, failure: String, from host: UIViewController, _ work: @escaping @MainActor () async throws -> Void) {
        let progress = UIAlertController(title: title, message: nil, preferredStyle: .alert)
        host.present(progress, animated: true)
        Task { @MainActor in
            do {
                // On success the scene swaps its root, which dismisses these.
                try await work()
            } catch {
                progress.dismiss(animated: true) {
                    alert(failure, error.localizedDescription, from: host)
                }
            }
        }
    }

    @MainActor
    private static func alert(_ title: String, _ message: String, from host: UIViewController) {
        let alert = UIAlertController(title: title, message: message, preferredStyle: .alert)
        alert.addAction(UIAlertAction(title: "OK", style: .default))
        host.present(alert, animated: true)
    }

    @MainActor
    private static func topController(_ window: UIWindow?) -> UIViewController? {
        var top = window?.rootViewController
        while let presented = top?.presentedViewController, !presented.isBeingDismissed {
            top = presented
        }
        return top
    }
}

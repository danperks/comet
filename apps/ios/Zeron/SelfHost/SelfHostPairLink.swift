// `zeron://pair?v=1&origin=…` opened from outside the app (the desktop's
// pairing QR scanned with the Camera app, or a shared link). Signed out, the
// phone asks before connecting to that self-hosted server, then signs in the
// same way the self-hosted sheet does. Signed in, it never switches servers
// on a link's say-so: it says so and leaves the session alone.

import UIKit

enum SelfHostPairLink {
    /// Whether `url` is a pairing link at all (well formed or not).
    static func isPairLink(_ url: URL) -> Bool {
        url.scheme?.lowercased() == "zeron" && url.host?.lowercased() == "pair"
    }

    /// The server origin a pairing link carries.
    static func origin(_ url: URL) -> URL? {
        isPairLink(url) ? SelfHost.normalize(url.absoluteString) : nil
    }

    /// Handle `url` if it is a pairing link. `false` for every other URL.
    @MainActor
    @discardableResult
    static func open(_ url: URL, app: AppModel?, window: UIWindow?) -> Bool {
        guard isPairLink(url) else { return false }
        let origin = origin(url)
        // A cold launch hands the link over before the root is on screen.
        DispatchQueue.main.async {
            guard let app, let host = topController(window) else { return }
            present(origin: origin, app: app, from: host)
        }
        return true
    }

    @MainActor
    private static func present(origin: URL?, app: AppModel, from host: UIViewController) {
        guard let origin else {
            alert("Pairing link not recognised", "It doesn't include a server address.", from: host)
            return
        }
        let name = displayHost(origin)
        if app.isSignedIn {
            if SelfHost.activeEdge == origin.absoluteString { return }
            alert(
                "Already signed in",
                "Sign out in Settings first to connect to \(name).",
                from: host
            )
            return
        }
        let confirm = UIAlertController(
            title: "Connect to \(name)?",
            message: "Only connect to a self-hosted server you run. It gets full access to your Zeron workspace on this phone.",
            preferredStyle: .alert
        )
        confirm.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        confirm.addAction(UIAlertAction(title: "Connect", style: .default) { _ in
            connect(origin, app: app, from: host)
        })
        host.present(confirm, animated: true)
    }

    @MainActor
    private static func connect(_ origin: URL, app: AppModel, from host: UIViewController) {
        let progress = UIAlertController(title: "Connecting…", message: nil, preferredStyle: .alert)
        host.present(progress, animated: true)
        Task { @MainActor in
            do {
                // On success the scene swaps its root, which dismisses these.
                try await app.signInSelfHost(origin.absoluteString)
            } catch {
                progress.dismiss(animated: true) {
                    alert("Couldn't connect", error.localizedDescription, from: host)
                }
            }
        }
    }

    private static func displayHost(_ origin: URL) -> String {
        guard let host = origin.host else { return origin.absoluteString }
        return origin.port.map { "\(host):\($0)" } ?? host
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

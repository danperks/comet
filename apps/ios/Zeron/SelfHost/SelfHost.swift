// Signing in to a self-hosted edge (docs/SELFHOST.md).
//
// An `AUTH_MODE=none` edge treats every caller as its one fixed identity, so
// the URL is the whole credential: probe `/health`, take its `userId`/`orgId`,
// and run the core in its existing `.dev(userId, orgId)` mode against that
// edge (the bearer is ignored there).
//
// An edge with device keys (`AUTH_MODE=device-keys`, or `none` advertising an
// `edgePin` while devices enrol) pairs each phone's own key instead: a
// `zeron://pair?v=2&origin=…&code=…&pin=…` link carries a single-use code and
// the edge's pin, and the core makes the key and registers it
// (`pairSelfhostDevice`); the app runs on `.deviceKey` credentials.
//
// The edge URL is remembered next to the stored credentials, so the app
// restores it on launch; Sign out clears the credentials, which switches the
// app back to the production edge.

import Foundation
import UIKit

enum SelfHost {
    struct Identity: Equatable {
        var userId: String
        var orgId: String
    }

    /// What a pasted address, scanned QR code or opened link carries.
    struct PairLink: Equatable {
        var origin: URL
        /// v2 links: the single-use pairing code and the edge's pin.
        var code: String?
        var pin: String?
    }

    /// What a self-hosted edge's `/health` says.
    struct EdgeHealth: Equatable {
        /// `none` or `device-keys`.
        var auth: String
        var identity: Identity
        var edgePin: String?
    }

    enum Failure: LocalizedError, Equatable {
        case invalidURL
        case unreachable(String)
        case notSelfHosted(auth: String?)
        case needsPairingCode

        var errorDescription: String? {
            switch self {
            case .invalidURL:
                return "Enter the server's address, like http://192.168.1.20:8787."
            case let .unreachable(detail):
                return "Couldn't reach the server (\(detail)). Plain http:// only works for local-network addresses; a full domain name needs https://."
            case .notSelfHosted(auth: "workos"):
                return "This server uses Zeron accounts. Use Sign In instead."
            case .notSelfHosted(auth: "dev"):
                return "This is a development edge; it isn't supported here."
            case .notSelfHosted:
                return "That address isn't a self-hosted Zeron server."
            case .needsPairingCode:
                return "This server needs a pairing code. Scan the code in Zeron on your Mac (Settings → Devices)."
            }
        }
    }

    private static let edgeKey = "selfHostEdge"

    /// The last self-hosted edge signed in to (prefills the sheet).
    static var lastEdge: String? {
        get { UserDefaults.standard.string(forKey: edgeKey) }
        set { UserDefaults.standard.set(newValue, forKey: edgeKey) }
    }

    /// The edge the app should use: the self-hosted one while signed in to
    /// it, else nil (production).
    static var activeEdge: String? {
        switch Credentials.stored() {
        case .dev?, .deviceKey?: return lastEdge
        default: return nil
        }
    }

    /// A pasted URL, a bare `host:port`, or a scanned pairing code
    /// (`zeron://pair?v=1&origin=…`, `zeron://pair?v=2&origin=…&code=…&pin=…`,
    /// or the older `…/pair?token=…` link, whose token is ignored) → the
    /// edge's origin (scheme, host and port).
    static func normalize(_ raw: String) -> URL? {
        pairLink(raw)?.origin
    }

    /// [`normalize`], plus a v2 link's code and pin.
    static func pairLink(_ raw: String) -> PairLink? {
        var text = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        var code: String?
        var pin: String?
        if let url = URLComponents(string: text), url.scheme?.lowercased() == "zeron" {
            let items = url.queryItems ?? []
            func item(_ name: String) -> String? {
                items.first(where: { $0.name == name })?.value.flatMap { $0.isEmpty ? nil : $0 }
            }
            guard url.host == "pair", let origin = item("origin") else { return nil }
            text = origin
            code = item("code")
            pin = item("pin")
        }
        guard !text.isEmpty else { return nil }
        if !text.contains("://") {
            let host = text.split(separator: "/").first.map(String.init) ?? text
            text = (isLocalHost(host) ? "http://" : "https://") + text
        }
        guard let url = URLComponents(string: text),
              let scheme = url.scheme?.lowercased(), scheme == "http" || scheme == "https",
              let host = url.host, !host.isEmpty, url.user == nil, url.password == nil
        else { return nil }
        var origin = URLComponents()
        origin.scheme = scheme
        origin.host = host.lowercased()
        origin.port = url.port
        guard let originURL = origin.url else { return nil }
        return PairLink(origin: originURL, code: code, pin: pin)
    }

    /// Hosts iOS lets the app reach over plain http: IPs, `localhost`,
    /// `.local` names and unqualified names.
    static func isLocalHost(_ hostAndPort: String) -> Bool {
        let host: String
        if hostAndPort.hasPrefix("[") {
            host = String(hostAndPort.dropFirst().prefix { $0 != "]" })
        } else {
            host = String(hostAndPort.prefix { $0 != ":" }).lowercased()
        }
        if host == "localhost" || host.hasSuffix(".local") || !host.contains(".") { return true }
        return host.split(separator: ".").allSatisfy { UInt8($0) != nil } || host.contains(":")
    }

    private struct Health: Decodable {
        var auth: String?
        var userId: String?
        var orgId: String?
        var edgePin: String?
    }

    /// A `/health` body; only `auth: "none"` and `"device-keys"` count.
    static func health(from data: Data) throws -> EdgeHealth {
        guard let health = try? JSONDecoder().decode(Health.self, from: data) else {
            throw Failure.notSelfHosted(auth: nil)
        }
        guard let auth = health.auth, auth == "none" || auth == "device-keys" else {
            throw Failure.notSelfHosted(auth: health.auth)
        }
        func nonEmpty(_ s: String?) -> String? {
            s.map { $0.trimmingCharacters(in: .whitespaces) }.flatMap { $0.isEmpty ? nil : $0 }
        }
        return EdgeHealth(
            auth: auth,
            identity: Identity(userId: nonEmpty(health.userId) ?? "local", orgId: nonEmpty(health.orgId) ?? "local"),
            edgePin: nonEmpty(health.edgePin)
        )
    }

    /// The identity a `/health` body advertises.
    static func identity(fromHealth data: Data) throws -> Identity {
        try health(from: data).identity
    }

    static func probe(_ origin: URL) async throws -> EdgeHealth {
        var request = URLRequest(url: origin.appendingPathComponent("health"))
        request.timeoutInterval = 5
        request.cachePolicy = .reloadIgnoringLocalCacheData
        let data: Data
        do {
            let (body, response) = try await URLSession.shared.data(for: request)
            guard let http = response as? HTTPURLResponse, http.statusCode == 200 else {
                throw Failure.notSelfHosted(auth: nil)
            }
            data = body
        } catch let error as Failure {
            throw error
        } catch {
            throw Failure.unreachable(error.localizedDescription)
        }
        return try health(from: data)
    }

    /// Whether opening `link` while signed in should offer the in-place move
    /// from the open edge's `.dev` credentials to a device key on that edge.
    static func offersUpgrade(_ link: PairLink, stored: Credentials?, activeEdge: String?) -> Bool {
        guard link.code != nil, case .dev? = stored else { return false }
        return activeEdge == link.origin.absoluteString
    }

    static func displayHost(_ origin: URL) -> String {
        guard let host = origin.host else { return origin.absoluteString }
        return origin.port.map { "\(host):\($0)" } ?? host
    }
}

extension AppModel {
    /// Probe `raw`, then pair a device key (a v2 link's code) or adopt an open
    /// edge's identity, and start the core against it.
    @MainActor
    func signInSelfHost(_ raw: String) async throws {
        guard let link = SelfHost.pairLink(raw) else { throw SelfHost.Failure.invalidURL }
        let health = try await SelfHost.probe(link.origin)
        let edge = link.origin.absoluteString
        let credentials: Credentials
        if let code = link.code {
            credentials = try await pairDeviceKey(edge: edge, code: code, pin: link.pin)
        } else if health.auth == "none" {
            credentials = .dev(userId: health.identity.userId, orgId: health.identity.orgId)
        } else {
            throw SelfHost.Failure.needsPairingCode
        }
        SelfHost.lastEdge = edge
        Credentials.store(credentials)
        guard start(credentials) else {
            Credentials.clearStored()
            throw CoreError.Auth(message: "Couldn't open the workspace on that server.")
        }
        AccountProfile(name: "Self-hosted", email: nil, orgName: SelfHost.displayHost(link.origin)).save()
        onSignedIn?()
    }

    /// Signed in to `link`'s edge with `.dev`: pair a device key there and
    /// restart the core on it, keeping this phone's local data.
    @MainActor
    func upgradeSelfHost(_ link: SelfHost.PairLink) async throws {
        guard let code = link.code,
              SelfHost.offersUpgrade(link, stored: Credentials.stored(), activeEdge: SelfHost.activeEdge)
        else { throw SelfHost.Failure.needsPairingCode }
        let credentials = try await pairDeviceKey(edge: link.origin.absoluteString, code: code, pin: link.pin)
        guard restartCore(with: credentials) else {
            throw CoreError.Auth(message: "Paired, but the workspace didn't restart. Still signed in as before.")
        }
        onSignedIn?()
    }

    private func pairDeviceKey(edge: String, code: String, pin: String?) async throws -> Credentials {
        let name = await MainActor.run { UIDevice.current.name }
        return try await pairSelfhostDevice(edgeUrl: edge, code: code, expectedPin: pin ?? "", deviceName: name, platform: "ios")
    }
}

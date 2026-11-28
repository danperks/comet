// Signing in to a self-hosted edge (`AUTH_MODE=none`, docs/SELFHOST.md).
// Such an edge treats every caller as its one fixed identity, so the URL is
// the whole credential: probe `/health`, take its `userId`/`orgId`, and run
// the core in its existing `.dev(userId, orgId)` mode against that edge (the
// bearer is ignored there). The edge URL is remembered next to the stored
// `.dev` credentials, so the app restores it on launch; Sign out clears the
// credentials, which switches the app back to the production edge.

import Foundation

enum SelfHost {
    struct Identity: Equatable {
        var userId: String
        var orgId: String
    }

    enum Failure: LocalizedError, Equatable {
        case invalidURL
        case unreachable(String)
        case notSelfHosted(auth: String?)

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
        guard case .dev? = Credentials.stored() else { return nil }
        return lastEdge
    }

    /// A pasted URL, a bare `host:port`, or a scanned pairing code
    /// (`zeron://pair?v=1&origin=…`, or the older `…/pair?token=…` link, whose
    /// token is ignored) → the edge's origin (scheme, host and port).
    static func normalize(_ raw: String) -> URL? {
        var text = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if let url = URLComponents(string: text), url.scheme?.lowercased() == "zeron" {
            guard url.host == "pair", let origin = url.queryItems?.first(where: { $0.name == "origin" })?.value else { return nil }
            text = origin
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
        return origin.url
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
    }

    /// The identity a `/health` body advertises; only `auth: "none"` counts.
    static func identity(fromHealth data: Data) throws -> Identity {
        guard let health = try? JSONDecoder().decode(Health.self, from: data) else {
            throw Failure.notSelfHosted(auth: nil)
        }
        guard health.auth == "none" else { throw Failure.notSelfHosted(auth: health.auth) }
        func nonEmpty(_ s: String?) -> String? {
            s.map { $0.trimmingCharacters(in: .whitespaces) }.flatMap { $0.isEmpty ? nil : $0 }
        }
        return Identity(userId: nonEmpty(health.userId) ?? "local", orgId: nonEmpty(health.orgId) ?? "local")
    }

    static func probe(_ origin: URL) async throws -> Identity {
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
        return try identity(fromHealth: data)
    }
}

extension AppModel {
    /// Probe `raw`, adopt its identity, and start the core against it.
    @MainActor
    func signInSelfHost(_ raw: String) async throws {
        guard let origin = SelfHost.normalize(raw) else { throw SelfHost.Failure.invalidURL }
        let identity = try await SelfHost.probe(origin)
        let edge = origin.absoluteString
        let credentials = Credentials.dev(userId: identity.userId, orgId: identity.orgId)
        SelfHost.lastEdge = edge
        Credentials.store(credentials)
        guard start(credentials) else {
            Credentials.clearStored()
            throw CoreError.Auth(message: "Couldn't open the workspace on that server.")
        }
        let host = origin.host.map { h in origin.port.map { "\(h):\($0)" } ?? h } ?? edge
        AccountProfile(name: "Self-hosted", email: nil, orgName: host).save()
        onSignedIn?()
    }
}

import CryptoKit
import Foundation

/// URL routing, address-bar normalization, and per-host `WKWebsiteDataStore`
/// identifiers for Zeron's in-app proxied browser.
enum ProxiedBrowserURL {
    /// RFC 4122 DNS namespace (`6ba7b810-9dad-11d1-80b4-00c04fd430c8`) used for
    /// deterministic UUIDv5 derivation of per-host `WKWebsiteDataStore` IDs.
    private static let dnsNamespaceBytes: [UInt8] = [
        0x6b, 0xa7, 0xb8, 0x10, 0x9d, 0xad, 0x11, 0xd1,
        0x80, 0xb4, 0x00, 0xc0, 0x4f, 0xd4, 0x30, 0xc8,
    ]

    /// True for `http` / `https` URLs.
    static func isHTTP(_ url: URL) -> Bool {
        guard let scheme = url.scheme?.lowercased() else { return false }
        return scheme == "http" || scheme == "https"
    }

    /// True when tapping `url` in a chat should open in the proxied browser
    /// routed through the chat's host rather than `SFSafariViewController`.
    ///
    /// Matches loopback (`localhost`, `127.0.0.1`, `::1`, `*.localhost`),
    /// mDNS (`*.local`), Tailscale MagicDNS (`*.ts.net`), and Tailscale CGNAT
    /// (`100.64.0.0/10`, i.e. `100.64.x.x`–`100.127.x.x`).
    static func shouldProxyByDefault(_ url: URL) -> Bool {
        guard isHTTP(url), let rawHost = url.host, !rawHost.isEmpty else { return false }
        let host = normalizedHost(rawHost)
        if host == "localhost" || host == "127.0.0.1" || host == "::1" || host == "0:0:0:0:0:0:0:1" {
            return true
        }
        if hasNonEmptyLabel(host, suffix: ".localhost")
            || hasNonEmptyLabel(host, suffix: ".local")
            || hasNonEmptyLabel(host, suffix: ".ts.net") {
            return true
        }
        return isTailscaleCGNAT(host)
    }

    /// Turn user address-bar text into a navigable `URL`.
    ///
    /// Auto-prepends `http://` for `localhost`, `127.0.0.1`, `::1`, `*.localhost`,
    /// `*.local`, bare IPv4 addresses, and bare `host:port` authorities; prepends
    /// `https://` for normal domains.
    static func normalizeInput(_ raw: String) -> URL? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }

        // Already includes an explicit scheme (e.g. `http://`, `https://`).
        if trimmed.range(of: "://") != nil {
            return URL(string: trimmed)
        }

        // Bare unbracketed IPv6 loopback (`::1` or `::1/path`).
        if trimmed == "::1" || trimmed.hasPrefix("::1/") || trimmed.hasPrefix("::1?") || trimmed.hasPrefix("::1#") {
            let suffix = trimmed.dropFirst("::1".count)
            return URL(string: "http://[::1]\(suffix)")
        }

        let authorityEnd = trimmed.firstIndex(where: { $0 == "/" || $0 == "?" || $0 == "#" }) ?? trimmed.endIndex
        let authority = String(trimmed[..<authorityEnd])
        guard !authority.isEmpty, !authority.contains(where: \.isWhitespace) else { return nil }

        let scheme = prefersHTTP(authority: authority) ? "http" : "https"
        return URL(string: "\(scheme)://\(trimmed)")
    }

    /// Deterministic RFC 4122 UUIDv5 for `WKWebsiteDataStore(forIdentifier:)`.
    ///
    /// Each host device gets its own persistent cookie/session store derived from
    /// `"zeron.browser.host.<deviceId>"`; Direct browsing uses `"zeron.browser.direct"`.
    static func dataStoreIdentifier(forDeviceId deviceId: String?) -> UUID {
        let name = deviceId.map { "zeron.browser.host.\($0)" } ?? "zeron.browser.direct"
        return uuidv5(namespace: dnsNamespaceBytes, name: name)
    }

    /// Deduplication key for per-session Ora cookie sync (`"<deviceId>|<lowercased-host>"`).
    static func cookieSyncKey(deviceId: String, host: String) -> String {
        "\(deviceId)|\(host.lowercased())"
    }

    /// Convert a synced Ora `BrowserCookie` into a Foundation `HTTPCookie`
    /// suitable for injection into `WKHTTPCookieStore`.
    static func httpCookie(from cookie: BrowserCookie) -> HTTPCookie? {
        guard !cookie.name.isEmpty, !cookie.domain.isEmpty else { return nil }
        var properties: [HTTPCookiePropertyKey: Any] = [
            .name: cookie.name,
            .value: cookie.value,
            .domain: cookie.domain,
            .path: cookie.path.isEmpty ? "/" : cookie.path,
        ]
        if let expiresUnix = cookie.expiresUnix, expiresUnix.isFinite {
            properties[.expires] = Date(timeIntervalSince1970: expiresUnix)
        }
        if cookie.secure {
            properties[.secure] = "TRUE"
        }
        if cookie.httpOnly {
            properties[HTTPCookiePropertyKey("HttpOnly")] = "TRUE"
        }
        return HTTPCookie(properties: properties)
    }

    // MARK: Helpers

    private static func normalizedHost(_ raw: String) -> String {
        var host = raw.lowercased()
        if host.hasPrefix("["), host.hasSuffix("]"), host.count >= 2 {
            host = String(host.dropFirst().dropLast())
        }
        while host.hasSuffix(".") {
            host.removeLast()
        }
        return host
    }

    private static func hasNonEmptyLabel(_ host: String, suffix: String) -> Bool {
        host.hasSuffix(suffix) && host.count > suffix.count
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

    private static func isTailscaleCGNAT(_ host: String) -> Bool {
        guard let (a, b, _, _) = parseIPv4(host) else { return false }
        return a == 100 && (64...127).contains(b)
    }

    private static func prefersHTTP(authority: String) -> Bool {
        // Bracketed IPv6, e.g. `[::1]` or `[::1]:3000`.
        if authority.hasPrefix("[") {
            return true
        }
        // Check for explicit `:port` (digits only after the last `:`).
        let hostPart: String
        if let colon = authority.lastIndex(of: ":") {
            let portStr = authority[authority.index(after: colon)...]
            if !portStr.isEmpty, portStr.allSatisfy(\.isNumber), let port = UInt16(portStr), port > 0 {
                return true
            }
            hostPart = String(authority[..<colon])
        } else {
            hostPart = authority
        }

        let host = normalizedHost(hostPart)
        if host == "localhost"
            || host == "127.0.0.1"
            || hasNonEmptyLabel(host, suffix: ".localhost")
            || hasNonEmptyLabel(host, suffix: ".local")
            || parseIPv4(host) != nil {
            return true
        }
        return false
    }

    private static func uuidv5(namespace: [UInt8], name: String) -> UUID {
        var hasher = Insecure.SHA1()
        hasher.update(data: namespace)
        hasher.update(data: Data(name.utf8))
        var bytes = Array(hasher.finalize().prefix(16))
        bytes[6] = (bytes[6] & 0x0F) | 0x50 // Version 5 (SHA-1)
        bytes[8] = (bytes[8] & 0x3F) | 0x80 // RFC 4122 variant
        return UUID(uuid: (
            bytes[0], bytes[1], bytes[2], bytes[3],
            bytes[4], bytes[5], bytes[6], bytes[7],
            bytes[8], bytes[9], bytes[10], bytes[11],
            bytes[12], bytes[13], bytes[14], bytes[15]
        ))
    }
}

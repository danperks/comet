import XCTest
@testable import Zeron

final class ProxiedBrowserTests: XCTestCase {
    func testShouldProxyByDefaultMatchesLocalAndTailscaleHosts() {
        let proxied = [
            "http://localhost",
            "http://localhost:3000",
            "https://localhost:8443/dashboard",
            "http://127.0.0.1",
            "http://127.0.0.1:8080/api/health",
            "http://[::1]",
            "http://[::1]:5173/app",
            "http://app.localhost:3000",
            "https://nested.dev.localhost/login",
            "http://macbook.local",
            "http://printer.local:631/admin",
            "https://dan-srv.tail1234.ts.net",
            "http://box.ts.net:8000",
            "http://100.64.0.1",
            "http://100.100.100.100:8080",
            "https://100.127.255.254/status",
            "http://LOCALHOST.:3000",
        ]
        for raw in proxied {
            let url = try! XCTUnwrap(URL(string: raw), "Invalid test URL: \(raw)")
            XCTAssertTrue(ProxiedBrowserURL.shouldProxyByDefault(url), "Expected proxy for \(raw)")
        }
    }

    func testShouldProxyByDefaultRejectsPublicAndNonHTTPURLs() {
        let direct = [
            "https://example.com",
            "https://linear.app/acme/issue/ENG-1",
            "http://100.63.255.255",
            "http://100.128.0.1",
            "http://192.168.1.1",
            "https://notlocalhost.com",
            "https://fakets.net",
            "https://local",
            "https://ts.net",
            "mailto:dan@example.com",
            "zeron-chat://chat-123",
        ]
        for raw in direct {
            let url = try! XCTUnwrap(URL(string: raw), "Invalid test URL: \(raw)")
            XCTAssertFalse(ProxiedBrowserURL.shouldProxyByDefault(url), "Expected direct for \(raw)")
        }
    }

    func testNormalizeInputPrependsAppropriateScheme() {
        XCTAssertEqual(ProxiedBrowserURL.normalizeInput("localhost")?.absoluteString, "http://localhost")
        XCTAssertEqual(ProxiedBrowserURL.normalizeInput("localhost:3000")?.absoluteString, "http://localhost:3000")
        XCTAssertEqual(ProxiedBrowserURL.normalizeInput("127.0.0.1:8080/api")?.absoluteString, "http://127.0.0.1:8080/api")
        XCTAssertEqual(ProxiedBrowserURL.normalizeInput("::1")?.absoluteString, "http://[::1]")
        XCTAssertEqual(ProxiedBrowserURL.normalizeInput("::1/test")?.absoluteString, "http://[::1]/test")
        XCTAssertEqual(ProxiedBrowserURL.normalizeInput("[::1]:5173/app")?.absoluteString, "http://[::1]:5173/app")
        XCTAssertEqual(ProxiedBrowserURL.normalizeInput("100.64.1.2")?.absoluteString, "http://100.64.1.2")
        XCTAssertEqual(ProxiedBrowserURL.normalizeInput("dev-box:3000/status")?.absoluteString, "http://dev-box:3000/status")
        XCTAssertEqual(ProxiedBrowserURL.normalizeInput("myapp.local")?.absoluteString, "http://myapp.local")
        XCTAssertEqual(ProxiedBrowserURL.normalizeInput("example.com")?.absoluteString, "https://example.com")
        XCTAssertEqual(ProxiedBrowserURL.normalizeInput("github.com/org/repo")?.absoluteString, "https://github.com/org/repo")
        XCTAssertEqual(ProxiedBrowserURL.normalizeInput("https://localhost:3000")?.absoluteString, "https://localhost:3000")
        XCTAssertEqual(ProxiedBrowserURL.normalizeInput("  http://example.com/a  ")?.absoluteString, "http://example.com/a")
        XCTAssertNil(ProxiedBrowserURL.normalizeInput("   "))
    }

    func testDataStoreIdentifierIsDeterministicUUIDv5PerHost() {
        let laptop1 = ProxiedBrowserURL.dataStoreIdentifier(forDeviceId: "cursor-laptop")
        let laptop2 = ProxiedBrowserURL.dataStoreIdentifier(forDeviceId: "cursor-laptop")
        let server = ProxiedBrowserURL.dataStoreIdentifier(forDeviceId: "dan-srv")
        let direct = ProxiedBrowserURL.dataStoreIdentifier(forDeviceId: nil)

        XCTAssertEqual(laptop1, laptop2)
        XCTAssertNotEqual(laptop1, server)
        XCTAssertNotEqual(laptop1, direct)
        XCTAssertNotEqual(server, direct)

        // Verify RFC 4122 version 5 and variant bits on all generated UUIDs.
        for uuid in [laptop1, server, direct] {
            let bytes = withUnsafeBytes(of: uuid.uuid) { Array($0) }
            XCTAssertEqual(bytes[6] & 0xF0, 0x50, "Expected UUID version 5 for \(uuid)")
            XCTAssertEqual(bytes[8] & 0xC0, 0x80, "Expected RFC 4122 variant for \(uuid)")
        }
    }

    func testCookieSyncKeyNormalizesHostCaseAndSeparatesDevices() {
        XCTAssertEqual(
            ProxiedBrowserURL.cookieSyncKey(deviceId: "personal-mac", host: "GitHub.COM"),
            "personal-mac|github.com"
        )
        XCTAssertNotEqual(
            ProxiedBrowserURL.cookieSyncKey(deviceId: "personal-mac", host: "github.com"),
            ProxiedBrowserURL.cookieSyncKey(deviceId: "cursor-laptop", host: "github.com")
        )
    }

    func testHTTPCookieConversionPersistentSecureHttpOnlyDomainCookie() throws {
        // Use an expiry 30 days in the future (within CFNetwork's 400-day RFC 6265bis cap).
        let expiresUnix = floor(Date().timeIntervalSince1970) + 86_400 * 30
        let raw = BrowserCookie(
            name: "user_session",
            value: "secret-token-123",
            domain: ".github.com",
            path: "/orgs",
            expiresUnix: expiresUnix,
            secure: true,
            httpOnly: true
        )

        let cookie = try XCTUnwrap(ProxiedBrowserURL.httpCookie(from: raw))
        XCTAssertEqual(cookie.name, "user_session")
        XCTAssertEqual(cookie.value, "secret-token-123")
        XCTAssertEqual(cookie.domain, ".github.com")
        XCTAssertEqual(cookie.path, "/orgs")
        XCTAssertFalse(cookie.isSessionOnly)
        XCTAssertEqual(cookie.expiresDate?.timeIntervalSince1970 ?? -1, expiresUnix, accuracy: 1.0)
        XCTAssertTrue(cookie.isSecure)
        XCTAssertTrue(cookie.isHTTPOnly)
    }

    func testHTTPCookieConversionSessionHostOnlyInsecureNonHttpOnlyCookie() throws {
        let raw = BrowserCookie(
            name: "dev_sid",
            value: "abc",
            domain: "localhost",
            path: "/admin",
            expiresUnix: nil,
            secure: false,
            httpOnly: false
        )

        let cookie = try XCTUnwrap(ProxiedBrowserURL.httpCookie(from: raw))
        XCTAssertEqual(cookie.name, "dev_sid")
        XCTAssertEqual(cookie.value, "abc")
        XCTAssertEqual(cookie.domain, "localhost")
        XCTAssertEqual(cookie.path, "/admin")
        XCTAssertTrue(cookie.isSessionOnly)
        XCTAssertNil(cookie.expiresDate)
        XCTAssertFalse(cookie.isSecure)
        XCTAssertFalse(cookie.isHTTPOnly)
    }

    func testHTTPCookieConversionIndependentSecurityFlagsAndEmptyPathDefault() throws {
        let secureOnly = try XCTUnwrap(ProxiedBrowserURL.httpCookie(from: BrowserCookie(
            name: "csrf",
            value: "tok",
            domain: "app.example.com",
            path: "",
            expiresUnix: nil,
            secure: true,
            httpOnly: false
        )))
        XCTAssertEqual(secureOnly.domain, "app.example.com")
        XCTAssertEqual(secureOnly.path, "/")
        XCTAssertTrue(secureOnly.isSecure)
        XCTAssertFalse(secureOnly.isHTTPOnly)

        let httpOnlyOnly = try XCTUnwrap(ProxiedBrowserURL.httpCookie(from: BrowserCookie(
            name: "sid",
            value: "v2",
            domain: "127.0.0.1",
            path: "/api",
            expiresUnix: nil,
            secure: false,
            httpOnly: true
        )))
        XCTAssertEqual(httpOnlyOnly.domain, "127.0.0.1")
        XCTAssertEqual(httpOnlyOnly.path, "/api")
        XCTAssertFalse(httpOnlyOnly.isSecure)
        XCTAssertTrue(httpOnlyOnly.isHTTPOnly)
    }

    func testHTTPCookieConversionRejectsEmptyNameOrDomain() {
        XCTAssertNil(ProxiedBrowserURL.httpCookie(from: BrowserCookie(
            name: "",
            value: "v",
            domain: "example.com",
            path: "/",
            expiresUnix: nil,
            secure: false,
            httpOnly: false
        )))
        XCTAssertNil(ProxiedBrowserURL.httpCookie(from: BrowserCookie(
            name: "sid",
            value: "v",
            domain: "",
            path: "/",
            expiresUnix: nil,
            secure: false,
            httpOnly: false
        )))
    }

    @MainActor
    func testBrowserDefaultsToFullScreenPresentation() {
        let vc = ProxiedBrowserViewController(app: AppModel())
        XCTAssertEqual(vc.modalPresentationStyle, .fullScreen)
    }
}

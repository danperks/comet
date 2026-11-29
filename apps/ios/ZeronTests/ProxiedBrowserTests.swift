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

    func testCollapsedPillDisplayFormatsTitleAndDomain() throws {
        let url = try XCTUnwrap(URL(string: "https://atlas.int-x.ai/inbox"))

        let normal = ProxiedBrowserPillDisplay.format(pageTitle: "  Inbox — SpaceXSI  ", url: url)
        XCTAssertEqual(normal, ProxiedBrowserPillDisplay(title: "Inbox — SpaceXSI", domain: "atlas.int-x.ai"))

        let emptyTitle = ProxiedBrowserPillDisplay.format(pageTitle: "   ", url: url)
        XCTAssertEqual(emptyTitle, ProxiedBrowserPillDisplay(title: nil, domain: "atlas.int-x.ai"))

        let nilTitle = ProxiedBrowserPillDisplay.format(pageTitle: nil, url: url)
        XCTAssertEqual(nilTitle, ProxiedBrowserPillDisplay(title: nil, domain: "atlas.int-x.ai"))

        let matchingDomain = ProxiedBrowserPillDisplay.format(pageTitle: "ATLAS.INT-X.AI", url: url)
        XCTAssertEqual(matchingDomain, ProxiedBrowserPillDisplay(title: nil, domain: "atlas.int-x.ai"))

        let matchingURL = ProxiedBrowserPillDisplay.format(pageTitle: "https://atlas.int-x.ai/inbox", url: url)
        XCTAssertEqual(matchingURL, ProxiedBrowserPillDisplay(title: nil, domain: "atlas.int-x.ai"))

        let noURL = ProxiedBrowserPillDisplay.format(pageTitle: "Local", url: nil)
        XCTAssertEqual(noURL, ProxiedBrowserPillDisplay(title: "Local", domain: ""))
    }

    func testDecodeDataURLImageData() {
        let payload = Data([0x89, 0x50, 0x4E, 0x47])
        let encoded = "data:image/png;base64,\(payload.base64EncodedString())"
        XCTAssertEqual(ProxiedBrowserChrome.decodeDataURLImageData(encoded), payload)
        XCTAssertNil(ProxiedBrowserChrome.decodeDataURLImageData("https://example.com/favicon.ico"))
        XCTAssertNil(ProxiedBrowserChrome.decodeDataURLImageData("data:image/svg+xml,<svg/>"))
        XCTAssertNil(ProxiedBrowserChrome.decodeDataURLImageData("data:image/png;base64,"))
    }

    func testTopLayoutReclaimsDuoTopGapAndClearsStatusCluster() {
        // Unfolded Duo landscape: wide enough to center symmetrically while clearing top-right cluster.
        let duoWide = ProxiedBrowserTopLayout.compute(
            viewWidth: 951,
            safeAreaTop: 54,
            safeAreaLeft: 0,
            safeAreaRight: 0,
            isRegularHorizontal: true
        )
        XCTAssertTrue(duoWide.isDuoTopCornerMode)
        XCTAssertEqual(duoWide.expandedTopOffset, 14)
        XCTAssertEqual(duoWide.collapsedTopOffset, 19)
        XCTAssertEqual(duoWide.expandedLeadingOffset, 148)
        XCTAssertEqual(duoWide.expandedTrailingOffset, 148)
        XCTAssertLessThanOrEqual(951 / 2 + duoWide.collapsedMaxWidth / 2, 951 - duoWide.expandedTrailingOffset)

        // Exact symmetric centering threshold: 696 - 2 * 148 == 400.
        let duoThreshold = ProxiedBrowserTopLayout.compute(
            viewWidth: 696,
            safeAreaTop: 54,
            safeAreaLeft: 0,
            safeAreaRight: 0,
            isRegularHorizontal: true
        )
        XCTAssertTrue(duoThreshold.isDuoTopCornerMode)
        XCTAssertEqual(duoThreshold.expandedLeadingOffset, 148)
        XCTAssertEqual(duoThreshold.expandedTrailingOffset, 148)

        // Unfolded Duo portrait: narrower than symmetric threshold, uses generous >= 20pt leading margin.
        let duoNarrow = ProxiedBrowserTopLayout.compute(
            viewWidth: 669,
            safeAreaTop: 54,
            safeAreaLeft: 0,
            safeAreaRight: 0,
            isRegularHorizontal: true
        )
        XCTAssertTrue(duoNarrow.isDuoTopCornerMode)
        XCTAssertEqual(duoNarrow.expandedTopOffset, 14)
        XCTAssertEqual(duoNarrow.collapsedTopOffset, 19)
        XCTAssertEqual(duoNarrow.expandedLeadingOffset, 20)
        XCTAssertEqual(duoNarrow.expandedTrailingOffset, 148)
        XCTAssertLessThanOrEqual(669 / 2 + duoNarrow.collapsedMaxWidth / 2, 669 - duoNarrow.expandedTrailingOffset)

        // Narrow Duo with non-zero leading safe area still keeps >= 20pt beyond safeAreaLeft.
        let duoNarrowSafeLeft = ProxiedBrowserTopLayout.compute(
            viewWidth: 669,
            safeAreaTop: 54,
            safeAreaLeft: 12,
            safeAreaRight: 0,
            isRegularHorizontal: true
        )
        XCTAssertTrue(duoNarrowSafeLeft.isDuoTopCornerMode)
        XCTAssertEqual(duoNarrowSafeLeft.expandedLeadingOffset, 32)
        XCTAssertEqual(duoNarrowSafeLeft.expandedTrailingOffset, 148)

        let ipad = ProxiedBrowserTopLayout.compute(
            viewWidth: 1024,
            safeAreaTop: 24,
            safeAreaLeft: 0,
            safeAreaRight: 0,
            isRegularHorizontal: true
        )
        XCTAssertFalse(ipad.isDuoTopCornerMode)
        XCTAssertEqual(ipad.expandedTopOffset, 24)
        XCTAssertEqual(ipad.expandedLeadingOffset, 16)
        XCTAssertEqual(ipad.expandedTrailingOffset, 16)

        let iphonePortrait = ProxiedBrowserTopLayout.compute(
            viewWidth: 393,
            safeAreaTop: 59,
            safeAreaLeft: 0,
            safeAreaRight: 0,
            isRegularHorizontal: false
        )
        XCTAssertFalse(iphonePortrait.isDuoTopCornerMode)
        XCTAssertEqual(iphonePortrait.expandedTopOffset, 59)
        XCTAssertEqual(iphonePortrait.expandedLeadingOffset, 16)
        XCTAssertEqual(iphonePortrait.expandedTrailingOffset, 16)
        XCTAssertEqual(iphonePortrait.collapsedMaxWidth, 393 * 0.65, accuracy: 0.01)

        let iphoneLandscape = ProxiedBrowserTopLayout.compute(
            viewWidth: 852,
            safeAreaTop: 0,
            safeAreaLeft: 59,
            safeAreaRight: 59,
            isRegularHorizontal: false
        )
        XCTAssertFalse(iphoneLandscape.isDuoTopCornerMode)
        XCTAssertEqual(iphoneLandscape.expandedTopOffset, 8)
        XCTAssertEqual(iphoneLandscape.expandedLeadingOffset, 75)
        XCTAssertEqual(iphoneLandscape.expandedTrailingOffset, 75)
    }

    func testScrollChromeHysteresisAndEdgeCases() {
        var chrome = ProxiedBrowserScrollChrome(collapseThreshold: 22, expandThreshold: 20, topRevealMargin: 8)
        let contentHeight: CGFloat = 2000
        let boundsHeight: CGFloat = 800
        let topInset: CGFloat = 60
        let bottomInset: CGFloat = 80

        func scroll(_ y: CGFloat, editing: Bool = false, error: Bool = false) -> Bool {
            chrome.didScroll(
                offsetY: y,
                contentHeight: contentHeight,
                boundsHeight: boundsHeight,
                topInset: topInset,
                bottomInset: bottomInset,
                isEditingURL: editing,
                isShowingError: error
            )
        }

        // Start at top rest position (-topInset).
        XCTAssertFalse(scroll(-60))
        // Small scroll past topRevealMargin (-52) does not collapse yet (+12 < 22).
        XCTAssertFalse(scroll(-48))
        // Micro-jiggles (< 22pt) in alternating directions must not collapse.
        XCTAssertFalse(scroll(-51)) // -3 (reverses direction)
        XCTAssertFalse(scroll(-36)) // +15
        XCTAssertFalse(scroll(-46)) // -10 (resets accumulation)
        XCTAssertFalse(scroll(-31)) // +15
        // Continuous scroll down >= 22pt collapses.
        XCTAssertTrue(scroll(-20))  // +26 total -> collapsed!

        // Small upward scroll (< 20pt) stays collapsed.
        XCTAssertTrue(scroll(-30))  // -10
        // Reversing down resets upward accumulation.
        XCTAssertTrue(scroll(-5))
        // Continuous upward scroll >= 20pt expands.
        XCTAssertTrue(scroll(-15))  // -10
        XCTAssertFalse(scroll(-27)) // -22 total -> expanded!

        // Re-collapse, then test bottom bounce does not toggle.
        XCTAssertTrue(scroll(100))  // +127 -> collapsed!
        let maxOffset = contentHeight + bottomInset - boundsHeight // 1280
        XCTAssertTrue(scroll(maxOffset + 40)) // rubber-band past bottom
        XCTAssertTrue(scroll(maxOffset + 10)) // bouncing back up while still past bottom

        // Editing URL or showing error banner forces expanded.
        XCTAssertFalse(scroll(200, editing: true))
        XCTAssertFalse(scroll(230, editing: true))
        XCTAssertFalse(scroll(260, error: true))

        // Near top always reveals chrome even if previously collapsed.
        XCTAssertFalse(scroll(270)) // +10 -> still expanded
        XCTAssertTrue(scroll(295))  // +35 -> collapsed
        XCTAssertFalse(scroll(-55)) // within topRevealMargin (-60 + 8 = -52)

        // Short page never auto-collapses via scroll, while an explicit manual
        // collapse (e.g. on a 100vh SPA) is preserved until expanded.
        chrome.reset()
        XCTAssertFalse(chrome.didScroll(
            offsetY: 10,
            contentHeight: 600,
            boundsHeight: 800,
            topInset: topInset,
            bottomInset: bottomInset,
            isEditingURL: false,
            isShowingError: false
        ))
        chrome.setCollapsed(true)
        XCTAssertTrue(chrome.didScroll(
            offsetY: 10,
            contentHeight: 600,
            boundsHeight: 800,
            topInset: 0,
            bottomInset: 0,
            isEditingURL: false,
            isShowingError: false
        ))
        // Editing URL still forces expansion even on a short page.
        XCTAssertFalse(chrome.didScroll(
            offsetY: 10,
            contentHeight: 600,
            boundsHeight: 800,
            topInset: 0,
            bottomInset: 0,
            isEditingURL: true,
            isShowingError: false
        ))
    }

    func testAddressBarResolvesURLsAndRoutesSearchTermsToGoogle() {
        // Explicit schemes, localhost, IPs, host:port, and dot hostnames stay direct URLs.
        XCTAssertEqual(ProxiedBrowserChrome.resolveAddressBarInput("https://atlas.int-x.ai/queue")?.absoluteString, "https://atlas.int-x.ai/queue")
        XCTAssertEqual(ProxiedBrowserChrome.resolveAddressBarInput("  http://example.com/a  ")?.absoluteString, "http://example.com/a")
        XCTAssertEqual(ProxiedBrowserChrome.resolveAddressBarInput("localhost")?.absoluteString, "http://localhost")
        XCTAssertEqual(ProxiedBrowserChrome.resolveAddressBarInput("localhost:3000/api")?.absoluteString, "http://localhost:3000/api")
        XCTAssertEqual(ProxiedBrowserChrome.resolveAddressBarInput("127.0.0.1:8080/health")?.absoluteString, "http://127.0.0.1:8080/health")
        XCTAssertEqual(ProxiedBrowserChrome.resolveAddressBarInput("100.64.1.2")?.absoluteString, "http://100.64.1.2")
        XCTAssertEqual(ProxiedBrowserChrome.resolveAddressBarInput("192.168.1.10/login")?.absoluteString, "http://192.168.1.10/login")
        XCTAssertEqual(ProxiedBrowserChrome.resolveAddressBarInput("10.0.0.5")?.absoluteString, "http://10.0.0.5")
        XCTAssertEqual(ProxiedBrowserChrome.resolveAddressBarInput("1.1.1.1")?.absoluteString, "https://1.1.1.1")
        XCTAssertEqual(ProxiedBrowserChrome.resolveAddressBarInput("::1")?.absoluteString, "http://[::1]")
        XCTAssertEqual(ProxiedBrowserChrome.resolveAddressBarInput("::1/test")?.absoluteString, "http://[::1]/test")
        XCTAssertEqual(ProxiedBrowserChrome.resolveAddressBarInput("[::1]:5173/app")?.absoluteString, "http://[::1]:5173/app")
        XCTAssertEqual(ProxiedBrowserChrome.resolveAddressBarInput("dev-box:3000/status")?.absoluteString, "http://dev-box:3000/status")
        XCTAssertEqual(ProxiedBrowserChrome.resolveAddressBarInput("myapp.local")?.absoluteString, "http://myapp.local")
        XCTAssertEqual(ProxiedBrowserChrome.resolveAddressBarInput("app.localhost")?.absoluteString, "http://app.localhost")
        XCTAssertEqual(ProxiedBrowserChrome.resolveAddressBarInput("atlas.int-x.ai/queue")?.absoluteString, "https://atlas.int-x.ai/queue")
        XCTAssertEqual(ProxiedBrowserChrome.resolveAddressBarInput("example.com")?.absoluteString, "https://example.com")

        // Search terms (spaces or bare words without `.` / `:port` / `localhost`) route to Google Search.
        XCTAssertEqual(
            ProxiedBrowserChrome.resolveAddressBarInput("weather")?.absoluteString,
            "https://www.google.com/search?q=weather"
        )
        XCTAssertEqual(
            ProxiedBrowserChrome.resolveAddressBarInput("swift uikit")?.absoluteString,
            "https://www.google.com/search?q=swift%20uikit"
        )
        XCTAssertEqual(
            ProxiedBrowserChrome.resolveAddressBarInput("  c++ & swift=2+2  ")?.absoluteString,
            "https://www.google.com/search?q=c%2B%2B%20%26%20swift%3D2%2B2"
        )
        XCTAssertEqual(
            ProxiedBrowserChrome.resolveAddressBarInput("std::vector")?.absoluteString,
            "https://www.google.com/search?q=std%3A%3Avector"
        )
        XCTAssertEqual(
            ProxiedBrowserChrome.resolveAddressBarInput("...")?.absoluteString,
            "https://www.google.com/search?q=..."
        )
        XCTAssertNil(ProxiedBrowserChrome.resolveAddressBarInput("   "))
    }

    func testSessionStorePersistsPerScopeAndResolvesLaunchState() throws {
        let suiteName = "zeron.tests.browser.session.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }
        let store = ProxiedBrowserSessionStore(defaults: defaults)

        // Initially empty; nil/blank scope keys are ignored.
        XCTAssertNil(store.load(scopeKey: "chat-1"))
        store.save(ProxiedBrowserSession(url: "https://example.com", deviceId: "mac-1"), scopeKey: nil)
        store.save(ProxiedBrowserSession(url: "https://example.com", deviceId: "mac-1"), scopeKey: "   ")
        XCTAssertNil(store.load(scopeKey: nil))

        // Persist distinct sessions per chat / global scope.
        let chatSession = ProxiedBrowserSession(url: "https://atlas.int-x.ai/queue", deviceId: "cursor-laptop")
        let globalSession = ProxiedBrowserSession(url: "https://news.ycombinator.com", deviceId: nil)
        store.save(chatSession, scopeKey: "chat-1")
        store.save(globalSession, scopeKey: "global")

        XCTAssertEqual(store.load(scopeKey: "chat-1"), chatSession)
        XCTAssertEqual(store.load(scopeKey: "global"), globalSession)
        XCTAssertNil(store.load(scopeKey: "chat-2"))

        // Reopening with url == nil restores saved URL and matching/saved deviceId.
        let restoredChat = store.resolveLaunchState(
            explicitURL: nil,
            explicitDeviceId: "cursor-laptop",
            defaultDeviceId: "other-host",
            scopeKey: "chat-1"
        )
        XCTAssertEqual(restoredChat.url?.absoluteString, "https://atlas.int-x.ai/queue")
        XCTAssertEqual(restoredChat.deviceId, "cursor-laptop")

        // Reopening with url == nil and no explicit deviceId preserves saved Direct (nil) without falling back to default.
        let restoredDirect = store.resolveLaunchState(
            explicitURL: nil,
            explicitDeviceId: nil,
            defaultDeviceId: "cursor-laptop",
            scopeKey: "global"
        )
        XCTAssertEqual(restoredDirect.url?.absoluteString, "https://news.ycombinator.com")
        XCTAssertNil(restoredDirect.deviceId)

        // Reopening with url == nil and no explicit deviceId restores saved proxy deviceId.
        let restoredSavedHost = store.resolveLaunchState(
            explicitURL: nil,
            explicitDeviceId: nil,
            defaultDeviceId: "other-host",
            scopeKey: "chat-1"
        )
        XCTAssertEqual(restoredSavedHost.url?.absoluteString, "https://atlas.int-x.ai/queue")
        XCTAssertEqual(restoredSavedHost.deviceId, "cursor-laptop")

        // Reopening with explicit URL overrides saved session URL.
        let explicit = try XCTUnwrap(URL(string: "http://localhost:3000"))
        let overrideState = store.resolveLaunchState(
            explicitURL: explicit,
            explicitDeviceId: "dan-srv",
            defaultDeviceId: "cursor-laptop",
            scopeKey: "chat-1"
        )
        XCTAssertEqual(overrideState.url, explicit)
        XCTAssertEqual(overrideState.deviceId, "dan-srv")

        // Scope with no saved session starts empty with fallback host.
        let fresh = store.resolveLaunchState(
            explicitURL: nil,
            explicitDeviceId: nil,
            defaultDeviceId: "cursor-laptop",
            scopeKey: "chat-2"
        )
        XCTAssertNil(fresh.url)
        XCTAssertEqual(fresh.deviceId, "cursor-laptop")

        store.clear(scopeKey: "chat-1")
        XCTAssertNil(store.load(scopeKey: "chat-1"))
    }
}

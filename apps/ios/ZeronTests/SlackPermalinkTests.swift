import XCTest
@testable import Zeron

final class SlackPermalinkTests: XCTestCase {
    // MARK: - Archives (Message Permalinks & Channel/DM Links)

    func testEnterpriseWorkspaceMessagePermalink() {
        let url = URL(string: "https://spacexsi.enterprise.slack.com/archives/C0BRACY7GP5/p1793720633555769")!
        let normalized = URL(string: "https://slack.com/archives/C0BRACY7GP5/p1793720633555769")!
        XCTAssertTrue(SlackPermalink.isMessagePermalink(url))
        XCTAssertEqual(
            SlackPermalink.handoff(for: url),
            .slackApp(targets: [.universalLink(url), .universalLink(normalized)], fallback: url)
        )
    }

    func testEnterpriseThreadPermalinkPreservesQueryOnFallbackHost() {
        let url = URL(string: "https://spacexsi.enterprise.slack.com/archives/C0CKWE8ME15/p1796055510745549?thread_ts=1796055000.000000&cid=C0CKWE8ME15")!
        let normalized = URL(string: "https://slack.com/archives/C0CKWE8ME15/p1796055510745549?thread_ts=1796055000.000000&cid=C0CKWE8ME15")!
        XCTAssertEqual(
            SlackPermalink.handoff(for: url),
            .slackApp(targets: [.universalLink(url), .universalLink(normalized)], fallback: url)
        )
    }

    func testNormalWorkspacePermalink() {
        let url = URL(string: "https://acme.slack.com/archives/C0123ABCDEF/p1700000000000000")!
        XCTAssertTrue(SlackPermalink.isMessagePermalink(url))
        XCTAssertEqual(
            SlackPermalink.handoff(for: url),
            .slackApp(targets: [.universalLink(url)], fallback: url)
        )
    }

    func testThreadPermalink() {
        let url = URL(string: "https://acme.slack.com/archives/D0123ABCDEF/p1700000000000000?thread_ts=1700000000.000000&cid=D0123ABCDEF")!
        XCTAssertEqual(
            SlackPermalink.handoff(for: url),
            .slackApp(targets: [.universalLink(url)], fallback: url)
        )
    }

    func testArchivesChannelAndDMLinks() {
        let enterpriseChannel = URL(string: "https://spacexsi.enterprise.slack.com/archives/C0BRWA34YBX")!
        XCTAssertFalse(SlackPermalink.isMessagePermalink(enterpriseChannel))
        XCTAssertEqual(
            SlackPermalink.handoff(for: enterpriseChannel),
            .slackApp(
                targets: [
                    .universalLink(enterpriseChannel),
                    .universalLink(URL(string: "https://slack.com/archives/C0BRWA34YBX")!),
                ],
                fallback: enterpriseChannel
            )
        )

        let enterpriseDM = URL(string: "https://spacexsi.enterprise.slack.com/archives/D0BQ6B6PNN5")!
        XCTAssertEqual(
            SlackPermalink.handoff(for: enterpriseDM),
            .slackApp(
                targets: [
                    .universalLink(enterpriseDM),
                    .universalLink(URL(string: "https://slack.com/archives/D0BQ6B6PNN5")!),
                ],
                fallback: enterpriseDM
            )
        )

        let workspacePrivate = URL(string: "https://acme.slack.com/archives/G0123ABCDEF")!
        XCTAssertEqual(
            SlackPermalink.handoff(for: workspacePrivate),
            .slackApp(targets: [.universalLink(workspacePrivate)], fallback: workspacePrivate)
        )

        let bareSlackChannel = URL(string: "https://slack.com/archives/C0123")!
        XCTAssertEqual(
            SlackPermalink.handoff(for: bareSlackChannel),
            .slackApp(targets: [.universalLink(bareSlackChannel)], fallback: bareSlackChannel)
        )
    }

    func testArchivesWithTeamQueryAddsDeepLink() {
        let url = URL(string: "https://spacexsi.enterprise.slack.com/archives/C0BRWA34YBX/p1796055510745549?team=T051ZG418JH")!
        XCTAssertEqual(
            SlackPermalink.handoff(for: url),
            .slackApp(
                targets: [
                    .universalLink(url),
                    .deepLink(URL(string: "slack://channel?team=T051ZG418JH&id=C0BRWA34YBX&message=1796055510.745549")!),
                    .universalLink(URL(string: "https://slack.com/archives/C0BRWA34YBX/p1796055510745549?team=T051ZG418JH")!),
                ],
                fallback: url
            )
        )
    }

    func testHTTPArchiveUpgradesUniversalLinkAndKeepsOriginalFallback() {
        let httpURL = URL(string: "http://acme.slack.com/archives/C0123")!
        let httpsURL = URL(string: "https://acme.slack.com/archives/C0123")!
        XCTAssertEqual(
            SlackPermalink.handoff(for: httpURL),
            .slackApp(targets: [.universalLink(httpsURL)], fallback: httpURL)
        )
    }

    // MARK: - Web Client (`app.slack.com/client/...`)

    func testWebClientTeamChannelAndThreadLinks() {
        let threadURL = URL(string: "https://app.slack.com/client/E08QHS7AD3M/C0BQ48P3DGB/thread/C0BQ48P3DGB-1795893935.948849")!
        XCTAssertEqual(
            SlackPermalink.handoff(for: threadURL),
            .slackApp(
                targets: [.deepLink(URL(string: "slack://channel?team=E08QHS7AD3M&id=C0BQ48P3DGB&message=1795893935.948849")!)],
                fallback: threadURL
            )
        )

        let channelURL = URL(string: "https://app.slack.com/client/E08QHS7AD3M/C0BQ48P3DGB")!
        XCTAssertEqual(
            SlackPermalink.handoff(for: channelURL),
            .slackApp(
                targets: [.deepLink(URL(string: "slack://channel?team=E08QHS7AD3M&id=C0BQ48P3DGB")!)],
                fallback: channelURL
            )
        )

        let dmURL = URL(string: "https://app.slack.com/client/T051ZG418JH/D0BQ6B6PNN5")!
        XCTAssertEqual(
            SlackPermalink.handoff(for: dmURL),
            .slackApp(
                targets: [.deepLink(URL(string: "slack://channel?team=T051ZG418JH&id=D0BQ6B6PNN5")!)],
                fallback: dmURL
            )
        )

        let teamOnlyURL = URL(string: "https://app.slack.com/client/E08QHS7AD3M")!
        XCTAssertEqual(
            SlackPermalink.handoff(for: teamOnlyURL),
            .slackApp(
                targets: [.deepLink(URL(string: "slack://open?team=E08QHS7AD3M")!)],
                fallback: teamOnlyURL
            )
        )
    }

    func testWebClientTimestampVariantsAndUserDM() {
        let dottedTS = URL(string: "https://app.slack.com/client/E08QHS7AD3M/C0BQ48P3DGB/1795893935.948849")!
        XCTAssertEqual(
            SlackPermalink.handoff(for: dottedTS),
            .slackApp(
                targets: [.deepLink(URL(string: "slack://channel?team=E08QHS7AD3M&id=C0BQ48P3DGB&message=1795893935.948849")!)],
                fallback: dottedTS
            )
        )

        let pDigitsTS = URL(string: "https://app.slack.com/client/E08QHS7AD3M/C0BQ48P3DGB/p1795893935948849")!
        XCTAssertEqual(
            SlackPermalink.handoff(for: pDigitsTS),
            .slackApp(
                targets: [.deepLink(URL(string: "slack://channel?team=E08QHS7AD3M&id=C0BQ48P3DGB&message=1795893935.948849")!)],
                fallback: pDigitsTS
            )
        )

        let queryThreadTS = URL(string: "https://app.slack.com/client/E08QHS7AD3M/C0BQ48P3DGB?thread_ts=1795893935.948849")!
        XCTAssertEqual(
            SlackPermalink.handoff(for: queryThreadTS),
            .slackApp(
                targets: [.deepLink(URL(string: "slack://channel?team=E08QHS7AD3M&id=C0BQ48P3DGB&message=1795893935.948849")!)],
                fallback: queryThreadTS
            )
        )

        let threadsView = URL(string: "https://app.slack.com/client/E08QHS7AD3M/threads/thread/C0BQ48P3DGB-1795893935.948849")!
        XCTAssertEqual(
            SlackPermalink.handoff(for: threadsView),
            .slackApp(
                targets: [.deepLink(URL(string: "slack://channel?team=E08QHS7AD3M&id=C0BQ48P3DGB&message=1795893935.948849")!)],
                fallback: threadsView
            )
        )

        let userDM = URL(string: "https://app.slack.com/client/T051ZG418JH/U0123ABCDEF")!
        XCTAssertEqual(
            SlackPermalink.handoff(for: userDM),
            .slackApp(
                targets: [.deepLink(URL(string: "slack://user?team=T051ZG418JH&id=U0123ABCDEF")!)],
                fallback: userDM
            )
        )

        let enterpriseUserDM = URL(string: "https://app.slack.com/client/E08QHS7AD3M/W0123ABCDEF")!
        XCTAssertEqual(
            SlackPermalink.handoff(for: enterpriseUserDM),
            .slackApp(
                targets: [.deepLink(URL(string: "slack://user?team=E08QHS7AD3M&id=W0123ABCDEF")!)],
                fallback: enterpriseUserDM
            )
        )
    }

    // MARK: - App Redirect (`slack.com/app_redirect?...`)

    func testAppRedirectWithChannelAndTeam() {
        let url = URL(string: "https://slack.com/app_redirect?channel=C0BRWA34YBX&team=T051ZG418JH")!
        XCTAssertEqual(
            SlackPermalink.handoff(for: url),
            .slackApp(
                targets: [
                    .deepLink(URL(string: "slack://channel?team=T051ZG418JH&id=C0BRWA34YBX")!),
                    .universalLink(URL(string: "https://slack.com/archives/C0BRWA34YBX")!),
                ],
                fallback: url
            )
        )

        let withMessage = URL(string: "https://slack.com/app_redirect?channel=C0BRWA34YBX&team=E08QHS7AD3M&message_ts=1795893935.948849")!
        XCTAssertEqual(
            SlackPermalink.handoff(for: withMessage),
            .slackApp(
                targets: [
                    .deepLink(URL(string: "slack://channel?team=E08QHS7AD3M&id=C0BRWA34YBX&message=1795893935.948849")!),
                    .universalLink(URL(string: "https://slack.com/archives/C0BRWA34YBX/p1795893935948849")!),
                ],
                fallback: withMessage
            )
        )

        let userDM = URL(string: "https://slack.com/app_redirect?channel=U0123ABCDEF&team=T051ZG418JH")!
        XCTAssertEqual(
            SlackPermalink.handoff(for: userDM),
            .slackApp(
                targets: [.deepLink(URL(string: "slack://user?team=T051ZG418JH&id=U0123ABCDEF")!)],
                fallback: userDM
            )
        )

        let teamOnly = URL(string: "https://slack.com/app_redirect?team=T051ZG418JH")!
        XCTAssertEqual(
            SlackPermalink.handoff(for: teamOnly),
            .slackApp(
                targets: [.deepLink(URL(string: "slack://open?team=T051ZG418JH")!)],
                fallback: teamOnly
            )
        )
    }

    func testAppRedirectWithoutTeamRewritesToUniversalLink() {
        let channelOnly = URL(string: "https://slack.com/app_redirect?channel=D0BQ6B6PNN5")!
        XCTAssertEqual(
            SlackPermalink.handoff(for: channelOnly),
            .slackApp(
                targets: [.universalLink(URL(string: "https://slack.com/archives/D0BQ6B6PNN5")!)],
                fallback: channelOnly
            )
        )

        let withThreadTS = URL(string: "https://spacexsi.enterprise.slack.com/app_redirect?channel=C0BRWA34YBX&thread_ts=1795893935.948849")!
        XCTAssertEqual(
            SlackPermalink.handoff(for: withThreadTS),
            .slackApp(
                targets: [.universalLink(URL(string: "https://slack.com/archives/C0BRWA34YBX/p1795893935948849")!)],
                fallback: withThreadTS
            )
        )

        let withBothTS = URL(string: "https://slack.com/app_redirect?channel=C0BRWA34YBX&message_ts=1795893935.948849&thread_ts=1795890000.000000")!
        XCTAssertEqual(
            SlackPermalink.handoff(for: withBothTS),
            .slackApp(
                targets: [.universalLink(URL(string: "https://slack.com/archives/C0BRWA34YBX/p1795893935948849?thread_ts=1795890000.000000")!)],
                fallback: withBothTS
            )
        )
    }

    func testAppRedirectChannelNamesStayInBrowser() {
        XCTAssertEqual(SlackPermalink.handoff(for: URL(string: "https://slack.com/app_redirect?channel=general")!), .inAppBrowser)
        XCTAssertEqual(SlackPermalink.handoff(for: URL(string: "https://slack.com/app_redirect?channel=Design")!), .inAppBrowser)
        XCTAssertEqual(SlackPermalink.handoff(for: URL(string: "https://slack.com/app_redirect?channel=general&team=T051ZG418JH")!), .inAppBrowser)
        XCTAssertEqual(SlackPermalink.handoff(for: URL(string: "https://slack.com/app_redirect?channel=X0123")!), .inAppBrowser)
        XCTAssertEqual(SlackPermalink.handoff(for: URL(string: "https://slack.com/app_redirect?channel=U0123ABCDEF")!), .inAppBrowser)
        XCTAssertEqual(SlackPermalink.handoff(for: URL(string: "https://slack.com/app_redirect")!), .inAppBrowser)
    }

    // MARK: - Docs, Messages, Canvas, Files, Lists, Huddle, Calls, Team

    func testDocsCanvasLinks() {
        let enterpriseDoc = URL(string: "https://spacexsi.enterprise.slack.com/docs/T051ZG418JH/F0BUBLTAMKM")!
        XCTAssertEqual(
            SlackPermalink.handoff(for: enterpriseDoc),
            .slackApp(
                targets: [
                    .universalLink(enterpriseDoc),
                    .deepLink(URL(string: "slack://file?team=T051ZG418JH&id=F0BUBLTAMKM")!),
                    .universalLink(URL(string: "https://slack.com/docs/T051ZG418JH/F0BUBLTAMKM")!),
                ],
                fallback: enterpriseDoc
            )
        )

        let workspaceDoc = URL(string: "https://acme.slack.com/docs/T051ZG418JH/F0BUBLTAMKM")!
        XCTAssertEqual(
            SlackPermalink.handoff(for: workspaceDoc),
            .slackApp(
                targets: [
                    .universalLink(workspaceDoc),
                    .deepLink(URL(string: "slack://file?team=T051ZG418JH&id=F0BUBLTAMKM")!),
                ],
                fallback: workspaceDoc
            )
        )

        XCTAssertEqual(SlackPermalink.handoff(for: URL(string: "https://slack.com/docs")!), .inAppBrowser)
        XCTAssertEqual(SlackPermalink.handoff(for: URL(string: "https://slack.com/docs/getting-started/intro")!), .inAppBrowser)
    }

    func testMessagesLinks() {
        let enterpriseDM = URL(string: "https://spacexsi.enterprise.slack.com/messages/D0BQ2M41HP0")!
        XCTAssertEqual(
            SlackPermalink.handoff(for: enterpriseDM),
            .slackApp(
                targets: [
                    .universalLink(enterpriseDM),
                    .universalLink(URL(string: "https://slack.com/archives/D0BQ2M41HP0")!),
                ],
                fallback: enterpriseDM
            )
        )

        let enterpriseMessage = URL(string: "https://spacexsi.enterprise.slack.com/messages/C0BRWA34YBX/p1796055510745549?thread_ts=1796055000.000000")!
        XCTAssertEqual(
            SlackPermalink.handoff(for: enterpriseMessage),
            .slackApp(
                targets: [
                    .universalLink(enterpriseMessage),
                    .universalLink(URL(string: "https://slack.com/archives/C0BRWA34YBX/p1796055510745549?thread_ts=1796055000.000000")!),
                ],
                fallback: enterpriseMessage
            )
        )

        let workspaceMessages = URL(string: "https://acme.slack.com/messages/C0123")!
        XCTAssertEqual(
            SlackPermalink.handoff(for: workspaceMessages),
            .slackApp(targets: [.universalLink(workspaceMessages)], fallback: workspaceMessages)
        )

        XCTAssertEqual(SlackPermalink.handoff(for: URL(string: "https://acme.slack.com/messages/X0123")!), .inAppBrowser)
        XCTAssertEqual(SlackPermalink.handoff(for: URL(string: "https://acme.slack.com/messages/general")!), .inAppBrowser)
    }

    func testOtherAASASurfaces() {
        let cases: [(String, String?)] = [
            ("https://spacexsi.enterprise.slack.com/canvas/C0BRWA34YBX", "https://slack.com/canvas/C0BRWA34YBX"),
            ("https://spacexsi.enterprise.slack.com/files/U0123/F0BUBLTAMKM/spec.pdf", "https://slack.com/files/U0123/F0BUBLTAMKM/spec.pdf"),
            ("https://spacexsi.enterprise.slack.com/lists/T051ZG418JH/F0BUBLTAMKM", "https://slack.com/lists/T051ZG418JH/F0BUBLTAMKM"),
            ("https://spacexsi.enterprise.slack.com/huddle/T051ZG418JH/C0BRWA34YBX", "https://slack.com/huddle/T051ZG418JH/C0BRWA34YBX"),
            ("https://spacexsi.enterprise.slack.com/calls/R0123ABCDEF", "https://slack.com/calls/R0123ABCDEF"),
            ("https://spacexsi.enterprise.slack.com/team/U0123ABCDEF", "https://slack.com/team/U0123ABCDEF"),
            ("https://app.slack.com/huddle/T051ZG418JH/C0BRWA34YBX", nil),
            ("https://acme.slack.com/canvas/F0123", nil),
            ("https://acme.slack.com/files/U0123/F0123/doc.txt", nil),
            ("https://acme.slack.com/lists/T0123/F0123", nil),
            ("https://acme.slack.com/calls/R0123", nil),
            ("https://acme.slack.com/team/U0123", nil),
        ]

        for (raw, normalizedRaw) in cases {
            let url = URL(string: raw)!
            var expected: [SlackOpenTarget] = [.universalLink(url)]
            if let normalizedRaw {
                expected.append(.universalLink(URL(string: normalizedRaw)!))
            }
            XCTAssertEqual(
                SlackPermalink.handoff(for: url),
                .slackApp(targets: expected, fallback: url),
                "unexpected handoff for \(raw)"
            )
        }

        // Bare surface roots stay in Safari.
        for bare in ["canvas", "files", "lists", "huddle", "calls", "team"] {
            XCTAssertEqual(SlackPermalink.handoff(for: URL(string: "https://slack.com/\(bare)")!), .inAppBrowser)
        }
    }

    // MARK: - Non-App, Excluded, and Malformed URLs

    func testNonSlackURLs() {
        XCTAssertEqual(SlackPermalink.handoff(for: URL(string: "https://linear.app/acme/issue/ENG-1")!), .inAppBrowser)
        XCTAssertEqual(SlackPermalink.handoff(for: URL(string: "https://www.notion.so/Page-abc123")!), .inAppBrowser)
    }

    func testExcludedAndMaliciousURLsStayInBrowser() {
        let browserURLs = [
            "https://evil.slack.com.example/archives/C0123/p1700000000000000",
            "https://not-slack.com/archives/C0123/p1700000000000000",
            "https://api.slack.com/methods/chat.postMessage",
            "https://api.slack.com/docs/T051ZG418JH/F0BUBLTAMKM",
            "https://hooks.slack.com/services/T00000000/B00000000/XXXXXXXXXXXXXXXX",
            "https://mcp.slack.com/archives/C0123",
            "https://status.slack.com/team/U0123",
            "https://files.slack.com/files/U0123/F0123/img.png",
            "https://slack.com/pricing",
            "https://slack.com/oauth/v2/authorize?client_id=123",
            "https://acme.slack.com/archives",
            "https://acme.slack.com/archives/X0123",
            "https://acme.slack.com/archives/X0123/p1700000000000000",
            "https://acme.slack.com/archives/C0123/notamessage",
            "https://acme.slack.com/archives/C0123/p",
            "https://acme.slack.com/archives/C0123/p123abc",
            "https://acme.slack.com/archives/C0123/p1700000000000000/extra",
            "https://app.slack.com/client",
            "https://app.slack.com/client/notateam/C0123",
            "https://app.slack.com/client/T051ZG418JH/X0123",
            "https://app.slack.com/client/T051ZG418JH/C0123/notamessage",
            "https://app.slack.com/client/T051ZG418JH/C0123/thread/badslug",
            "https://acme.slack.com:8443/archives/C0123",
        ]

        for raw in browserURLs {
            let url = URL(string: raw)!
            XCTAssertEqual(SlackPermalink.handoff(for: url), .inAppBrowser, "expected .inAppBrowser for \(raw)")
        }
    }

    func testNonHTTPSchemesUseSystem() {
        XCTAssertEqual(SlackPermalink.handoff(for: URL(string: "mailto:a@b.co")!), .system)
        XCTAssertEqual(SlackPermalink.handoff(for: URL(string: "slack://channel?team=T051ZG418JH&id=C0BRWA34YBX")!), .system)
    }

    // MARK: - Ordered Attempt Execution & Safari Fallback

    func testPerformHandoffStopsOnFirstSuccessfulTarget() {
        let original = URL(string: "https://spacexsi.enterprise.slack.com/docs/T051ZG418JH/F0BUBLTAMKM")!
        let handoff = SlackPermalink.handoff(for: original)

        var tried: [SlackOpenTarget] = []
        var browserFallback: URL?
        var systemOpened: URL?

        SlackPermalink.performHandoff(
            handoff,
            originalURL: original,
            tryOpen: { target, done in
                tried.append(target)
                done(tried.count == 2) // 1st fails, 2nd (slack://file) succeeds
            },
            openSystem: { systemOpened = $0 },
            openInAppBrowser: { browserFallback = $0 }
        )

        XCTAssertEqual(tried, [
            .universalLink(original),
            .deepLink(URL(string: "slack://file?team=T051ZG418JH&id=F0BUBLTAMKM")!),
        ])
        XCTAssertNil(browserFallback)
        XCTAssertNil(systemOpened)
    }

    func testPerformHandoffFallsBackToOriginalWebURLWhenAllTargetsFail() {
        let original = URL(string: "https://spacexsi.enterprise.slack.com/docs/T051ZG418JH/F0BUBLTAMKM")!
        let handoff = SlackPermalink.handoff(for: original)

        var tried: [SlackOpenTarget] = []
        var browserFallback: URL?

        SlackPermalink.performHandoff(
            handoff,
            originalURL: original,
            tryOpen: { target, done in
                tried.append(target)
                done(false)
            },
            openSystem: { _ in XCTFail("should not open via system") },
            openInAppBrowser: { browserFallback = $0 }
        )

        XCTAssertEqual(tried, [
            .universalLink(original),
            .deepLink(URL(string: "slack://file?team=T051ZG418JH&id=F0BUBLTAMKM")!),
            .universalLink(URL(string: "https://slack.com/docs/T051ZG418JH/F0BUBLTAMKM")!),
        ])
        XCTAssertEqual(browserFallback, original)
    }

    func testPerformHandoffWebClientFallsBackToOriginalAppSlackURL() {
        let original = URL(string: "https://app.slack.com/client/E08QHS7AD3M/C0BQ48P3DGB/thread/C0BQ48P3DGB-1795893935.948849")!
        let handoff = SlackPermalink.handoff(for: original)

        var tried: [SlackOpenTarget] = []
        var browserFallback: URL?

        SlackPermalink.performHandoff(
            handoff,
            originalURL: original,
            tryOpen: { target, done in
                tried.append(target)
                done(false)
            },
            openSystem: { _ in XCTFail("should not open via system") },
            openInAppBrowser: { browserFallback = $0 }
        )

        XCTAssertEqual(tried, [
            .deepLink(URL(string: "slack://channel?team=E08QHS7AD3M&id=C0BQ48P3DGB&message=1795893935.948849")!),
        ])
        XCTAssertEqual(browserFallback, original)
    }

    func testPerformHandoffRoutesBrowserAndSystemDirectly() {
        let web = URL(string: "https://linear.app/acme/issue/ENG-1")!
        var browserURL: URL?
        SlackPermalink.performHandoff(
            SlackPermalink.handoff(for: web),
            originalURL: web,
            tryOpen: { _, _ in XCTFail("should not attempt Slack handoff") },
            openSystem: { _ in XCTFail("should not open via system") },
            openInAppBrowser: { browserURL = $0 }
        )
        XCTAssertEqual(browserURL, web)

        let mail = URL(string: "mailto:a@b.co")!
        var systemURL: URL?
        SlackPermalink.performHandoff(
            SlackPermalink.handoff(for: mail),
            originalURL: mail,
            tryOpen: { _, _ in XCTFail("should not attempt Slack handoff") },
            openSystem: { systemURL = $0 },
            openInAppBrowser: { _ in XCTFail("should not open in browser") }
        )
        XCTAssertEqual(systemURL, mail)
    }
}

import XCTest
@testable import Zeron

final class SlackPermalinkTests: XCTestCase {
    func testEnterpriseWorkspacePermalink() {
        let url = URL(string: "https://spacexsi.enterprise.slack.com/archives/C0BRACY7GP5/p1793720633555769")!
        XCTAssertEqual(SlackPermalink.handoff(for: url), .slackApp)
    }

    func testNormalWorkspacePermalink() {
        let url = URL(string: "https://acme.slack.com/archives/C0123ABCDEF/p1700000000000000")!
        XCTAssertEqual(SlackPermalink.handoff(for: url), .slackApp)
    }

    func testThreadPermalink() {
        let url = URL(string: "https://acme.slack.com/archives/D0123ABCDEF/p1700000000000000?thread_ts=1700000000.000000&cid=D0123ABCDEF")!
        XCTAssertEqual(SlackPermalink.handoff(for: url), .slackApp)
    }

    func testNonSlackURL() {
        let url = URL(string: "https://linear.app/acme/issue/ENG-1")!
        XCTAssertEqual(SlackPermalink.handoff(for: url), .inAppBrowser)
        let notion = URL(string: "https://www.notion.so/Page-abc123")!
        XCTAssertEqual(SlackPermalink.handoff(for: notion), .inAppBrowser)
    }

    func testMalformed() {
        XCTAssertEqual(SlackPermalink.handoff(for: URL(string: "https://acme.slack.com/archives/C0123")!), .inAppBrowser)
        XCTAssertEqual(SlackPermalink.handoff(for: URL(string: "https://acme.slack.com/archives/X0123/p1700000000000000")!), .inAppBrowser)
        XCTAssertEqual(SlackPermalink.handoff(for: URL(string: "https://acme.slack.com/messages/C0123")!), .inAppBrowser)
        XCTAssertEqual(SlackPermalink.handoff(for: URL(string: "https://evil.slack.com.example/archives/C0123/p1700000000000000")!), .inAppBrowser)
        XCTAssertEqual(SlackPermalink.handoff(for: URL(string: "mailto:a@b.co")!), .system)
    }
}

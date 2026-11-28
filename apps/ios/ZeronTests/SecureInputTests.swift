// The phone's side of Zeron's secure_input. The value must travel in exactly
// one shape — SubmitSecureInput's `secret` — and nowhere else.

import UIKit
import XCTest
@testable import Zeron

final class SecureInputTests: XCTestCase {
    /// A `WatchSecureInput` item off the wire: the bare prompt list (serde
    /// camelCase), metadata only.
    func testAWatchFrameDecodesToPromptsWithoutAValue() throws {
        let json = """
        [{"requestId":"si-2","chatId":"chat-1","label":"GitHub token","prompt":"Authenticate the release.",
          "envVar":"GITHUB_TOKEN","actions":"write GITHUB_TOKEN to .env","requestedAtMs":1787250600500},
         {"requestId":"si-1","chatId":"chat-1","label":"npm token","prompt":"Publish.",
          "envVar":"NPM_TOKEN","actions":"run `npm publish` with NPM_TOKEN in its environment (command output will be withheld)",
          "requestedAtMs":1787250600000},
         {"requestId":"si-3","chatId":"chat-2","label":"Other","prompt":"x","envVar":"X",
          "actions":"write X to .env","requestedAtMs":1}]
        """
        let prompts = try JSONDecoder().decode([SecureInputPrompt].self, from: Data(json.utf8))
        XCTAssertEqual(prompts.count, 3)
        XCTAssertEqual(SecureInput.prompt(for: "chat-1", in: prompts)?.requestId, "si-1",
                       "the oldest request on the open chat goes first")
        XCTAssertEqual(SecureInput.prompt(for: "chat-2", in: prompts)?.envVar, "X")
        XCTAssertNil(SecureInput.prompt(for: "chat-9", in: prompts))
    }

    func testSubmitCarriesTheSecretAndNothingElse() throws {
        let prompt = SecureInputPrompt(requestId: "si-1", chatId: "chat-1", label: "Token", prompt: "p",
                                       envVar: "TOKEN", actions: "write TOKEN to .env", requestedAtMs: 0)
        let params = SecureInput.submitParams(prompt, secret: "hunter2")
        XCTAssertEqual(Set(params.keys), ["chatId", "requestId", "secret"])
        XCTAssertEqual(params["secret"] as? String, "hunter2")
        XCTAssertEqual(params["requestId"] as? String, "si-1")

        let decline = SecureInput.declineParams(prompt)
        XCTAssertEqual(Set(decline.keys), ["chatId", "requestId", "declined"])
        XCTAssertEqual(decline["declined"] as? Bool, true)
        XCTAssertNil(decline["secret"], "a decline never carries a value")
    }

    func testTheReplySaysWhetherTheHostTookIt() throws {
        let reply = try JSONDecoder().decode(SecureInput.SubmitReply.self,
                                             from: Data(#"{"accepted":false}"#.utf8))
        XCTAssertFalse(reply.accepted)
    }

    /// The sheet can't be swiped away and never starts with a value in it.
    @MainActor
    func testTheSheetIsModalAndStartsEmpty() {
        let prompt = SecureInputPrompt(requestId: "si-1", chatId: "chat-1", label: "Token", prompt: "p",
                                       envVar: "TOKEN", actions: "write TOKEN to .env", requestedAtMs: 0)
        let sheet = SecureInputViewController(prompt: prompt) { nil }
        sheet.loadViewIfNeeded()
        XCTAssertTrue(sheet.isModalInPresentation)
        let fields = sheet.view.allSubviews.compactMap { $0 as? UITextField }
        XCTAssertEqual(fields.count, 1)
        XCTAssertTrue(fields[0].isSecureTextEntry)
        XCTAssertEqual(fields[0].text ?? "", "")
    }
}

private extension UIView {
    var allSubviews: [UIView] { subviews + subviews.flatMap(\.allSubviews) }
}

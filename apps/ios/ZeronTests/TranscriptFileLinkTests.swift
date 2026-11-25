// Transcript file links on the phone follow the desktop's file-link grammar
// (crates/ui/src/workspace_links.rs `classify_file_link`).

import XCTest
@testable import Zeron

final class TranscriptFileLinkTests: XCTestCase {
    private func link(_ target: String) -> (String, Int?)? {
        TranscriptFileLink(target).map { ($0.path, $0.line) }
    }

    func testAbsolutePathsAreHostFiles() {
        XCTAssertEqual(link("/tmp/duo-shots/now-primary.png")?.0, "/tmp/duo-shots/now-primary.png")
        XCTAssertEqual(link("/tmp/duo shots/a b.png")?.0, "/tmp/duo shots/a b.png")
        XCTAssertEqual(link("/tmp/duo%20shots/a.png")?.0, "/tmp/duo shots/a.png")
        XCTAssertTrue(TranscriptFileLink("/tmp/a.png")!.isAbsolute)
        // No extension: plain text, unless it is a file URL.
        XCTAssertNil(link("/usr/bin/ls"))
        XCTAssertEqual(link("file:///usr/bin/ls")?.0, "/usr/bin/ls")
    }

    func testRelativePathsResolveInTheChatFolder() {
        XCTAssertEqual(link("tweak/Sources/Navbar/TabBar.x")?.0, "tweak/Sources/Navbar/TabBar.x")
        XCTAssertFalse(TranscriptFileLink("src/main.rs")!.isAbsolute)
        XCTAssertEqual(link("zeron-file:crates/ui/src/transcript.rs")?.0, "crates/ui/src/transcript.rs")
        XCTAssertEqual(link("zeron-file:apps/My%20App/a.swift")?.0, "apps/My App/a.swift")
        XCTAssertNil(link("Makefile"))
        XCTAssertNil(link("~/notes.md"))
    }

    func testLineReferences() {
        XCTAssertEqual(link("src/main.rs:12")?.1, 12)
        XCTAssertEqual(link("src/main.rs:12:5")?.1, 12)
        XCTAssertEqual(link("src/main.rs:12-20")?.1, 12)
        XCTAssertEqual(link("src/main.rs#L7")?.1, 7)
        XCTAssertEqual(link("src/main.rs#L7C2-L9")?.1, 7)
        XCTAssertEqual(link("/tmp/a.txt:3")?.0, "/tmp/a.txt")
        XCTAssertEqual(link("README.md#install")?.0, "README.md")
        XCTAssertNil(link("README.md#install")?.1)
        XCTAssertNil(link("src/main.rs:0"))
        XCTAssertNil(link("src/main.rs:20-12"))
        XCTAssertNil(link("src/main.rs#L0"))
    }

    func testUrlsAndUnsafePathsAreNotFiles() {
        XCTAssertNil(link("https://example.com/a.png"))
        XCTAssertNil(link("mailto:a@b.co"))
        XCTAssertNil(link("zeron-chat:472ba185"))
        XCTAssertNil(link("zeron-preview://image?ref=%2Ftmp%2Fa.png"))
        XCTAssertNil(link("file://host/tmp/a.png"))
        XCTAssertNil(link("file:///tmp/a.png?x=1"))
        XCTAssertNil(link("../secret.txt"))
        XCTAssertNil(link("/tmp/../etc/passwd.txt"))
        XCTAssertNil(link("//server/share.txt"))
        XCTAssertNil(link("/tmp/dir/"))
        XCTAssertNil(link("zeron-file:/etc/hosts.txt"))
        XCTAssertNil(link(""))
    }
}

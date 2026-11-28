// The Git sheet's pure parts: splitting the host's multi-file patch into
// per-file hunks with line numbers, decoding the host's wire shapes, and the
// base the branch scope compares with.

import XCTest
@testable import Zeron

final class GitTests: XCTestCase {
    func testAPatchSplitsIntoFilesWithLineNumbers() {
        let patch = """
        diff --git a/src/app.rs b/src/app.rs
        index 1111111..2222222 100644
        --- a/src/app.rs
        +++ b/src/app.rs
        @@ -10,4 +10,5 @@ fn main() {
             let a = 1;
        -    let b = 2;
        +    let b = 3;
        +    let c = 4;
             run(a, b);
        \\ No newline at end of file
        diff --git a/new.txt b/new.txt
        new file mode 100644
        index 0000000..3333333
        --- /dev/null
        +++ b/new.txt
        @@ -0,0 +1,2 @@
        +hello
        +--- not a header
        diff --git a/logo.png b/logo.png
        index 4444444..5555555 100644
        Binary files a/logo.png and b/logo.png differ

        """
        let files = UnifiedDiff.parse(patch)
        XCTAssertEqual(files.map(\.path), ["src/app.rs", "new.txt", "logo.png"])

        let app = files[0]
        XCTAssertNil(app.oldPath)
        XCTAssertEqual(app.lines.map(\.kind), [.hunk, .context, .removed, .added, .added, .context, .note])
        XCTAssertEqual(app.lines[1].oldLine, 10)
        XCTAssertEqual(app.lines[1].newLine, 10)
        XCTAssertEqual(app.lines[2].oldLine, 11)
        XCTAssertEqual(app.lines[2].text, "    let b = 2;")
        XCTAssertEqual(app.lines[3].newLine, 11)
        XCTAssertEqual(app.lines[4].newLine, 12)
        XCTAssertEqual(app.lines[5].oldLine, 12)
        XCTAssertEqual(app.lines[5].newLine, 13)
        XCTAssertEqual(app.lines[6].text, "No newline at end of file")

        let added = files[1]
        XCTAssertEqual(added.lines.map(\.kind), [.hunk, .added, .added])
        XCTAssertEqual(added.lines[2].text, "--- not a header")
        XCTAssertEqual(added.lines[2].newLine, 2)

        XCTAssertTrue(files[2].binary)
        XCTAssertTrue(files[2].lines.isEmpty)
    }

    func testARenameKeepsItsOldPath() {
        let patch = """
        diff --git a/old/name.swift b/new/name.swift
        similarity index 90%
        rename from old/name.swift
        rename to new/name.swift
        --- a/old/name.swift
        +++ b/new/name.swift
        @@ -1 +1 @@
        -let x = 1
        +let x = 2
        """
        let files = UnifiedDiff.parse(patch)
        XCTAssertEqual(files.count, 1)
        XCTAssertEqual(files[0].path, "new/name.swift")
        XCTAssertEqual(files[0].oldPath, "old/name.swift")
        XCTAssertEqual(files[0].lines.first?.kind, .hunk)
        XCTAssertEqual(files[0].lines[1].oldLine, 1)
        XCTAssertEqual(files[0].lines[2].newLine, 1)
    }

    func testAnEmptyPatchHasNoFiles() {
        XCTAssertTrue(UnifiedDiff.parse("").isEmpty)
        XCTAssertTrue(UnifiedDiff.parse("\n").isEmpty)
    }

    func testTheHostsDiffAndHistoryDecode() throws {
        let diff = try JSONDecoder().decode(GitCheckoutDiff.self, from: Data("""
        {"checkoutId":"c1","deviceId":"d1","cwd":"/repo","patch":"","files":[
          {"path":"a.txt","status":"modified","additions":1,"deletions":2},
          {"path":"b.png","oldPath":"c.png","status":"renamed","additions":0,"deletions":0,"binary":true}
        ],"additions":1,"deletions":2,"truncated":false,"checksum":"x","updatedAt":"2026-10-26T10:00:00Z"}
        """.utf8))
        XCTAssertEqual(diff.files.count, 2)
        XCTAssertFalse(diff.files[0].binary)
        XCTAssertEqual(diff.files[1].oldPath, "c.png")
        XCTAssertFalse(diff.isClean)

        let page = try JSONDecoder().decode(GitHistoryPage.self, from: Data("""
        {"commits":[{"sha":"abcdef0123","parentShas":["1"],"subject":"Fix","authorName":"A","authorEmail":"a@x",
          "authoredAt":"2026-10-26T09:00:00Z","refs":[{"kind":"branch","label":"main"},{"kind":"tag","label":"v1"}]}],
         "branchTips":[],"headSha":"abcdef0123","nextCursor":100,"totalCount":250,"headCommitCount":250,
         "comparison":{"base":"origin/main","ahead":2,"behind":0}}
        """.utf8))
        XCTAssertEqual(page.commits.first?.shortSha, "abcdef0")
        XCTAssertEqual(page.commits.first?.refs.map(\.kind), [.branch, .tag])
        XCTAssertEqual(page.nextCursor, 100)
        XCTAssertEqual(page.comparison, GitHistoryComparison(base: "origin/main", ahead: 2, behind: 0))
    }

    func testTheBranchScopeComparesWithTheDefaultBranch() {
        XCTAssertEqual(GitBaseRef.preferred(["main", "feature"], current: "feature"), "main")
        // On the default branch itself, compare with another integration branch.
        XCTAssertEqual(GitBaseRef.preferred(["develop", "main", "x"], current: "develop"), "main")
        XCTAssertEqual(GitBaseRef.preferred(["solo", "other"], current: "solo"), "other")
        XCTAssertNil(GitBaseRef.preferred(["only"], current: "only"))
        XCTAssertNil(GitBaseRef.preferred([], current: nil))
    }

    func testCommitTimesReadAsRelative() {
        let now = GitTime.date("2026-10-26T12:00:00Z")!
        XCTAssertEqual(GitTime.ago("2026-10-26T11:59:30Z", now: now), "now")
        XCTAssertNotNil(GitTime.ago("2026-10-26T09:00:00+00:00", now: now))
        XCTAssertNil(GitTime.ago("not a date", now: now))
    }
}

// The `@` menu's layout: every row keeps its own height and its own place,
// however many chats and files a query finds.

import XCTest
@testable import Zeron

final class MentionSuggestionsTests: XCTestCase {
    private func chats(_ n: Int) -> [ChatMentionCandidate] {
        (0..<n).map { ChatMentionCandidate(id: "c\($0)", title: "Recall past chats \($0)", detail: "zeron · \($0)d") }
    }

    private func files(_ n: Int) -> [FileMatch] {
        (0..<n).map { FileMatch(path: "server/src/file\($0).js", isDir: false) }
    }

    /// The menu as the composer hosts it: pinned by its sides and bottom, as
    /// tall as it asks to be.
    private func hosted(_ menu: MentionSuggestions) -> UIView {
        let window = UIWindow(frame: CGRect(x: 0, y: 0, width: 390, height: 800))
        window.isHidden = false
        let host = UIView(frame: window.bounds)
        window.addSubview(host)
        addTeardownBlock { window.isHidden = true }
        menu.translatesAutoresizingMaskIntoConstraints = false
        host.addSubview(menu)
        NSLayoutConstraint.activate([
            menu.leadingAnchor.constraint(equalTo: host.leadingAnchor),
            menu.trailingAnchor.constraint(equalTo: host.trailingAnchor),
            menu.bottomAnchor.constraint(equalTo: host.bottomAnchor),
        ])
        return host
    }

    private func rows(in view: UIView) -> [UIButton] {
        view.subviews.flatMap { ($0 as? UIButton).map { [$0] } ?? rows(in: $0) }
    }

    /// Each row at least as tall as its content, and below the row before it.
    private func assertRowsStack(_ menu: MentionSuggestions, _ count: Int, file: StaticString = #filePath, line: UInt = #line) {
        let rows = rows(in: menu)
        XCTAssertEqual(rows.count, count, file: file, line: line)
        var bottom = -CGFloat.greatestFiniteMagnitude
        for row in rows {
            let id = row.accessibilityIdentifier ?? "?"
            let needs = row.systemLayoutSizeFitting(UIView.layoutFittingCompressedSize).height
            XCTAssertGreaterThanOrEqual(row.frame.height, needs - 0.5, "\(id) is squashed", file: file, line: line)
            XCTAssertGreaterThanOrEqual(row.frame.minY, bottom - 0.5, "\(id) overlaps the row above", file: file, line: line)
            bottom = row.frame.maxY
        }
    }

    /// More rows than the menu shows: it scrolls, and no row gives up its
    /// height to make the list fit.
    func testRowsKeepTheirHeightWhenTheListOverflows() {
        let menu = MentionSuggestions()
        let host = hosted(menu)
        menu.show(files(4), chats: chats(5))
        host.layoutIfNeeded()
        assertRowsStack(menu, 9)
        let scroll = try! XCTUnwrap(rows(in: menu).first?.superview?.superview as? UIScrollView)
        XCTAssertGreaterThan(scroll.contentSize.height, scroll.bounds.height, "the list scrolls")
        let first = rows(in: menu).prefix(4).map(\.frame.height)
        XCTAssertEqual(scroll.bounds.height, first[0] + first[1] + first[2] + first[3] / 2 + 8, accuracy: 0.5, "three and a half rows show")
    }

    /// Results change under a menu that stays up: chats first, then the
    /// files' answer, then a narrower query.
    func testRowsStackAsResultsChange() {
        let menu = MentionSuggestions()
        let host = hosted(menu)
        menu.show([], chats: chats(5))
        host.layoutIfNeeded()
        assertRowsStack(menu, 5)
        menu.show(files(5), chats: chats(5))
        host.layoutIfNeeded()
        assertRowsStack(menu, 10)
        menu.show(files(2), chats: chats(1))
        host.layoutIfNeeded()
        assertRowsStack(menu, 3)
        XCTAssertEqual(menu.bounds.height, rows(in: menu).map(\.frame.height).reduce(0, +) + 8, accuracy: 0.5, "a short list fits its rows")
        menu.show(files(4), chats: [])
        host.layoutIfNeeded()
        assertRowsStack(menu, 4)
    }
}

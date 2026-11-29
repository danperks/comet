import UIKit
import XCTest
@testable import Zeron

/// Chat actions live on the navigation item so iPhone Duo can move them into the vertical bar.
final class SessionNavItemsTests: XCTestCase {
    func testPinnedNewChatAndOverflowAreNavigationItems() {
        let item = UINavigationItem()
        let plus = UIBarButtonItem(title: "New chat", image: UIImage(systemName: "plus"))
        plus.accessibilityIdentifier = "session-new-chat"
        if #available(iOS 27.0, *) {
            plus.visibilityPriority = .high
        }
        let voice = UIBarButtonItem(title: "Voice", image: UIImage(systemName: "waveform"))
        let browser = UIBarButtonItem(title: "Browser", image: UIImage(systemName: "globe"))
        let terminal = UIBarButtonItem(title: "Terminal", image: UIImage(systemName: "apple.terminal"))
        let screen = UIBarButtonItem(title: "Remote Desktop", image: UIImage(systemName: "display"))
        SessionNavInstall.apply(to: item, actions: [screen, voice, browser, terminal], newChat: plus, showsNewChat: true, overflow: UIDeferredMenuElement { _ in })
        XCTAssertFalse(item.leftItemsSupplementBackButton)
        XCTAssertEqual(item.trailingItemGroups.map { $0.barButtonItems.map(\.title) }, [["Remote Desktop"], ["Voice"], ["Browser"], ["Terminal"]])
        XCTAssertTrue(item.trailingItemGroups.allSatisfy { $0.barButtonItems.count == 1 && $0.representativeItem == nil })
        guard let pinned = item.pinnedTrailingGroup else {
            XCTFail("pinnedTrailingGroup holds New chat")
            return
        }
        XCTAssertEqual(pinned.barButtonItems.map(\.title), ["New chat"])
        XCTAssertEqual(pinned.barButtonItems.count, 1)
        XCTAssertNil(pinned.representativeItem)
        XCTAssertNotNil(item.additionalOverflowItems)
        XCTAssertTrue(item.rightBarButtonItems?.isEmpty ?? true)
        if #available(iOS 27.1, *) {
            XCTAssertEqual(item.verticalBarCompressionBehavior, .prefersBarItems)
        }
        SessionNavInstall.apply(to: item, actions: [voice, terminal], newChat: plus, showsNewChat: false, overflow: UIDeferredMenuElement { _ in })
        XCTAssertNil(item.pinnedTrailingGroup)
        XCTAssertEqual(item.trailingItemGroups.map { $0.barButtonItems.map(\.title) }, [["Voice"], ["Terminal"]])
        XCTAssertTrue(item.trailingItemGroups.allSatisfy { $0.barButtonItems.count == 1 })
        XCTAssertFalse(item.trailingItemGroups.contains { $0.barButtonItems.contains(where: { $0 === plus }) })
    }

    /// Screen share asks for the items again on every app change. The Agent
    /// button is one of them, so asking again keeps it, and the bar keeps
    /// the groups it has.
    func testTheSameItemsAppliedAgainStayInPlace() {
        let item = UINavigationItem()
        let plus = UIBarButtonItem(title: "New chat", image: UIImage(systemName: "plus"))
        let voice = UIBarButtonItem(title: "Voice", image: UIImage(systemName: "waveform"))
        let terminal = UIBarButtonItem(title: "Terminal", image: UIImage(systemName: "apple.terminal"))
        let agent = UIBarButtonItem(title: "Agent", image: UIImage(systemName: "rectangle.3.group"))
        let overflow = UIDeferredMenuElement { _ in }
        SessionNavInstall.apply(to: item, actions: [voice, terminal, agent], newChat: plus, showsNewChat: false, overflow: overflow)
        let groups = item.trailingItemGroups
        XCTAssertEqual(groups.map { $0.barButtonItems.map(\.title) }, [["Voice"], ["Terminal"], ["Agent"]])

        SessionNavInstall.apply(to: item, actions: [voice, terminal, agent], newChat: plus, showsNewChat: false, overflow: overflow)
        XCTAssertEqual(item.trailingItemGroups.count, groups.count)
        XCTAssertTrue(zip(item.trailingItemGroups, groups).allSatisfy { $0 === $1 })

        SessionNavInstall.apply(to: item, actions: [voice, terminal], newChat: plus, showsNewChat: true, overflow: overflow)
        XCTAssertEqual(item.trailingItemGroups.map { $0.barButtonItems.map(\.title) }, [["Voice"], ["Terminal"]])
        XCTAssertEqual(item.pinnedTrailingGroup?.barButtonItems.map(\.title), ["New chat"])
    }

    /// Duo only relocates standard items. A customView stays in the top bar.
    @MainActor
    func testRemoteDesktopItemIsStandardWithPrimaryActionAndMenu() {
        var opened: [Bool] = []
        let item = ScreenShareEntry.makeBarItem { opened.append($0) }
        XCTAssertNil(item.customView)
        XCTAssertEqual(item.accessibilityIdentifier, "session-remote-desktop")
        XCTAssertEqual(item.accessibilityLabel, "Remote Desktop")
        XCTAssertNotNil(item.primaryAction)
        let actions = item.menu?.children.compactMap { $0 as? UIAction } ?? []
        XCTAssertEqual(actions.map(\.title), ["Picture in Picture", "Remote Desktop"])
        // UIAction handlers are not invocable from tests; the closures are the same open path.
        _ = opened
        if #available(iOS 27.0, *) {
            XCTAssertEqual(item.visibilityPriority, .low)
        }
    }

    @MainActor
    func testBrowserItemIsStandardWithPrimaryAction() {
        var opened = false
        let item = SessionViewController.makeBrowserBarItem { opened = true }
        XCTAssertNil(item.customView)
        XCTAssertEqual(item.title, "Browser")
        XCTAssertEqual(item.accessibilityIdentifier, "session-browser")
        XCTAssertNotNil(item.primaryAction)
        _ = opened
        if #available(iOS 27.0, *) {
            XCTAssertEqual(item.visibilityPriority, .standard)
        }
    }
}

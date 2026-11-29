import UIKit

/// Puts chat actions on `UINavigationItem` groups.
///
/// UINavigationItem.h: `trailingItemGroups` are the trailing section of the bar
/// (they replace `rightBarButtonItems`). `pinnedTrailingGroup` sits past the
/// overflow and "cannot move to the overflow"; the header says a multi-item
/// pinned group should carry a `representativeItem` or it overflows the bar.
/// UIBarButtonItemGroup.h: when a group has a `representativeItem`, layout shows
/// either the items or that one stand-in (a capsule). A single-item group from
/// `creatingFixedGroup()` has no representative, so each action stays its own
/// round button. On iPhone Duo those trailing groups land in the vertical bar.
///
/// UIBarButtonItem.h: `visibilityPriority` — higher values are kept longer when
/// space is constrained. A single item's fixed group inherits that priority
/// ("When an item is placed in an implicit group, the group inherits this priority").
/// New chat is High, Voice, Browser, and Terminal Standard, Remote Desktop Low.
enum SessionNavInstall {
    /// Leading-to-trailing (top-to-bottom in the Duo vertical bar):
    /// one single-item group each for Remote Desktop (when present), Voice, Browser, Terminal,
    /// and Agent (on a coordinator).
    /// New chat is the only `pinnedTrailingGroup` item when shown.
    /// Pin is overflow-only (`additionalOverflowItems`).
    ///
    /// Callers ask again on every app change. Items that are already there are
    /// left alone, so the bar isn't laid out again for nothing.
    static func apply(to item: UINavigationItem, actions: [UIBarButtonItem], newChat: UIBarButtonItem, showsNewChat: Bool, overflow: UIDeferredMenuElement) {
        let installed = item.trailingItemGroups.map(\.barButtonItems) == actions.map { [$0] }
            && (item.pinnedTrailingGroup?.barButtonItems ?? []) == (showsNewChat ? [newChat] : [])
            && item.additionalOverflowItems === overflow
        guard !installed else { return }
        item.leftItemsSupplementBackButton = false
        item.rightBarButtonItems = []
        item.trailingItemGroups = actions.map { $0.creatingFixedGroup() }
        item.pinnedTrailingGroup = showsNewChat ? newChat.creatingFixedGroup() : nil
        item.additionalOverflowItems = overflow
        // Keyboard up on Duo: keep the chat actions; the tab bar can compress first.
        if #available(iOS 27.1, *) {
            item.verticalBarCompressionBehavior = .prefersBarItems
        }
    }
}

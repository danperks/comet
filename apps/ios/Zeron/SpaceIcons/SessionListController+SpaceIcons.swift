import UIKit

extension SessionListController {
    /// Redraw the session rows in place, so an icon that just arrived replaces
    /// the monogram in its project's tiles.
    func redrawSessionRows() {
        guard dataSource != nil else { return }
        var snapshot = dataSource.snapshot()
        snapshot.reconfigureItems(snapshot.itemIdentifiers.filter {
            if case .session = $0 { return true }
            return false
        })
        dataSource.apply(snapshot, animatingDifferences: false)
    }
}

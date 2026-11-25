// The Machines group on the Sessions page: one row per desktop, laptop or
// server on the account (the core's list, `CoreClient.machines`), online
// first. A row opens that machine's page.

import UIKit

@MainActor
enum MachinesHome {
    static let sectionId = "machines"
    private static let rowPrefix = "machine:"

    static func sections(_ app: AppModel) -> [(id: String, header: String?, folders: [FolderRowVM], sessions: [SessionRowVM])] {
        let rows = folderRows(app.client?.machines() ?? [])
        return rows.isEmpty ? [] : [(sectionId, "Machines", rows, [])]
    }

    static func folderRows(_ machines: [MachineRowView]) -> [FolderRowVM] {
        machines.map { m in
            FolderRowVM(id: rowPrefix + m.id, name: m.online ? m.name : "\(m.name) · Offline",
                        count: Int(m.sessionCount), symbol: m.symbol)
        }
    }

    /// True when `id` was one of ours (and its page is open).
    static func open(_ id: String, from controller: UIViewController, app: AppModel) -> Bool {
        guard id.hasPrefix(rowPrefix) else { return false }
        let deviceId = String(id.dropFirst(rowPrefix.count))
        controller.navigationController?.pushViewController(MachineViewController(app: app, deviceId: deviceId), animated: true)
        return true
    }
}

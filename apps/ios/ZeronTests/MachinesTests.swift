// Machines on the phone: the core's list, page and monitor through the FFI
// (ordering, projects, live sessions, the metrics feed and its formatting are
// tested in crates/client/src/machines.rs) and the Home rows they become.

import UIKit
import XCTest
@testable import Zeron

final class MachinesTests: XCTestCase {
    private func demoClient() throws -> (CoreClient, URL) {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("machines-\(UUID().uuidString)")
        let config = CoreConfig(edgeUrl: "https://edge.invalid", dataDir: dir.path, deviceId: "ios-test",
                                deviceName: "Test", platform: "ios", appVersion: "0")
        let client = try CoreClient(config: config, credentials: .demo(options: AppModel.demoOptions()),
                                    listener: SilentListener())
        return (client, dir)
    }

    func testTheDemoListsItsMachinesWithAPageEach() throws {
        let (client, dir) = try demoClient()
        defer { client.shutdown(); try? FileManager.default.removeItem(at: dir) }
        let machines = client.machines()
        XCTAssertFalse(machines.isEmpty)
        XCTAssertFalse(machines.contains { $0.id == "ios-test" }, "the phone isn't a machine")
        let online = machines.firstIndex { !$0.online } ?? machines.count
        XCTAssertTrue(machines[online...].allSatisfy { !$0.online }, "online machines come first")
        for machine in machines {
            let page = try XCTUnwrap(client.machinePage(deviceId: machine.id))
            XCTAssertEqual(page.name, machine.name)
            XCTAssertTrue(page.active.allSatisfy { $0.deviceId == machine.id })
            XCTAssertTrue(page.active.allSatisfy { $0.indicator == .working || $0.indicator == .awaitingInput })
        }
        XCTAssertNil(client.machinePage(deviceId: "ios-test"))
    }

    func testTheDemoHostReportsNoMetrics() async throws {
        let (client, dir) = try demoClient()
        defer { client.shutdown(); try? FileManager.default.removeItem(at: dir) }
        let machine = try XCTUnwrap(client.machines().first)
        let monitor = client.machineMonitor(deviceId: machine.id)
        XCTAssertEqual(monitor.vitals().status, .waiting)
        await monitor.poll()
        let vitals = monitor.vitals()
        XCTAssertEqual(vitals.status, .unsupported)
        XCTAssertEqual(vitals.note, "This machine's Zeron doesn't report metrics.")
        XCTAssertEqual(vitals.ranges, ["5m", "1h", "24h"])
        await monitor.setRange(range: "24h")
        XCTAssertEqual(monitor.vitals().range, "24h")
    }

    @MainActor
    func testHomeRowsOpenTheirMachine() {
        let rows = MachinesHome.folderRows([
            MachineRowView(id: "mac", name: "Studio", symbol: "laptopcomputer", online: true, sessionCount: 3),
            MachineRowView(id: "box", name: "Box", symbol: "server.rack", online: false, sessionCount: 0),
        ])
        XCTAssertEqual(rows.map(\.id), ["machine:mac", "machine:box"])
        XCTAssertEqual(rows.map(\.name), ["Studio", "Box · Offline"])
        XCTAssertEqual(rows.map(\.count), [3, 0])
        XCTAssertTrue(MachinesHome.sections(AppModel()).isEmpty, "signed out: no group")

        let app = AppModel()
        let nav = UINavigationController(rootViewController: UIViewController())
        XCTAssertFalse(MachinesHome.open("pinned", from: nav.topViewController!, app: app))
        XCTAssertTrue(MachinesHome.open("machine:mac", from: nav.topViewController!, app: app))
        let page = nav.viewControllers.last as? MachineViewController
        XCTAssertEqual(page?.deviceId, "mac")
        page?.loadViewIfNeeded()
        XCTAssertNil(page?.page, "no account, no page")
    }

    func testAStillFromAHostWithoutScreenMethodsSaysSo() async throws {
        let (client, dir) = try demoClient()
        defer { client.shutdown(); try? FileManager.default.removeItem(at: dir) }
        let state = await ScreenStill.fetch(ScreenSignalling(relay: HostRelay(client: client, deviceId: "mac")))
        XCTAssertEqual(state, .failed(title: "Screen sharing unavailable", detail: ScreenShareFailure.unsupported.detail))
    }
}

private final class SilentListener: ClientListener, @unchecked Sendable {
    func onEvent(event: ClientEvent) {}
}

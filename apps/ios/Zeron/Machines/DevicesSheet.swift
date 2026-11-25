// The front page's computer button: a sheet with a card per machine on the
// account, online first. A card opens that machine's page inside the sheet;
// a Mac that can share its screen gets a Screen button on its card. Any card
// can be removed (press and hold); offline ones carry a Remove button.

import SwiftUI
import UIKit

@MainActor
enum DevicesSheet {
    static func barItem(app: AppModel, from controller: UIViewController) -> UIBarButtonItem {
        let item = UIBarButtonItem(image: UIImage(systemName: "laptopcomputer"), primaryAction: UIAction { [weak controller, weak app] _ in
            guard let controller, let app else { return }
            present(app: app, from: controller)
        })
        item.accessibilityLabel = "Devices"
        item.accessibilityIdentifier = "devices"
        return item
    }

    static func present(app: AppModel, from controller: UIViewController) {
        let model = DevicesModel(app: app)
        let host = UIHostingController(rootView: DevicesList(model: model))
        host.title = "Devices"
        host.view.backgroundColor = Palette.background
        let nav = UINavigationController(rootViewController: host)
        nav.navigationBar.titleTextAttributes = [.font: Fonts.ui(.sansSemibold, 17), .foregroundColor: Palette.text]
        nav.navigationBar.tintColor = Palette.text
        host.navigationItem.rightBarButtonItem = UIBarButtonItem(systemItem: .close, primaryAction: UIAction { [weak nav] _ in
            nav?.dismiss(animated: true)
        })
        model.openMachine = { [weak nav] id in
            nav?.pushViewController(MachineViewController(app: app, deviceId: id), animated: true)
        }
        model.openScreen = { id in
            UIImpactFeedbackGenerator(style: .light).impactOccurred()
            ScreenShareCenter.shared.open(deviceId: id, model: app)
        }
        if let sheet = nav.sheetPresentationController {
            sheet.detents = [.medium(), .large()]
            sheet.prefersGrabberVisible = true
        }
        controller.present(nav, animated: true)
    }
}

/// One card's worth of a machine.
struct DeviceCard: Identifiable, Equatable {
    let id: String
    let name: String
    let symbol: String
    let online: Bool
    let meta: String
    let sessions: String?
    let version: String?
    let canShowScreen: Bool
}

@MainActor
final class DevicesModel: ObservableObject {
    @Published private(set) var cards: [DeviceCard] = []
    var openMachine: (String) -> Void = { _ in }
    var openScreen: (String) -> Void = { _ in }
    @Published var failure: String?
    private weak var app: AppModel?
    private var token: AnyObject?

    init(app: AppModel) {
        self.app = app
        token = app.observe { [weak self] in self?.reload() }
        reload()
    }

    /// Tombstones the device row; it returns if that device boots again.
    func remove(_ id: String) {
        guard let client = app?.client else { return }
        do {
            try client.removeDevice(deviceId: id)
            UINotificationFeedbackGenerator().notificationOccurred(.success)
            reload()
        } catch {
            failure = "Couldn\u{2019}t remove the device: \(error.localizedDescription)"
        }
    }

    private func reload() {
        guard let client = app?.client else { return cards = [] }
        let next = client.machines().map { row -> DeviceCard in
            let page = client.machinePage(deviceId: row.id)
            return DeviceCard(
                id: row.id,
                name: row.name,
                symbol: row.symbol,
                online: row.online,
                meta: page?.meta ?? "",
                sessions: page?.sessionsLabel ?? (row.sessionCount > 0 ? "\(row.sessionCount) sessions" : nil),
                version: page?.version,
                canShowScreen: row.online && page?.canShowScreen == true
            )
        }
        .sorted { $0.online && !$1.online }
        if next != cards { cards = next }
    }
}

private struct DevicesList: View {
    @ObservedObject var model: DevicesModel
    @State private var removing: DeviceCard?

    var body: some View {
        ScrollView {
            LazyVStack(spacing: 10) {
                if model.cards.isEmpty {
                    Text("No devices on this account yet.")
                        .font(Font(Fonts.ui(.sans, 14)))
                        .foregroundStyle(Color(Palette.secondary))
                        .padding(.top, 40)
                }
                let online = model.cards.filter(\.online)
                let offline = model.cards.filter { !$0.online }
                ForEach(online) { card($0) }
                if !offline.isEmpty {
                    HStack {
                        Text("Offline · \(offline.count)")
                            .font(Font(Fonts.ui(.sansSemibold, 13)))
                            .foregroundStyle(Color(Palette.secondary))
                        Spacer()
                    }
                    .padding(.top, online.isEmpty ? 0 : 10)
                    .padding(.horizontal, 4)
                    ForEach(offline) { card($0) }
                }
            }
            .padding(16)
        }
        .alert("Remove \(removing?.name ?? "device")?", isPresented: Binding(get: { removing != nil }, set: { if !$0 { removing = nil } })) {
            let target = removing
            Button("Cancel", role: .cancel) {}
            Button("Remove", role: .destructive) {
                if let id = target?.id { model.remove(id) }
            }
        } message: {
            Text(removing?.online == true
                ? "It leaves your device list now and comes back the next time Zeron starts on it. Its sessions and projects stay."
                : "It leaves your device list. If Zeron starts on it again, it comes back. Its sessions and projects stay.")
        }
        .alert("Remove failed", isPresented: Binding(get: { model.failure != nil }, set: { if !$0 { model.failure = nil } })) {
            Button("OK", role: .cancel) {}
        } message: {
            Text(model.failure ?? "")
        }
    }

    private func card(_ d: DeviceCard) -> some View {
        Button { model.openMachine(d.id) } label: {
            HStack(alignment: .center, spacing: 14) {
                ZStack(alignment: .bottomTrailing) {
                    Image(systemName: d.symbol)
                        .font(.system(size: 20, weight: .medium))
                        .foregroundStyle(Color(d.online ? Palette.text : Palette.tertiary))
                        .frame(width: 48, height: 48)
                        .background(Color(Palette.controlFill), in: RoundedRectangle(cornerRadius: 13, style: .continuous))
                    Circle()
                        .fill(Color(d.online ? Palette.success : Palette.tertiary))
                        .frame(width: 11, height: 11)
                        .overlay(Circle().stroke(Color(Palette.elevated), lineWidth: 2))
                        .offset(x: 3, y: 3)
                }
                VStack(alignment: .leading, spacing: 3) {
                    Text(d.name)
                        .font(Font(Fonts.ui(.sansSemibold, 16)))
                        .foregroundStyle(Color(Palette.text))
                        .lineLimit(1)
                    if !d.meta.isEmpty {
                        Text(d.meta)
                            .font(Font(Fonts.ui(.sans, 12.5)))
                            .foregroundStyle(Color(Palette.secondary))
                            .lineLimit(1)
                    }
                    // The meta line already says Online / Last seen.
                    let line = [d.sessions, d.version.map { "Zeron \($0)" }].compactMap { $0 }.joined(separator: " · ")
                    if !line.isEmpty {
                        Text(line)
                            .font(Font(Fonts.ui(.sans, 12)))
                            .foregroundStyle(Color(Palette.tertiary))
                            .lineLimit(1)
                    }
                }
                Spacer(minLength: 0)
                if d.canShowScreen {
                    Button { model.openScreen(d.id) } label: {
                        Label("Screen", systemImage: "display")
                            .font(Font(Fonts.ui(.sansMedium, 12.5)))
                            .labelStyle(.titleAndIcon)
                            .padding(.horizontal, 10)
                            .padding(.vertical, 6)
                            .background(Color(Palette.controlFill), in: Capsule())
                            .foregroundStyle(Color(Palette.text))
                    }
                    .buttonStyle(.plain)
                    .accessibilityIdentifier("device-screen-\(d.id)")
                }
                if !d.online {
                    Button { removing = d } label: {
                        Text("Remove")
                            .font(Font(Fonts.ui(.sansMedium, 12.5)))
                            .padding(.horizontal, 10)
                            .padding(.vertical, 6)
                            .background(Color(Palette.danger).opacity(0.12), in: Capsule())
                            .foregroundStyle(Color(Palette.danger))
                    }
                    .buttonStyle(.plain)
                    .accessibilityIdentifier("device-remove-\(d.id)")
                }
                Image(systemName: "chevron.right")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(Color(Palette.tertiary))
            }
            .padding(14)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Color(Palette.elevated), in: RoundedRectangle(cornerRadius: 18, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).stroke(Color(Palette.hairline), lineWidth: 0.5))
            .opacity(d.online ? 1 : 0.7)
            .contentShape(RoundedRectangle(cornerRadius: 18, style: .continuous))
        }
        .buttonStyle(.plain)
        .contextMenu {
            Button(role: .destructive) { removing = d } label: {
                Label("Remove Device", systemImage: "trash")
            }
        }
        .accessibilityIdentifier("device-\(d.id)")
    }
}

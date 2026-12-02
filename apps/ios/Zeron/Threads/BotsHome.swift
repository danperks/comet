// The Bots group on the Sessions page, beside Agents: one row per Grok Bot
// mirrored from the person's Cursor accounts (`WorkspaceSnapshot.bots`). A
// row opens the bot as a session (`open_session(bot.id)`); it can be deleted
// by swipe, and a new bot made from the group's header or its last row. The
// group shows when bots exist or a Cursor account is connected.

import UIKit

/// What a Bots row shows.
struct BotRowVM: Hashable {
    /// The bot's row id (`cursor-bot:<slot>:<sessionId>`), or `BotsHome.newRowId`.
    let id: String
    var name: String
    /// "Running", "Idle", or the new-bot row's prompt.
    var status: String
    var running: Bool
    /// Its Cursor account, named only when the person has several.
    var account: String?
    var isNewRow = false
}

@MainActor
enum BotsHome {
    static let sectionId = "bots"
    /// The "New Grok Bot" row closing the group.
    static let newRowId = "bot:new"

    static func section(_ app: AppModel) -> (id: String, header: String, rows: [BotRowVM])? {
        let accounts = app.cursor.accounts
        guard !app.bots.isEmpty || !accounts.isEmpty else { return nil }
        let several = accounts.count > 1 || Set(app.bots.map(\.accountSlot)).count > 1
        var rows = app.bots.map { bot in
            BotRowVM(
                id: bot.id,
                name: bot.name,
                status: bot.status == "running" ? "Running" : "Idle",
                running: bot.status == "running",
                account: several ? (bot.accountEmail ?? app.cursor.account(slot: bot.accountSlot)?.displayName) : nil
            )
        }
        if !accounts.isEmpty {
            rows.append(BotRowVM(id: newRowId, name: "New Grok Bot", status: "Create a bot on Cursor", running: false, account: nil, isNewRow: true))
        }
        return (sectionId, "Bots", rows)
    }

    /// Long-press actions for a bot row.
    static func menu(_ vm: BotRowVM, from controller: UIViewController, app: AppModel) -> UIMenu? {
        guard !vm.isNewRow, let bot = app.bots.first(where: { $0.id == vm.id }) else { return nil }
        return UIMenu(children: [
            UIAction(title: "Open", image: UIImage(systemName: "arrow.up.right")) { _ in CursorCloud.open(bot.id) },
            UIAction(title: "Delete…", image: UIImage(systemName: "trash"), attributes: .destructive) { [weak controller] _ in
                guard let controller else { return }
                confirmDelete(bot, from: controller, app: app)
            },
        ])
    }

    /// The group header's actions.
    static func headerMenu(from controller: UIViewController, app: AppModel) -> UIMenu {
        UIMenu(children: [
            UIAction(title: "New Grok Bot…", image: UIImage(systemName: "plus")) { [weak controller] _ in
                guard let controller else { return }
                promptNew(from: controller, app: app)
            },
            UIAction(title: "Cursor Cloud…", image: UIImage(systemName: "cloud")) { [weak controller] _ in
                guard let controller else { return }
                CursorCloud.presentSettings(app: app, from: controller)
            },
        ])
    }

    // MARK: Creating

    /// Ask which account (when there are several), then the bot's name and
    /// description; create it and open it.
    static func promptNew(from controller: UIViewController, app: AppModel) {
        CursorCloud.pickAccount(app: app, from: controller) { [weak controller] account in
            guard let controller else { return }
            promptDetails(account: account, from: controller, app: app)
        }
    }

    private static func promptDetails(account: CursorCloudAccountInfo, from controller: UIViewController, app: AppModel) {
        let alert = UIAlertController(title: "New Grok Bot", message: app.cursor.hasSeveralAccounts ? "On \(account.displayName)" : nil, preferredStyle: .alert)
        alert.addTextField {
            $0.placeholder = "Name"
            $0.autocapitalizationType = .words
            $0.accessibilityIdentifier = "bot-name"
        }
        alert.addTextField {
            $0.placeholder = "Description (optional)"
            $0.accessibilityIdentifier = "bot-description"
        }
        alert.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        alert.addAction(UIAlertAction(title: "Create", style: .default) { [weak controller, weak alert] _ in
            guard let controller else { return }
            let name = alert?.textFields?[0].text?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            let description = alert?.textFields?[1].text?.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !name.isEmpty else { return }
            create(name: name, description: description, slot: account.slotId, from: controller, app: app)
        })
        controller.present(alert, animated: true)
    }

    private static func create(name: String, description: String?, slot: String, from controller: UIViewController, app: AppModel) {
        Toast.show("Creating \(name)…", in: controller.view.window)
        Task { @MainActor [weak controller] in
            do {
                let created = try await app.createCursorBot(name: name, description: description?.isEmpty == true ? nil : description, slot: slot)
                UINotificationFeedbackGenerator().notificationOccurred(.success)
                guard app.bots.contains(where: { $0.id == created.bot.id }) else {
                    return Toast.show("\(name) was created. It will appear shortly.", in: controller?.view.window)
                }
                CursorCloud.open(created.bot.id)
            } catch {
                guard let controller else { return }
                CursorCloud.showError(error, title: "Couldn't create the bot", from: controller)
            }
        }
    }

    // MARK: Deleting

    static func confirmDelete(_ bot: BotRow, from controller: UIViewController, app: AppModel, done: ((Bool) -> Void)? = nil) {
        let alert = UIAlertController(title: "Delete \(bot.name)?", message: "It leaves this account's devices. Deleting it at Cursor too can't be undone.", preferredStyle: .alert)
        alert.addAction(UIAlertAction(title: "Cancel", style: .cancel) { _ in done?(false) })
        alert.addAction(UIAlertAction(title: "Remove from Zeron", style: .default) { [weak controller] _ in
            delete(bot, remote: false, from: controller, app: app, done: done)
        })
        alert.addAction(UIAlertAction(title: "Delete at Cursor Too", style: .destructive) { [weak controller] _ in
            delete(bot, remote: true, from: controller, app: app, done: done)
        })
        controller.present(alert, animated: true)
    }

    private static func delete(_ bot: BotRow, remote: Bool, from controller: UIViewController?, app: AppModel, done: ((Bool) -> Void)?) {
        Task { @MainActor [weak controller] in
            do {
                try await app.deleteCursorBot(bot, remote: remote)
                done?(true)
            } catch {
                done?(false)
                guard let controller else { return }
                CursorCloud.showError(error, title: "Couldn't delete the bot", from: controller)
            }
        }
    }
}

/// Two-line Bots row: tile, name, and its status (and account) under it.
///
///   [✦]  Triage bot
///        ● Running · dan@example.com
final class BotCell: UICollectionViewListCell {
    static var height: CGFloat { (62 * TypeScale.factor).rounded() }

    private var vm: BotRowVM?

    override init(frame: CGRect) {
        super.init(frame: frame)
        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (cell: BotCell, _) in
            if let vm = cell.vm { cell.configure(vm) }
        }
    }

    required init?(coder: NSCoder) { fatalError() }

    override func updateConfiguration(using state: UICellConfigurationState) {
        var bg = UIBackgroundConfiguration.listCell().updated(for: state)
        bg.backgroundColor = state.isHighlighted || state.isSelected ? Palette.controlFill : .clear
        bg.cornerRadius = 16
        bg.backgroundInsets = NSDirectionalEdgeInsets(top: 1, leading: 8, bottom: 1, trailing: 8)
        backgroundConfiguration = bg
    }

    override func preferredLayoutAttributesFitting(_ attrs: UICollectionViewLayoutAttributes) -> UICollectionViewLayoutAttributes {
        attrs.size.height = Self.height
        return attrs
    }

    func configure(_ vm: BotRowVM) {
        self.vm = vm
        var c = UIListContentConfiguration.subtitleCell()
        c.text = vm.name
        c.textProperties.font = Fonts.ui(vm.isNewRow ? .sansMedium : .sansSemibold, TypeScale.size(16.5))
        c.textProperties.color = vm.isNewRow ? Palette.accent : Palette.text
        c.textProperties.numberOfLines = 1
        c.secondaryText = [vm.status, vm.account].compactMap { $0 }.joined(separator: " · ")
        c.secondaryTextProperties.font = Fonts.ui(.sans, TypeScale.size(13.5))
        c.secondaryTextProperties.color = vm.running ? Palette.accent : Palette.secondary
        c.secondaryTextProperties.numberOfLines = 1
        c.image = UIImage(systemName: vm.isNewRow ? "plus.circle" : "sparkles", withConfiguration: UIImage.SymbolConfiguration(pointSize: 16, weight: .medium))
        c.imageProperties.tintColor = vm.isNewRow ? Palette.accent : Palette.secondary
        c.imageProperties.reservedLayoutSize = CGSize(width: (26 * TypeScale.factor).rounded(), height: (26 * TypeScale.factor).rounded())
        c.imageToTextPadding = 14
        c.directionalLayoutMargins = NSDirectionalEdgeInsets(top: 8, leading: 12, bottom: 8, trailing: 12)
        contentConfiguration = c
        if vm.running {
            let spinner = UIActivityIndicatorView(style: .medium)
            spinner.startAnimating()
            accessories = [.customView(configuration: .init(customView: spinner, placement: .trailing()))]
        } else {
            accessories = []
        }
        accessibilityLabel = vm.isNewRow ? vm.name : [vm.name, vm.status, vm.account].compactMap { $0 }.joined(separator: ", ")
        accessibilityIdentifier = vm.isNewRow ? "bot-new" : "bot-\(vm.id)"
    }
}

import UIKit

/// Cursor Cloud for this account: the Cursor accounts (API keys the edge
/// keeps, never read back) and what creating projects, agents and Grok Bots
/// there takes. The agents and bots themselves are ordinary rows of the
/// workspace (`AppModel.bots`, chats and projects carrying a provider), so
/// this holds only the accounts. Main-thread only.
@MainActor
final class CursorCloudStore {
    private(set) var accounts: [CursorCloudAccountInfo] = []
    /// How many keys the edge keeps for a person.
    private(set) var maxAccounts = 0
    private(set) var loading = false
    /// Why the accounts could not be read (an edge without Cursor Cloud, offline).
    private(set) var error: String?
    /// The accounts have been read at least once.
    private(set) var loaded = false

    private weak var app: AppModel?
    private var observers: [UUID: () -> Void] = [:]
    private var refreshTask: Task<Void, Never>?

    init(app: AppModel) {
        self.app = app
    }

    private var client: CoreClient? { app?.client }

    /// More than one Cursor account: rows say which one they belong to.
    var hasSeveralAccounts: Bool { accounts.count > 1 }

    func account(slot: String) -> CursorCloudAccountInfo? {
        accounts.first { $0.slotId == slot }
    }

    // MARK: Observation

    @discardableResult
    func observe(_ handler: @escaping () -> Void) -> AnyObject {
        let id = UUID()
        observers[id] = handler
        return Token { [weak self] in self?.observers[id] = nil }
    }

    private final class Token {
        let cancel: () -> Void
        init(cancel: @escaping () -> Void) { self.cancel = cancel }
        deinit { cancel() }
    }

    private func changed() {
        observers.values.forEach { $0() }
        app?.cursorCloudDidChange()
    }

    // MARK: Loading

    private var lastAttempt = Date.distantPast

    /// Read the accounts when none has been read (or the last failed), at most
    /// once a minute: the workspace calls this on every change.
    func refreshIfStale() {
        guard !loaded || error != nil, Date().timeIntervalSince(lastAttempt) > 60 else { return }
        refresh()
    }

    /// Re-read the accounts. A failure leaves the last read in place.
    func refresh() {
        guard let client, !(app?.isDemo ?? true), refreshTask == nil else { return }
        loading = true
        lastAttempt = Date()
        refreshTask = Task { [weak self] in
            defer {
                if self?.client === client {
                    self?.refreshTask = nil
                    self?.loading = false
                    self?.changed()
                }
            }
            do {
                let read = try await client.cursorCloudAccounts()
                guard self?.client === client else { return }
                self?.accounts = read.accounts
                self?.maxAccounts = Int(read.maxAccounts)
                self?.error = nil
                self?.loaded = true
            } catch {
                guard self?.client === client else { return }
                self?.error = CloudStore.message(error)
            }
        }
        changed()
    }

    /// Forget everything (sign-out).
    func reset() {
        refreshTask?.cancel()
        refreshTask = nil
        accounts = []
        maxAccounts = 0
        loading = false
        error = nil
        loaded = false
        lastAttempt = .distantPast
        changed()
    }

    // MARK: Accounts

    /// Add an account by API key. The key goes to the edge once, to be
    /// verified with Cursor and stored encrypted; it is never kept here.
    @discardableResult
    func addAccount(apiKey: String, label: String?) async throws -> CursorCloudAddedAccountInfo {
        guard let client else { throw CoreError.Closed }
        let added = try await client.cursorCloudAddAccount(apiKey: apiKey, label: label)
        refreshTask?.cancel()
        refreshTask = nil
        let read = try await client.cursorCloudAccounts()
        guard self.client === client else { return added }
        accounts = read.accounts
        maxAccounts = Int(read.maxAccounts)
        error = nil
        loaded = true
        changed()
        return added
    }

    func removeAccount(slot: String) async throws {
        guard let client else { throw CoreError.Closed }
        _ = try await client.cursorCloudRemoveAccount(slotId: slot)
        guard self.client === client else { return }
        accounts.removeAll { $0.slotId == slot }
        changed()
        refresh()
    }

    /// Re-read Cursor into the workspace: one account, or all of them.
    @discardableResult
    func sync(slot: String?, force: Bool = false) async throws -> [CursorCloudSyncResultInfo] {
        guard let client else { throw CoreError.Closed }
        let results = try await client.cursorCloudSync(slotId: slot, force: force)
        refresh()
        return results
    }

    func models(slot: String?) async throws -> [CursorCloudSlotModels] {
        guard let client else { throw CoreError.Closed }
        return try await client.cursorCloudModels(slotId: slot, refresh: false)
    }

    // MARK: Creating

    func createBot(name: String, description: String?, slot: String?) async throws -> CursorCloudCreatedBotInfo {
        guard let client else { throw CoreError.Closed }
        let created = try await client.cursorCloudCreateBot(input: CursorCloudCreateBotInput(slotId: slot, name: name, description: description))
        await settle(slot: created.bot.slotId, synced: created.synced) { $0.bots.contains { $0.id == created.bot.id } }
        return created
    }

    func deleteBot(_ bot: BotRow, remote: Bool = false) async throws {
        guard let client else { throw CoreError.Closed }
        _ = try await client.cursorCloudDeleteBot(slotId: bot.accountSlot, botId: bot.botSessionId, remote: remote)
        app?.workspaceDidChange()
    }

    func createProject(_ input: CursorCloudCreateProjectInput) async throws -> CursorCloudCreatedProjectInfo {
        guard let client else { throw CoreError.Closed }
        let created = try await client.cursorCloudCreateProject(input: input)
        if let chat = created.coordinatorChatId {
            await settle(slot: created.slotId, synced: created.synced) { $0.client?.sessionRow(chatId: chat) != nil }
        }
        return created
    }

    func createAgent(_ input: CursorCloudCreateAgentInput) async throws -> CursorCloudCreatedAgentInfo {
        guard let client else { throw CoreError.Closed }
        let created = try await client.cursorCloudCreateAgent(input: input)
        await settle(slot: created.slotId, synced: created.synced) { $0.client?.sessionRow(chatId: created.chatId) != nil }
        return created
    }

    /// The edge writes a new row into the registry and this phone hears of
    /// it a moment later; a session opens only once its row is here. Wait for
    /// that (nudging a sync when the edge could not push), for a few seconds.
    private func settle(slot: String, synced: Bool, arrived: (AppModel) -> Bool) async {
        guard let app else { return }
        var asked = synced
        for attempt in 0..<24 {
            if arrived(app) { return }
            if !asked, attempt >= 2 {
                asked = true
                _ = try? await client?.cursorCloudSync(slotId: slot, force: false)
            }
            try? await Task.sleep(nanoseconds: 250_000_000)
        }
    }
}

/// The named Cursor Cloud calls on the app model, over the store.
extension AppModel {
    @MainActor func loadCursorAccounts() { cursor.refresh() }

    @MainActor @discardableResult
    func addCursorAccount(apiKey: String, label: String?) async throws -> CursorCloudAddedAccountInfo {
        try await cursor.addAccount(apiKey: apiKey, label: label)
    }

    @MainActor func removeCursorAccount(slot: String) async throws {
        try await cursor.removeAccount(slot: slot)
    }

    @MainActor @discardableResult
    func syncCursorAccounts(slot: String? = nil) async throws -> [CursorCloudSyncResultInfo] {
        try await cursor.sync(slot: slot)
    }

    @MainActor
    func createCursorBot(name: String, description: String? = nil, slot: String? = nil) async throws -> CursorCloudCreatedBotInfo {
        try await cursor.createBot(name: name, description: description, slot: slot)
    }

    @MainActor func deleteCursorBot(_ bot: BotRow, remote: Bool = false) async throws {
        try await cursor.deleteBot(bot, remote: remote)
    }

    @MainActor
    func createCursorProject(name: String?, prompt: String?, repoUrl: String? = nil, slot: String? = nil) async throws -> CursorCloudCreatedProjectInfo {
        try await cursor.createProject(CursorCloudCreateProjectInput(slotId: slot, name: name, prompt: prompt, repoUrl: repoUrl, startingRef: nil, extraJson: nil))
    }

    @MainActor
    func createCursorAgent(name: String?, prompt: String?, repoUrl: String? = nil, modelId: String? = nil, slot: String? = nil) async throws -> CursorCloudCreatedAgentInfo {
        try await cursor.createAgent(CursorCloudCreateAgentInput(slotId: slot, name: name, prompt: prompt, modelId: modelId, repoUrl: repoUrl, startingRef: nil, extraJson: nil))
    }
}

/// What tells a Cursor Cloud session from any other, and the ways into one.
@MainActor
enum CursorCloud {
    /// A Cursor Cloud agent chat or a Grok Bot: no host to dial, so the
    /// host-only chrome (files, terminals, screen, worktrees) does not apply.
    static func isSession(_ chatId: String, row: SessionRow?) -> Bool {
        isCursorId(chatId) || row?.isCursorCloud == true
    }

    static func isBot(_ id: String) -> Bool { id.hasPrefix("cursor-bot:") }

    static func isCursorId(_ id: String) -> Bool {
        id.hasPrefix("cursor-agent:") || id.hasPrefix("cursor-bot:")
    }

    /// The agent's page on cursor.com, when the chat has one.
    static func url(_ row: SessionRow?) -> URL? {
        row?.cursorUrl.flatMap(URL.init(string:)).flatMap { $0.scheme == "https" ? $0 : nil }
    }

    /// Open a session over whatever is showing, through the shell on screen.
    static func open(_ chatId: String) {
        let window = UIApplication.shared.connectedScenes
            .compactMap { ($0 as? UIWindowScene)?.keyWindow }.first
        (window?.rootViewController as? AppRouter)?.openSession(chatId)
    }

    /// Settings → Cursor Cloud, in a sheet over whatever is showing.
    static func presentSettings(app: AppModel, from host: UIViewController) {
        let settings = CursorCloudSettingsViewController(app: app)
        settings.navigationItem.rightBarButtonItem = UIBarButtonItem(systemItem: .done, primaryAction: UIAction { [weak settings] _ in
            settings?.dismiss(animated: true)
        })
        (host.presentedViewController ?? host).present(UINavigationController(rootViewController: settings), animated: true)
    }

    /// Which Cursor account a new project, agent or bot goes on: the only
    /// one, else the person's pick. Nothing connected sends them to add a key.
    static func pickAccount(app: AppModel, from controller: UIViewController, then: @escaping (CursorCloudAccountInfo) -> Void) {
        let accounts = app.cursor.accounts
        guard !accounts.isEmpty else {
            let alert = UIAlertController(title: "Connect a Cursor account", message: "Add a Cursor API key first.", preferredStyle: .alert)
            alert.addAction(UIAlertAction(title: "Cancel", style: .cancel))
            alert.addAction(UIAlertAction(title: "Add API Key", style: .default) { [weak controller] _ in
                guard let controller else { return }
                presentSettings(app: app, from: controller)
            })
            controller.present(alert, animated: true)
            return
        }
        guard accounts.count > 1 else { return then(accounts[0]) }
        let sheet = UIAlertController(title: "Which Cursor account?", message: nil, preferredStyle: .actionSheet)
        for account in accounts {
            sheet.addAction(UIAlertAction(title: account.displayName, style: .default) { _ in then(account) })
        }
        sheet.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        sheet.popoverPresentationController?.sourceView = controller.view
        sheet.popoverPresentationController?.sourceRect = CGRect(x: controller.view.bounds.midX, y: controller.view.bounds.midY, width: 1, height: 1)
        controller.present(sheet, animated: true)
    }

    /// What a Cursor Cloud call failed with, for an alert.
    static func message(_ error: Error) -> String {
        CloudStore.message(error)
    }

    /// An alert of what failed.
    static func showError(_ error: Error, title: String, from host: UIViewController) {
        let alert = UIAlertController(title: title, message: message(error), preferredStyle: .alert)
        alert.addAction(UIAlertAction(title: "OK", style: .default))
        (host.presentedViewController ?? host).present(alert, animated: true)
    }
}

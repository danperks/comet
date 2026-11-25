// The session's Files browser: the overview's Files row opens the chat's
// workspace (on the chat's host) in a sheet that keeps its place between
// openings. "Add to chat" closes the sheet and drops `@file` mentions into
// the session's composer, as the desktop explorer does.

import UIKit

@MainActor
final class FileBrowserEntry {
    private static let entries = NSMapTable<UIViewController, FileBrowserEntry>(keyOptions: .weakMemory, valueOptions: .strongMemory)

    private weak var controller: UIViewController?
    private weak var app: AppModel?
    private weak var composer: ComposerBar?
    private let chatId: String
    private var nav: FilesNavigationController?
    /// The host the open browser talks to; another host gets a fresh one.
    private var deviceId: String?

    static func attach(_ controller: UIViewController, chatId: String, app: AppModel, composer: ComposerBar) {
        guard !app.isDemo else { return }
        let entry = FileBrowserEntry(controller, chatId: chatId, app: app, composer: composer)
        entries.setObject(entry, forKey: controller)
        ZeronSessionHooks.keep(entry, aliveWith: controller)
    }

    /// Opens this session's files. A sheet already up (the overview) steps
    /// aside first, so the browser can present from the session.
    static func opener(for controller: UIViewController) -> (() -> Void)? {
        guard let entry = entries.object(forKey: controller) else { return nil }
        return { [weak entry, weak controller] in
            guard let entry, let controller else { return }
            let present = { entry.open() }
            if controller.presentedViewController != nil {
                controller.dismiss(animated: true, completion: present)
            } else {
                present()
            }
        }
    }

    private init(_ controller: UIViewController, chatId: String, app: AppModel, composer: ComposerBar) {
        self.controller = controller
        self.app = app
        self.composer = composer
        self.chatId = chatId
    }

    private func header() -> FileBrowserViewController.Header {
        let row = app?.row(chatId)
        let cwd = row?.cwd
        let folder = cwd.map { ($0 as NSString).lastPathComponent }.flatMap { $0.isEmpty ? nil : $0 }
        let device = row?.deviceName ?? row.map { app?.deviceName($0.deviceId) ?? "" } ?? ""
        let place = [device, row?.branch].compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · ")
        return .init(title: row?.project?.name ?? folder ?? "Files",
                     subtitle: place,
                     rootPath: cwd.flatMap { $0.hasPrefix("/") ? $0 : nil })
    }

    func open() {
        guard let controller, let app else { return }
        let device = app.hostDeviceId(ofChat: chatId)
        if nav == nil || device != deviceId {
            let client = app.hostRelay(forChat: chatId).map { WorkspaceFilesClient(relay: $0, chatId: chatId) }
            let browser = FileBrowserViewController(client: client, header: header())
            browser.onAddToChat = { [weak self] refs in self?.addToChat(refs) }
            nav = FilesNavigationController(rootViewController: browser)
            deviceId = device
        } else {
            nav?.browser?.update(header: header())
        }
        guard let nav, nav.presentingViewController == nil else { return }
        nav.modalPresentationStyle = .pageSheet
        if let sheet = nav.sheetPresentationController {
            sheet.detents = [.medium(), .large()]
            sheet.selectedDetentIdentifier = .large
            sheet.prefersGrabberVisible = true
            sheet.prefersEdgeAttachedInCompactHeight = true
        }
        controller.view.endEditing(true)
        controller.present(nav, animated: true)
    }

    private func addToChat(_ refs: [WorkspaceFileRef]) {
        guard !refs.isEmpty else { return }
        let insert = { [weak self] in
            guard let composer = self?.composer else { return }
            composer.insertFileMentions(refs.map { FileMatch(path: $0.path, isDir: $0.isDirectory) })
            _ = composer.becomeFirstResponder()
        }
        if let nav, nav.presentingViewController != nil {
            nav.dismiss(animated: true, completion: insert)
        } else {
            insert()
        }
    }
}

/// Starts the browser's host streams while the sheet shows, stops them
/// once it's gone (a pushed preview keeps them running).
final class FilesNavigationController: UINavigationController {
    var browser: FileBrowserViewController? { viewControllers.first as? FileBrowserViewController }

    override func viewWillAppear(_ animated: Bool) {
        super.viewWillAppear(animated)
        browser?.resume()
    }

    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        if isBeingDismissed || presentingViewController == nil { browser?.suspend() }
    }
}

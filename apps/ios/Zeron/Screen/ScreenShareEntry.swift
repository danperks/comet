// Where a screen share starts and where its viewer is presented from.
//
// - The session's ⋯ menu offers the screen of the Mac hosting the chat:
//   the viewer, or Picture in Picture. Other hosts get no item (capture is
//   macOS-only). PiP still needs the video layer on screen, so the button
//   stays in the session view, unseen, while a share launches into it.
// - The viewer is presented full screen from the window's top controller by
//   the scene's presenter, so restoring from PiP works wherever the app has
//   navigated since. Signing out ends the share.

import SwiftUI
import UIKit

/// The share's viewer, presented and dismissed as the live share asks.
@MainActor
final class ScreenSharePresenter {
    static let shared = ScreenSharePresenter()

    private weak var app: AppModel?
    private weak var window: UIWindow?
    private weak var viewer: UIViewController?
    /// Sign-out swaps the root without telling observers; while a share
    /// lives (PiP included) this notices the account going away.
    private var signOutWatch: Timer?

    func attach(app: AppModel, window: UIWindow) {
        self.app = app
        self.window = window
        track()
    }

    /// Re-armed after every change of the live share or its viewer flag.
    private func track() {
        withObservationTracking {
            _ = ScreenShareCenter.shared.share?.viewerPresented
        } onChange: { [weak self] in
            Task { @MainActor in
                self?.sync()
                self?.track()
            }
        }
        sync()
    }

    private func sync() {
        let live = ScreenShareCenter.shared.share
        if live == nil {
            signOutWatch?.invalidate()
            signOutWatch = nil
        } else if signOutWatch == nil {
            signOutWatch = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in
                MainActor.assumeIsolated {
                    if self?.app?.isSignedIn != true { ScreenShareCenter.shared.endAll() }
                }
            }
        }
        let share = live.flatMap { $0.viewerPresented ? $0 : nil }
        if let share {
            if let viewer, (viewer as? ScreenViewerHost)?.session === share { return }
            if let viewer { viewer.dismiss(animated: false) }
            guard let top = window?.rootViewController?.topPresented else { return }
            let host = ScreenViewerHost(session: share)
            top.present(host, animated: true)
            viewer = host
        } else if let viewer {
            self.viewer = nil
            viewer.dismiss(animated: true)
        }
    }
}

/// The SwiftUI viewer in a full-screen cover. Its controls are its own dock
/// (`ScreenControlDock`) on every device, so there is no bar to manage.
final class ScreenViewerHost: UIHostingController<ScreenViewerView> {
    let session: ScreenShareSession

    init(session: ScreenShareSession) {
        self.session = session
        super.init(rootView: ScreenViewerView(session: session))
        modalPresentationStyle = .fullScreen
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError() }

    override var prefersStatusBarHidden: Bool { true }
    override var prefersHomeIndicatorAutoHidden: Bool { true }
    /// The viewer has no system bar, so opt out of iPhone Duo's trailing
    /// vertical bar and its safe-area inset when the phone is shut.
    @available(iOS 27.1, *)
    override var preferredVerticalBarBehavior: UIVerticalBarBehavior { .disabled }

    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        if isBeingDismissed || presentingViewController == nil, session.viewerPresented {
            session.viewerDismissed()
        }
    }
}

private extension UIViewController {
    var topPresented: UIViewController {
        var top = self
        while let next = top.presentedViewController, !next.isBeingDismissed { top = next }
        return top
    }
}

/// The session's screen share; lives as long as the session screen.
@MainActor
final class ScreenShareEntry {
    private weak var controller: UIViewController?
    private weak var app: AppModel?
    private let chatId: String
    private var token: AnyObject?
    private let button = ScreenShareButton()
    /// Standard item (no custom view) so iPhone Duo moves it into the vertical column.
    /// Tap runs the primary action; a long press shows `menu`.
    private lazy var barItem: UIBarButtonItem = Self.makeBarItem { [weak self] pip in
        self?.open(pictureInPicture: pip)
    }

    /// Standard item: tap is the primary action, long press is the menu.
    static func makeBarItem(open: @escaping (Bool) -> Void) -> UIBarButtonItem {
        let item = UIBarButtonItem(image: UIImage(systemName: "display"), primaryAction: UIAction { _ in
            open(false)
        })
        item.menu = UIMenu(children: [
            UIAction(title: "Picture in Picture", image: UIImage(systemName: "pip")) { _ in open(true) },
            UIAction(title: "Remote Desktop", image: UIImage(systemName: "display")) { _ in open(false) },
        ])
        item.accessibilityIdentifier = "session-remote-desktop"
        item.accessibilityLabel = "Remote Desktop"
        if #available(iOS 27.0, *) { item.visibilityPriority = .low }
        return item
    }
    private let key: ObjectIdentifier
    private var launchConstraints: [NSLayoutConstraint] = []
    /// Weak: the session controller owns the entry. The map only finds it for the menu.
    private final class Ref { weak var entry: ScreenShareEntry? }
    private static var live: [ObjectIdentifier: Ref] = [:]

    static func attach(_ controller: UIViewController, chatId: String, app: AppModel) {
        guard !app.isDemo else { return }
        live = live.filter { $0.value.entry != nil }
        let entry = ScreenShareEntry(controller, chatId: chatId, app: app)
        let ref = Ref()
        ref.entry = entry
        live[entry.key] = ref
        ZeronSessionHooks.keep(entry, aliveWith: controller)
    }

    /// Viewer and Picture in Picture, once the chat's Mac can share its screen.
    static func menuItems(_ controller: UIViewController, chatId: String, app: AppModel) -> [UIMenuElement] {
        live = live.filter { $0.value.entry != nil }
        guard let entry = live[ObjectIdentifier(controller)]?.entry, entry.hostDeviceId != nil else { return [] }
        return [
            UIAction(title: "Remote Desktop", image: UIImage(systemName: "display")) { _ in
                entry.open(pictureInPicture: false)
            },
            UIAction(title: "Picture in Picture", image: UIImage(systemName: "pip")) { _ in
                entry.open(pictureInPicture: true)
            },
        ]
    }

    /// The bar button, or nil until this chat's Mac can share its screen.
    static func barItem(_ controller: UIViewController) -> UIBarButtonItem? {
        live = live.filter { $0.value.entry != nil }
        guard let entry = live[ObjectIdentifier(controller)]?.entry, entry.hostDeviceId != nil else { return nil }
        return entry.barItem
    }

    private init(_ controller: UIViewController, chatId: String, app: AppModel) {
        self.controller = controller
        self.app = app
        self.chatId = chatId
        self.key = ObjectIdentifier(controller)
        // Off the bar: only a windowed host for the PiP source layer. No chrome, no slot.
        button.showsChrome = false
        button.isAccessibilityElement = false
        button.onOpen = { [weak self] pip in self?.open(pictureInPicture: pip) }
        button.onNeedsWindow = { [weak self] needs in
            if needs { self?.placeLaunchButton() } else { self?.removeLaunchButton() }
            self?.mirrorShareState()
        }
        // The chat's row (and so its host) may sync after the screen opens.
        token = app.observe { [weak self] in self?.refresh() }
        refresh()
    }

    private var hostDeviceId: String? {
        guard let app, let host = app.hostDeviceId(ofChat: chatId), app.canShowScreen(of: host) else { return nil }
        return host
    }

    private func refresh() {
        let host = hostDeviceId
        button.deviceId = host
        if let host {
            let name = app?.deviceName(host)
            button.accessibilityLabel = "Remote Desktop"
            button.accessibilityHint = name
            barItem.accessibilityLabel = "Remote Desktop"
            barItem.accessibilityHint = name
        }
        mirrorShareState()
        (controller as? SessionViewController)?.installSessionNavItemsFromChrome()
    }

    /// The custom button swapped its icon for the launching video. The standard
    /// item mirrors that with the PiP symbol and a dimmed tint while a share connects.
    private func mirrorShareState() {
        let launching = button.isShowingLaunchSurface
        barItem.image = UIImage(systemName: launching ? "pip" : "display")
        barItem.tintColor = launching ? Palette.text.withAlphaComponent(0.45) : nil
    }

    private func open(pictureInPicture: Bool) {
        guard let app, let host = hostDeviceId else { return }
        if pictureInPicture { placeLaunchButton() }
        ScreenShareCenter.shared.open(deviceId: host, model: app, pictureInPicture: pictureInPicture)
    }

    /// PiP starts from a layer that's in a window. The button holds that layer
    /// while a share connects, without taking a slot in the bar.
    private func placeLaunchButton() {
        guard let controller, button.superview == nil else { return }
        button.translatesAutoresizingMaskIntoConstraints = false
        button.isUserInteractionEnabled = false
        controller.view.addSubview(button)
        launchConstraints = [
            button.topAnchor.constraint(equalTo: controller.view.safeAreaLayoutGuide.topAnchor, constant: 4),
            button.trailingAnchor.constraint(equalTo: controller.view.safeAreaLayoutGuide.trailingAnchor, constant: -8),
        ]
        NSLayoutConstraint.activate(launchConstraints)
    }

    private func removeLaunchButton() {
        NSLayoutConstraint.deactivate(launchConstraints)
        launchConstraints = []
        button.removeFromSuperview()
    }
}

/// Tap opens the viewer; press and hold goes straight to PiP. While a share
/// connects into PiP, its video view sits in here — PiP only starts from a
/// layer that's on screen, and the window grows out of the button.
final class ScreenShareButton: UIView {
    /// False when this view is only the off-bar PiP layer host.
    var showsChrome = true { didSet { icon.isHidden = !showsChrome || launch != nil } }
    var onOpen: ((Bool) -> Void)?
    /// True while this button is the on-screen layer a PiP launch needs.
    var onNeedsWindow: ((Bool) -> Void)?
    var deviceId: String? { didSet { if deviceId != oldValue { sync() } } }
    private let icon = UIImageView(image: UIImage(systemName: "display", withConfiguration: UIImage.SymbolConfiguration(pointSize: 17)))
    private let spinner = UIActivityIndicatorView(style: .medium)
    private var launch: ScreenPiPLaunchSurface.LaunchHostView?

    override init(frame: CGRect) {
        super.init(frame: CGRect(x: 0, y: 0, width: 36, height: 36))
        icon.tintColor = Palette.text
        icon.contentMode = .center
        icon.frame = bounds
        icon.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        addSubview(icon)
        spinner.color = Palette.text
        spinner.hidesWhenStopped = true
        spinner.center = CGPoint(x: bounds.midX, y: bounds.midY)
        spinner.autoresizingMask = [.flexibleLeftMargin, .flexibleRightMargin, .flexibleTopMargin, .flexibleBottomMargin]
        addSubview(spinner)
        NSLayoutConstraint.activate([
            widthAnchor.constraint(equalToConstant: 36),
            heightAnchor.constraint(equalToConstant: 36),
        ])
        addGestureRecognizer(UITapGestureRecognizer(target: self, action: #selector(tapped)))
        let hold = UILongPressGestureRecognizer(target: self, action: #selector(held(_:)))
        hold.minimumPressDuration = 0.4
        addGestureRecognizer(hold)
        isAccessibilityElement = true
        accessibilityTraits = .button
        accessibilityCustomActions = [UIAccessibilityCustomAction(name: "Remote Desktop in Picture in Picture") { [weak self] _ in
            self?.onOpen?(true)
            return true
        }]
        track()
    }

    required init?(coder: NSCoder) { fatalError() }

    override func accessibilityActivate() -> Bool {
        onOpen?(false)
        return true
    }

    @objc private func tapped() { onOpen?(false) }

    @objc private func held(_ g: UILongPressGestureRecognizer) {
        switch g.state {
        case .began:
            alpha = 1
            UIImpactFeedbackGenerator(style: .medium).impactOccurred()
            onOpen?(true)
        default:
            break
        }
    }

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        super.touchesBegan(touches, with: event)
        alpha = 0.35
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
        super.touchesEnded(touches, with: event)
        alpha = 1
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
        super.touchesCancelled(touches, with: event)
        alpha = 1
    }

    private func track() {
        withObservationTracking {
            let share = ScreenShareCenter.shared.share
            _ = share?.launchingPiP
            _ = share?.streamStats
        } onChange: { [weak self] in
            Task { @MainActor in
                self?.sync()
                self?.track()
            }
        }
    }

    /// The launching share's video in place of the icon, with a spinner
    /// until frames arrive.
    private func sync() {
        let share = ScreenShareCenter.shared.share
        let launching = share.flatMap { $0.deviceId == deviceId && $0.launchingPiP ? $0 : nil }
        if let launching {
            if launch == nil {
                let host = ScreenPiPLaunchSurface.LaunchHostView(videoView: launching.videoView)
                host.frame = bounds.insetBy(dx: 2, dy: 6)
                host.layer.cornerRadius = 6
                insertSubview(host, belowSubview: spinner)
                launch = host
            }
            launch?.adopt()
            icon.isHidden = true
            if launching.streamStats == nil { spinner.startAnimating() } else { spinner.stopAnimating() }
        } else {
            launch?.release()
            launch?.removeFromSuperview()
            launch = nil
            icon.isHidden = false
            spinner.stopAnimating()
        }
        onNeedsWindow?(launching != nil)
    }

    var isShowingLaunchSurface: Bool { launch != nil }
}

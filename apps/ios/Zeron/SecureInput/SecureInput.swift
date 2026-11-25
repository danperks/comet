// The phone's trusted side of Zeron's `secure_input`: a masked field for a
// credential the agent asked for but must never see (crates/ui/src/
// secure_input.rs on the desktop, crates/proto/src/secure_input.rs).
//
// While a chat is open, the phone follows its host's `WatchSecureInput`
// (metadata only: label, prompt, env var, what the host will do) and presents
// the chat's oldest open request as a sheet. The value lives in the sheet's
// secure field until Submit, is cleared before the RPC goes out, and leaves
// the phone only as the `secret` of one `SubmitSecureInput` call to the host —
// never the command ledger, the docs, the registry, disk or a log. It transits
// the edge relay inside that call (TLS), like any relay RPC.

import UIKit

/// proto/src/secure_input.rs `SecureInputPrompt`: a request waiting on the
/// user, without the value.
struct SecureInputPrompt: Decodable, Hashable {
    var requestId: String
    var chatId: String
    var label: String
    var prompt: String
    var envVar: String
    /// Secret-free summary of exactly what the host will do with the value.
    var actions: String
    var requestedAtMs: Int64
}

enum SecureInput {
    static let watchMethod = "WatchSecureInput"
    static let submitMethod = "SubmitSecureInput"

    /// The open chat's request to present: the oldest, when an agent asked
    /// for more than one.
    static func prompt(for chatId: String, in prompts: [SecureInputPrompt]) -> SecureInputPrompt? {
        prompts.filter { $0.chatId == chatId }.min { $0.requestedAtMs < $1.requestedAtMs }
    }

    static func submitParams(_ prompt: SecureInputPrompt, secret: String) -> [String: Any] {
        ["chatId": prompt.chatId, "requestId": prompt.requestId, "secret": secret]
    }

    static func declineParams(_ prompt: SecureInputPrompt) -> [String: Any] {
        ["chatId": prompt.chatId, "requestId": prompt.requestId, "declined": true]
    }

    struct SubmitReply: Decodable {
        var accepted: Bool
    }
}

/// Follows the chat's host for requests and keeps the sheet in step with
/// them. Lives as long as the session screen.
@MainActor
final class SecureInputPresenter {
    private weak var controller: UIViewController?
    private weak var app: AppModel?
    private let chatId: String
    private var follow: HostFollow<[SecureInputPrompt]>?
    private var sessionToken: AnyObject?
    /// The request the host says is waiting (nil: none, or not known).
    private var pending: SecureInputPrompt?
    private weak var sheet: SecureInputViewController?

    static func attach(_ controller: UIViewController, chatId: String, app: AppModel) {
        guard !app.isDemo else { return }
        ZeronSessionHooks.keep(SecureInputPresenter(controller, chatId: chatId, app: app), aliveWith: controller)
    }

    private init(_ controller: UIViewController, chatId: String, app: AppModel) {
        self.controller = controller
        self.app = app
        self.chatId = chatId
        let follow = HostFollow<[SecureInputPrompt]>(
            method: SecureInput.watchMethod,
            relay: { [weak app] in app?.hostRelay(forChat: chatId) },
            onItem: { [weak self] prompts in self?.update(SecureInput.prompt(for: chatId, in: prompts)) },
            onGone: { [weak self] in self?.update(nil) }
        )
        self.follow = follow
        // A request that arrived while the screen was covered is shown once
        // it can be.
        sessionToken = app.observeSession(chatId) { [weak self] in self?.sync() }
        follow.start()
    }

    private func update(_ prompt: SecureInputPrompt?) {
        pending = prompt
        sync()
    }

    /// A request leaves the sheet by leaving `WatchSecureInput` (answered,
    /// declined, turn ended, timed out) — never by a swipe.
    private func sync() {
        if let sheet, sheet.prompt.requestId != pending?.requestId {
            sheet.dismiss(animated: true)
            self.sheet = nil
        }
        guard sheet == nil, let pending, let controller, controller.viewIfLoaded?.window != nil else { return }
        var top: UIViewController = controller
        while let presented = top.presentedViewController {
            if presented.isBeingDismissed { return }
            top = presented
        }
        let chatId = chatId
        let vc = SecureInputViewController(prompt: pending) { [weak app] in app?.hostRelay(forChat: chatId) }
        top.present(vc, animated: true)
        sheet = vc
    }
}

/// The masked field. Error text never includes the value: the host parses by
/// hand so no error can quote it back, and the relay's own errors carry none.
final class SecureInputViewController: UIViewController, UITextFieldDelegate {
    let prompt: SecureInputPrompt
    private let relay: () -> HostRelay?
    private let field = UITextField()
    private let errorLabel = UILabel()
    private let submitButton = UIButton(type: .system)
    private let declineButton = UIButton(type: .system)
    private var sending = false { didSet { refreshButtons() } }

    init(prompt: SecureInputPrompt, relay: @escaping () -> HostRelay?) {
        self.prompt = prompt
        self.relay = relay
        super.init(nibName: nil, bundle: nil)
        isModalInPresentation = true
        if let sheet = sheetPresentationController {
            sheet.detents = [.medium(), .large()]
            sheet.prefersGrabberVisible = false
        }
    }

    required init?(coder: NSCoder) { fatalError() }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = Palette.elevated

        let label = UILabel()
        label.text = prompt.label.uppercased()
        label.font = Fonts.ui(.sansMedium, 11)
        label.textColor = Palette.tertiary
        label.lineBreakMode = .byTruncatingTail
        let privacy = UILabel()
        let lock = NSTextAttachment(image: UIImage(systemName: "lock", withConfiguration: UIImage.SymbolConfiguration(pointSize: 10, weight: .medium))!.withTintColor(Palette.secondary))
        let privacyText = NSMutableAttributedString(attachment: lock)
        privacyText.append(NSAttributedString(string: " Private"))
        privacy.attributedText = privacyText
        privacy.font = Fonts.ui(.sansMedium, 11)
        privacy.textColor = Palette.secondary
        privacy.setContentCompressionResistancePriority(.required, for: .horizontal)
        let header = UIStackView(arrangedSubviews: [label, UIView(), privacy])
        header.axis = .horizontal
        header.spacing = 8

        let title = UILabel()
        title.text = prompt.prompt
        title.font = Fonts.ui(.sansMedium, 16)
        title.textColor = Palette.text
        title.numberOfLines = 0

        let detail = UILabel()
        detail.text = "Zeron will \(prompt.actions). The value goes straight to the host; the agent never sees it."
        detail.font = Fonts.ui(.sans, 13)
        detail.textColor = Palette.secondary
        detail.numberOfLines = 0

        field.isSecureTextEntry = true
        field.placeholder = prompt.envVar
        field.font = Fonts.ui(.mono, 15)
        field.textColor = Palette.text
        field.autocapitalizationType = .none
        field.autocorrectionType = .no
        field.spellCheckingType = .no
        field.smartDashesType = .no
        field.smartQuotesType = .no
        field.smartInsertDeleteType = .no
        field.returnKeyType = .send
        field.delegate = self
        field.backgroundColor = Palette.controlFill
        field.layer.cornerRadius = 12
        field.leftView = UIView(frame: CGRect(x: 0, y: 0, width: 12, height: 1))
        field.leftViewMode = .always
        field.accessibilityLabel = "Value for \(prompt.envVar)"
        field.addAction(UIAction { [weak self] _ in self?.refreshButtons() }, for: .editingChanged)
        field.heightAnchor.constraint(equalToConstant: 46).isActive = true

        errorLabel.font = Fonts.ui(.sans, 13)
        errorLabel.textColor = Palette.danger
        errorLabel.numberOfLines = 0
        errorLabel.isHidden = true

        var decline = UIButton.Configuration.gray()
        decline.title = "Decline"
        decline.cornerStyle = .capsule
        decline.baseForegroundColor = Palette.secondary
        declineButton.configuration = decline
        declineButton.addAction(UIAction { [weak self] _ in self?.decline() }, for: .touchUpInside)
        var submit = UIButton.Configuration.filled()
        submit.title = "Submit securely"
        submit.cornerStyle = .capsule
        submit.baseBackgroundColor = Palette.text
        submit.baseForegroundColor = Palette.background
        submitButton.configuration = submit
        submitButton.addAction(UIAction { [weak self] _ in self?.submit() }, for: .touchUpInside)
        let buttons = UIStackView(arrangedSubviews: [declineButton, UIView(), submitButton])
        buttons.axis = .horizontal
        buttons.spacing = 10

        let stack = UIStackView(arrangedSubviews: [header, title, detail, field, errorLabel, buttons])
        stack.axis = .vertical
        stack.spacing = 14
        stack.setCustomSpacing(18, after: detail)
        stack.setCustomSpacing(18, after: errorLabel)
        stack.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(stack)
        NSLayoutConstraint.activate([
            stack.topAnchor.constraint(equalTo: view.safeAreaLayoutGuide.topAnchor, constant: 22),
            stack.leadingAnchor.constraint(equalTo: view.layoutMarginsGuide.leadingAnchor, constant: 4),
            stack.trailingAnchor.constraint(equalTo: view.layoutMarginsGuide.trailingAnchor, constant: -4),
        ])
        refreshButtons()
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        field.becomeFirstResponder()
    }

    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        field.text = nil
    }

    func textFieldShouldReturn(_ textField: UITextField) -> Bool {
        submit()
        return false
    }

    private var secret: String { field.text ?? "" }

    private func refreshButtons() {
        submitButton.isEnabled = !secret.isEmpty && !sending
        declineButton.isEnabled = !sending
        submitButton.configuration?.title = sending ? "Sending…" : "Submit securely"
    }

    private func submit() {
        guard !secret.isEmpty, !sending else { return }
        let params = SecureInput.submitParams(prompt, secret: secret)
        field.text = nil
        send(params, failure: "Paste the value again.")
    }

    private func decline() {
        guard !sending else { return }
        field.text = nil
        send(SecureInput.declineParams(prompt), failure: "Try again.")
    }

    private func send(_ params: [String: Any], failure: String) {
        guard let relay = relay() else {
            show(error: "The host isn't reachable. \(failure)")
            return
        }
        sending = true
        show(error: nil)
        Task { @MainActor [weak self] in
            do {
                let reply: SecureInput.SubmitReply = try await relay.call(method: SecureInput.submitMethod, params: params)
                if !reply.accepted { self?.show(error: "This request is no longer waiting.") }
            } catch {
                self?.show(error: "\(error.localizedDescription). \(failure)")
            }
            self?.sending = false
        }
    }

    private func show(error: String?) {
        errorLabel.text = error
        errorLabel.isHidden = error == nil
    }
}

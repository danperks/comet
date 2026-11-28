// "Self-hosted server" on the sign-in screen: type the edge's address or
// scan the QR code from the desktop's Settings → Devices.

import UIKit

enum SelfHostSignIn {
    /// The secondary button under Sign In.
    static func button(presentingFrom host: UIViewController, app: AppModel) -> UIButton {
        var config = UIButton.Configuration.plain()
        config.title = "Self-hosted server"
        config.baseForegroundColor = Palette.secondary
        config.titleTextAttributesTransformer = UIConfigurationTextAttributesTransformer { a in
            var a = a
            a.font = Fonts.ui(.sans, 15)
            return a
        }
        let button = UIButton(configuration: config)
        button.accessibilityIdentifier = "self-hosted"
        button.addAction(UIAction { [weak host] _ in
            let sheet = UINavigationController(rootViewController: SelfHostSignInViewController(app: app))
            sheet.sheetPresentationController?.detents = [.medium(), .large()]
            host?.present(sheet, animated: true)
        }, for: .touchUpInside)
        return button
    }
}

final class SelfHostSignInViewController: UIViewController, UITextFieldDelegate {
    private let app: AppModel
    private let field = UITextField()
    private let status = UILabel()
    private let connect = UIButton(type: .system)
    private let scan = UIButton(type: .system)
    private var task: Task<Void, Never>?

    init(app: AppModel) {
        self.app = app
        super.init(nibName: nil, bundle: nil)
    }

    required init?(coder: NSCoder) { fatalError() }

    override func viewDidLoad() {
        super.viewDidLoad()
        title = "Self-hosted server"
        view.backgroundColor = Palette.background
        navigationItem.leftBarButtonItem = UIBarButtonItem(systemItem: .cancel, primaryAction: UIAction { [weak self] _ in
            self?.dismiss(animated: true)
        })

        let intro = UILabel()
        intro.text = "Scan the code in Zeron on your Mac (Settings → Devices), or enter the server's address."
        intro.font = Fonts.ui(.sans, 15)
        intro.textColor = Palette.secondary
        intro.numberOfLines = 0

        field.placeholder = "http://192.168.1.20:8787"
        field.text = SelfHost.lastEdge
        field.font = Fonts.ui(.sans, 17)
        field.borderStyle = .roundedRect
        field.keyboardType = .URL
        field.autocapitalizationType = .none
        field.autocorrectionType = .no
        field.returnKeyType = .go
        field.clearButtonMode = .whileEditing
        field.delegate = self
        field.accessibilityIdentifier = "self-hosted-url"

        var primary = UIButton.Configuration.filled()
        primary.title = "Connect"
        primary.baseBackgroundColor = Palette.text
        primary.baseForegroundColor = Palette.background
        primary.cornerStyle = .capsule
        primary.contentInsets = NSDirectionalEdgeInsets(top: 13, leading: 20, bottom: 13, trailing: 20)
        connect.configuration = primary
        connect.accessibilityIdentifier = "self-hosted-connect"
        connect.addAction(UIAction { [weak self] _ in self?.submit(self?.field.text ?? "") }, for: .touchUpInside)

        var secondary = UIButton.Configuration.tinted()
        secondary.title = "Scan QR Code"
        secondary.image = UIImage(systemName: "qrcode.viewfinder")
        secondary.imagePadding = 8
        secondary.cornerStyle = .capsule
        secondary.contentInsets = NSDirectionalEdgeInsets(top: 13, leading: 20, bottom: 13, trailing: 20)
        scan.configuration = secondary
        scan.addAction(UIAction { [weak self] _ in self?.startScan() }, for: .touchUpInside)

        status.font = Fonts.ui(.sans, 14)
        status.textColor = Palette.danger
        status.numberOfLines = 0

        let note = UILabel()
        note.text = "Anyone who can reach this server has full access to its workspace. Keep it on your own network or tailnet."
        note.font = Fonts.ui(.sans, 13)
        note.textColor = Palette.secondary
        note.numberOfLines = 0

        let stack = UIStackView(arrangedSubviews: [intro, scan, field, connect, status, note])
        stack.axis = .vertical
        stack.spacing = 14
        stack.setCustomSpacing(22, after: intro)
        stack.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(stack)
        NSLayoutConstraint.activate([
            stack.topAnchor.constraint(equalTo: view.safeAreaLayoutGuide.topAnchor, constant: 20),
            stack.leadingAnchor.constraint(equalTo: view.safeAreaLayoutGuide.leadingAnchor, constant: 24),
            stack.trailingAnchor.constraint(equalTo: view.safeAreaLayoutGuide.trailingAnchor, constant: -24),
        ])
    }

    func textFieldShouldReturn(_ textField: UITextField) -> Bool {
        submit(textField.text ?? "")
        return true
    }

    private func submit(_ raw: String) {
        guard task == nil else { return }
        view.endEditing(true)
        status.text = nil
        connect.configuration?.showsActivityIndicator = true
        task = Task { @MainActor [weak self] in
            guard let self else { return }
            do {
                try await self.app.signInSelfHost(raw)
                self.dismiss(animated: true)
            } catch {
                self.status.text = error.localizedDescription
            }
            self.connect.configuration?.showsActivityIndicator = false
            self.task = nil
        }
    }

    private func startScan() {
        QRScanner.present(from: self) { [weak self] code in
            guard let self else { return }
            self.field.text = SelfHost.normalize(code)?.absoluteString ?? code
            self.submit(code)
        } unavailable: { [weak self] reason in
            self?.status.text = reason
        }
    }
}

import Network
import UIKit
import WebKit

/// In-app `WKWebView` browser that tunnels traffic through a Zeron host's
/// loopback SOCKS5 proxy via iOS 17+ `WKWebsiteDataStore(forIdentifier:)` and
/// `ProxyConfiguration(socksv5Proxy:)`.
///
/// Each host device gets its own deterministic `WKWebsiteDataStore` so cookies
/// and sessions persist per host across opens without leaking between hosts or
/// Direct browsing.
final class ProxiedBrowserViewController: UIViewController {
    private let app: AppModel
    /// Retained directly so `deinit` can release the proxy lease synchronously
    /// even if the controller is torn down without `viewDidDisappear`.
    private nonisolated(unsafe) var proxyClient: CoreClient?
    private nonisolated(unsafe) var proxyRunning = false

    private var selectedDeviceId: String?
    private var proxyInfo: BrowserProxyInfo?
    private var pendingURL: URL?
    private var currentURL: URL?
    private var proxyStartTask: Task<Void, Never>?
    private var cookieSyncTask: Task<Void, Never>?
    /// `(deviceId, lowercased host)` keys already auto-synced from Ora in this session.
    private var syncedHosts: Set<String> = []
    private var appObserver: AnyObject?
    private var didAutoFocusURL = false

    private static let autoCookieSyncTimeoutNanoseconds: UInt64 = 3_000_000_000

    // MARK: Views

    private let topChrome = UIView()
    private let closeButton = UIButton(type: .system)
    private let urlContainer = UIView()
    private let urlField = UITextField()
    private let hostPill = UIButton(type: .system)
    private let progressView = UIProgressView(progressViewStyle: .bar)
    private let topHairline = UIView()

    private let errorBanner = UIView()
    private let errorIcon = UIImageView()
    private let errorLabel = UILabel()
    private let retryButton = UIButton(type: .system)
    private let dismissErrorButton = UIButton(type: .system)
    private var errorBannerHeightConstraint: NSLayoutConstraint?

    private let webContainer = UIView()
    private var webView: WKWebView?
    private var observations: [NSKeyValueObservation] = []

    private let emptyStateView = UIStackView()
    private let emptyIcon = UIImageView()
    private let emptyTitleLabel = UILabel()
    private let emptySubtitleLabel = UILabel()

    private let bottomBar = UIView()
    private let bottomHairline = UIView()
    private let backButton = UIButton(type: .system)
    private let forwardButton = UIButton(type: .system)
    private let reloadButton = UIButton(type: .system)
    private let shareButton = UIButton(type: .system)
    private let safariButton = UIButton(type: .system)

    // MARK: Lifecycle

    init(app: AppModel, url: URL? = nil, initialDeviceId: String? = nil) {
        self.app = app
        self.pendingURL = url
        self.currentURL = url
        if let initialDeviceId {
            self.selectedDeviceId = initialDeviceId
        } else {
            self.selectedDeviceId = app.browserProxyDevices.first?.id
        }
        super.init(nibName: nil, bundle: nil)
        modalPresentationStyle = .fullScreen
    }

    required init?(coder: NSCoder) { fatalError() }

    /// The browser manages its own top/bottom chrome with no system navigation
    /// bar, so opt out of iPhone Duo's trailing vertical bar gutter.
    @available(iOS 27.1, *)
    override var preferredVerticalBarBehavior: UIVerticalBarBehavior { .disabled }

    deinit {
        proxyStartTask?.cancel()
        cookieSyncTask?.cancel()
        if proxyRunning {
            proxyClient?.stopBrowserProxy()
            proxyRunning = false
        }
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = Palette.background
        buildChrome()
        buildErrorBanner()
        buildWebContainer()
        buildBottomBar()
        layoutHierarchy()

        if let pendingURL {
            urlField.text = pendingURL.absoluteString
        }
        updateHostPill()
        updateEmptyState()
        updateToolbarButtons()

        appObserver = app.observe { [weak self] in
            self?.updateHostPill()
            self?.updateEmptyState()
        }

        configureForSelectedHost(urlToLoad: pendingURL)
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        if pendingURL == nil, !didAutoFocusURL {
            didAutoFocusURL = true
            urlField.becomeFirstResponder()
        }
    }

    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        if isBeingDismissed || isMovingFromParent || navigationController?.isBeingDismissed == true {
            stopProxyIfNeeded()
        }
    }

    // MARK: UI Construction

    private func buildChrome() {
        topChrome.backgroundColor = Palette.elevated
        topChrome.translatesAutoresizingMaskIntoConstraints = false

        var closeConfig = UIButton.Configuration.plain()
        closeConfig.image = UIImage(systemName: "xmark", withConfiguration: UIImage.SymbolConfiguration(pointSize: 14, weight: .semibold))
        closeConfig.baseForegroundColor = Palette.secondary
        closeConfig.contentInsets = NSDirectionalEdgeInsets(top: 6, leading: 6, bottom: 6, trailing: 6)
        closeButton.configuration = closeConfig
        closeButton.accessibilityLabel = "Close"
        closeButton.accessibilityIdentifier = "browser-close"
        closeButton.translatesAutoresizingMaskIntoConstraints = false
        closeButton.addAction(UIAction { [weak self] _ in
            self?.stopProxyIfNeeded()
            self?.dismiss(animated: true)
        }, for: .touchUpInside)

        urlContainer.backgroundColor = Palette.controlFill
        urlContainer.layer.cornerRadius = 10
        urlContainer.layer.cornerCurve = .continuous
        urlContainer.translatesAutoresizingMaskIntoConstraints = false

        urlField.font = Fonts.ui(.sans, 14)
        urlField.textColor = Palette.text
        urlField.tintColor = Palette.accent
        urlField.placeholder = "localhost:3000 or URL"
        urlField.keyboardType = .URL
        urlField.autocapitalizationType = .none
        urlField.autocorrectionType = .no
        urlField.spellCheckingType = .no
        urlField.returnKeyType = .go
        urlField.clearButtonMode = .whileEditing
        urlField.enablesReturnKeyAutomatically = true
        urlField.delegate = self
        urlField.accessibilityIdentifier = "browser-url-field"
        urlField.translatesAutoresizingMaskIntoConstraints = false
        urlContainer.addSubview(urlField)

        hostPill.showsMenuAsPrimaryAction = true
        hostPill.changesSelectionAsPrimaryAction = false
        hostPill.menu = buildHostMenu()
        hostPill.accessibilityIdentifier = "browser-host-pill"
        hostPill.setContentHuggingPriority(.required, for: .horizontal)
        hostPill.setContentCompressionResistancePriority(.required, for: .horizontal)
        hostPill.translatesAutoresizingMaskIntoConstraints = false

        progressView.progressTintColor = Palette.accent
        progressView.trackTintColor = .clear
        progressView.isHidden = true
        progressView.translatesAutoresizingMaskIntoConstraints = false

        topHairline.backgroundColor = Palette.hairline
        topHairline.translatesAutoresizingMaskIntoConstraints = false

        topChrome.addSubview(closeButton)
        topChrome.addSubview(urlContainer)
        topChrome.addSubview(hostPill)
        topChrome.addSubview(topHairline)
        topChrome.addSubview(progressView)

        NSLayoutConstraint.activate([
            urlField.leadingAnchor.constraint(equalTo: urlContainer.leadingAnchor, constant: 10),
            urlField.trailingAnchor.constraint(equalTo: urlContainer.trailingAnchor, constant: -6),
            urlField.topAnchor.constraint(equalTo: urlContainer.topAnchor),
            urlField.bottomAnchor.constraint(equalTo: urlContainer.bottomAnchor),
        ])
    }

    private func buildErrorBanner() {
        errorBanner.backgroundColor = Palette.color(.dangerWash)
        errorBanner.isHidden = true
        errorBanner.clipsToBounds = true
        errorBanner.translatesAutoresizingMaskIntoConstraints = false

        errorIcon.image = UIImage(systemName: "exclamationmark.triangle.fill")
        errorIcon.tintColor = Palette.danger
        errorIcon.contentMode = .scaleAspectFit
        errorIcon.setContentHuggingPriority(.required, for: .horizontal)
        errorIcon.translatesAutoresizingMaskIntoConstraints = false

        errorLabel.font = Fonts.ui(.sans, 13)
        errorLabel.textColor = Palette.color(.dangerSoft)
        errorLabel.numberOfLines = 3
        errorLabel.translatesAutoresizingMaskIntoConstraints = false

        var retryConfig = UIButton.Configuration.plain()
        retryConfig.title = "Retry"
        retryConfig.baseForegroundColor = Palette.accent
        retryConfig.contentInsets = NSDirectionalEdgeInsets(top: 4, leading: 8, bottom: 4, trailing: 8)
        retryConfig.titleTextAttributesTransformer = UIConfigurationTextAttributesTransformer { attrs in
            var out = attrs
            out.font = Fonts.ui(.sansSemibold, 13)
            return out
        }
        retryButton.configuration = retryConfig
        retryButton.accessibilityIdentifier = "browser-error-retry"
        retryButton.setContentHuggingPriority(.required, for: .horizontal)
        retryButton.setContentCompressionResistancePriority(.required, for: .horizontal)
        retryButton.translatesAutoresizingMaskIntoConstraints = false
        retryButton.addAction(UIAction { [weak self] _ in
            self?.retryCurrentLoad()
        }, for: .touchUpInside)

        var dismissConfig = UIButton.Configuration.plain()
        dismissConfig.image = UIImage(systemName: "xmark", withConfiguration: UIImage.SymbolConfiguration(pointSize: 11, weight: .semibold))
        dismissConfig.baseForegroundColor = Palette.secondary
        dismissConfig.contentInsets = NSDirectionalEdgeInsets(top: 4, leading: 4, bottom: 4, trailing: 4)
        dismissErrorButton.configuration = dismissConfig
        dismissErrorButton.accessibilityLabel = "Dismiss error"
        dismissErrorButton.setContentHuggingPriority(.required, for: .horizontal)
        dismissErrorButton.translatesAutoresizingMaskIntoConstraints = false
        dismissErrorButton.addAction(UIAction { [weak self] _ in
            self?.hideErrorBanner()
        }, for: .touchUpInside)

        errorBanner.addSubview(errorIcon)
        errorBanner.addSubview(errorLabel)
        errorBanner.addSubview(retryButton)
        errorBanner.addSubview(dismissErrorButton)

        NSLayoutConstraint.activate([
            errorIcon.leadingAnchor.constraint(equalTo: errorBanner.safeAreaLayoutGuide.leadingAnchor, constant: 12),
            errorIcon.centerYAnchor.constraint(equalTo: errorBanner.centerYAnchor),
            errorIcon.widthAnchor.constraint(equalToConstant: 16),
            errorIcon.heightAnchor.constraint(equalToConstant: 16),

            errorLabel.leadingAnchor.constraint(equalTo: errorIcon.trailingAnchor, constant: 8),
            errorLabel.topAnchor.constraint(equalTo: errorBanner.topAnchor, constant: 10),
            errorLabel.bottomAnchor.constraint(equalTo: errorBanner.bottomAnchor, constant: -10),

            retryButton.leadingAnchor.constraint(equalTo: errorLabel.trailingAnchor, constant: 4),
            retryButton.centerYAnchor.constraint(equalTo: errorBanner.centerYAnchor),

            dismissErrorButton.leadingAnchor.constraint(equalTo: retryButton.trailingAnchor, constant: 2),
            dismissErrorButton.trailingAnchor.constraint(equalTo: errorBanner.safeAreaLayoutGuide.trailingAnchor, constant: -8),
            dismissErrorButton.centerYAnchor.constraint(equalTo: errorBanner.centerYAnchor),
        ])
    }

    private func buildWebContainer() {
        webContainer.backgroundColor = Palette.background
        webContainer.translatesAutoresizingMaskIntoConstraints = false

        emptyStateView.axis = .vertical
        emptyStateView.alignment = .center
        emptyStateView.spacing = 8
        emptyStateView.translatesAutoresizingMaskIntoConstraints = false

        emptyIcon.image = UIImage(systemName: "globe", withConfiguration: UIImage.SymbolConfiguration(pointSize: 32, weight: .light))
        emptyIcon.tintColor = Palette.tertiary

        emptyTitleLabel.font = Fonts.ui(.sansSemibold, 16)
        emptyTitleLabel.textColor = Palette.text
        emptyTitleLabel.textAlignment = .center

        emptySubtitleLabel.font = Fonts.ui(.sans, 14)
        emptySubtitleLabel.textColor = Palette.secondary
        emptySubtitleLabel.textAlignment = .center
        emptySubtitleLabel.numberOfLines = 0

        emptyStateView.addArrangedSubview(emptyIcon)
        emptyStateView.addArrangedSubview(emptyTitleLabel)
        emptyStateView.addArrangedSubview(emptySubtitleLabel)
        webContainer.addSubview(emptyStateView)

        NSLayoutConstraint.activate([
            emptyStateView.centerXAnchor.constraint(equalTo: webContainer.centerXAnchor),
            emptyStateView.centerYAnchor.constraint(equalTo: webContainer.centerYAnchor, constant: -40),
            emptyStateView.leadingAnchor.constraint(greaterThanOrEqualTo: webContainer.leadingAnchor, constant: 32),
            emptyStateView.trailingAnchor.constraint(lessThanOrEqualTo: webContainer.trailingAnchor, constant: -32),
        ])
    }

    private func buildBottomBar() {
        bottomBar.backgroundColor = Palette.elevated
        bottomBar.translatesAutoresizingMaskIntoConstraints = false

        bottomHairline.backgroundColor = Palette.hairline
        bottomHairline.translatesAutoresizingMaskIntoConstraints = false
        bottomBar.addSubview(bottomHairline)

        func configureToolButton(_ button: UIButton, symbol: String, label: String, id: String, action: @escaping () -> Void) {
            var config = UIButton.Configuration.plain()
            config.image = UIImage(systemName: symbol, withConfiguration: UIImage.SymbolConfiguration(pointSize: 17, weight: .regular))
            config.baseForegroundColor = Palette.text
            config.contentInsets = NSDirectionalEdgeInsets(top: 10, leading: 12, bottom: 10, trailing: 12)
            button.configuration = config
            button.accessibilityLabel = label
            button.accessibilityIdentifier = id
            button.translatesAutoresizingMaskIntoConstraints = false
            button.addAction(UIAction { _ in action() }, for: .touchUpInside)
        }

        configureToolButton(backButton, symbol: "chevron.backward", label: "Back", id: "browser-back") { [weak self] in
            self?.webView?.goBack()
        }
        configureToolButton(forwardButton, symbol: "chevron.forward", label: "Forward", id: "browser-forward") { [weak self] in
            self?.webView?.goForward()
        }
        configureToolButton(reloadButton, symbol: "arrow.clockwise", label: "Reload", id: "browser-reload") { [weak self] in
            guard let self else { return }
            if self.webView?.isLoading == true {
                self.webView?.stopLoading()
            } else {
                self.retryCurrentLoad()
            }
        }
        configureToolButton(shareButton, symbol: "square.and.arrow.up", label: "Share", id: "browser-share") { [weak self] in
            self?.shareCurrentURL()
        }
        configureToolButton(safariButton, symbol: "safari", label: "Open in Safari", id: "browser-open-safari") { [weak self] in
            guard let url = self?.activeURL() else { return }
            UIApplication.shared.open(url)
        }

        let stack = UIStackView(arrangedSubviews: [backButton, forwardButton, reloadButton, shareButton, safariButton])
        stack.axis = .horizontal
        stack.distribution = .equalSpacing
        stack.alignment = .center
        stack.translatesAutoresizingMaskIntoConstraints = false
        bottomBar.addSubview(stack)

        NSLayoutConstraint.activate([
            bottomHairline.topAnchor.constraint(equalTo: bottomBar.topAnchor),
            bottomHairline.leadingAnchor.constraint(equalTo: bottomBar.leadingAnchor),
            bottomHairline.trailingAnchor.constraint(equalTo: bottomBar.trailingAnchor),
            bottomHairline.heightAnchor.constraint(equalToConstant: 1 / max(1, traitCollection.displayScale)),

            stack.topAnchor.constraint(equalTo: bottomBar.topAnchor, constant: 2),
            stack.leadingAnchor.constraint(equalTo: bottomBar.safeAreaLayoutGuide.leadingAnchor, constant: 16),
            stack.trailingAnchor.constraint(equalTo: bottomBar.safeAreaLayoutGuide.trailingAnchor, constant: -16),
            stack.bottomAnchor.constraint(equalTo: bottomBar.safeAreaLayoutGuide.bottomAnchor, constant: -2),
            stack.heightAnchor.constraint(equalToConstant: 44),
        ])
    }

    private func layoutHierarchy() {
        view.addSubview(topChrome)
        view.addSubview(errorBanner)
        view.addSubview(webContainer)
        view.addSubview(bottomBar)

        let hairlineHeight = 1 / max(1, traitCollection.displayScale)
        let bannerZeroHeight = errorBanner.heightAnchor.constraint(equalToConstant: 0)
        errorBannerHeightConstraint = bannerZeroHeight

        NSLayoutConstraint.activate([
            topChrome.topAnchor.constraint(equalTo: view.topAnchor),
            topChrome.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            topChrome.trailingAnchor.constraint(equalTo: view.trailingAnchor),

            closeButton.leadingAnchor.constraint(equalTo: topChrome.safeAreaLayoutGuide.leadingAnchor, constant: 8),
            closeButton.topAnchor.constraint(equalTo: topChrome.safeAreaLayoutGuide.topAnchor, constant: 8),
            closeButton.widthAnchor.constraint(equalToConstant: 32),
            closeButton.heightAnchor.constraint(equalToConstant: 36),

            urlContainer.leadingAnchor.constraint(equalTo: closeButton.trailingAnchor, constant: 4),
            urlContainer.centerYAnchor.constraint(equalTo: closeButton.centerYAnchor),
            urlContainer.heightAnchor.constraint(equalToConstant: 36),

            hostPill.leadingAnchor.constraint(equalTo: urlContainer.trailingAnchor, constant: 8),
            hostPill.trailingAnchor.constraint(equalTo: topChrome.safeAreaLayoutGuide.trailingAnchor, constant: -10),
            hostPill.centerYAnchor.constraint(equalTo: closeButton.centerYAnchor),
            hostPill.heightAnchor.constraint(equalToConstant: 32),

            topHairline.topAnchor.constraint(equalTo: closeButton.bottomAnchor, constant: 8),
            topHairline.leadingAnchor.constraint(equalTo: topChrome.leadingAnchor),
            topHairline.trailingAnchor.constraint(equalTo: topChrome.trailingAnchor),
            topHairline.bottomAnchor.constraint(equalTo: topChrome.bottomAnchor),
            topHairline.heightAnchor.constraint(equalToConstant: hairlineHeight),

            progressView.leadingAnchor.constraint(equalTo: topChrome.leadingAnchor),
            progressView.trailingAnchor.constraint(equalTo: topChrome.trailingAnchor),
            progressView.bottomAnchor.constraint(equalTo: topChrome.bottomAnchor),
            progressView.heightAnchor.constraint(equalToConstant: 2),

            errorBanner.topAnchor.constraint(equalTo: topChrome.bottomAnchor),
            errorBanner.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            errorBanner.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            bannerZeroHeight,

            webContainer.topAnchor.constraint(equalTo: errorBanner.bottomAnchor),
            webContainer.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            webContainer.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            webContainer.bottomAnchor.constraint(equalTo: bottomBar.topAnchor),

            bottomBar.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            bottomBar.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            bottomBar.bottomAnchor.constraint(equalTo: view.bottomAnchor),
        ])
    }

    // MARK: Host Picker

    private func buildHostMenu() -> UIMenu {
        UIMenu(children: [
            UIDeferredMenuElement.uncached { [weak self] done in
                guard let self else { return done([]) }
                let devices = self.app.browserProxyDevices
                var sections: [UIMenuElement] = []

                if !devices.isEmpty {
                    let deviceActions = devices.map { device in
                        UIAction(
                            title: device.name,
                            image: UIImage(systemName: "laptopcomputer"),
                            state: self.selectedDeviceId == device.id ? .on : .off
                        ) { [weak self] _ in
                            self?.switchHost(to: device.id)
                        }
                    }
                    sections.append(UIMenu(title: "Zeron Hosts", options: .displayInline, children: deviceActions))
                }

                let direct = UIAction(
                    title: "Direct",
                    subtitle: "No proxy (this device's network)",
                    image: UIImage(systemName: "network"),
                    state: self.selectedDeviceId == nil ? .on : .off
                ) { [weak self] _ in
                    self?.switchHost(to: nil)
                }
                sections.append(UIMenu(options: .displayInline, children: [direct]))

                if let deviceId = self.selectedDeviceId,
                   let url = self.activeURL(),
                   ProxiedBrowserURL.isHTTP(url),
                   let host = url.host, !host.isEmpty {
                    let syncCookies = UIAction(
                        title: "Sync Cookies from Ora",
                        subtitle: host,
                        image: UIImage(systemName: "arrow.triangle.2.circlepath")
                    ) { [weak self] _ in
                        self?.syncCookiesFromOra(deviceId: deviceId, host: host)
                    }
                    sections.append(UIMenu(options: .displayInline, children: [syncCookies]))
                }

                done(sections)
            }
        ])
    }

    private func updateHostPill() {
        var config = UIButton.Configuration.filled()
        config.baseBackgroundColor = Palette.chip
        config.baseForegroundColor = Palette.text
        config.cornerStyle = .capsule
        config.contentInsets = NSDirectionalEdgeInsets(top: 5, leading: 9, bottom: 5, trailing: 8)
        config.imagePadding = 5

        let dotColor: UIColor
        let titleText: String
        if let deviceId = selectedDeviceId {
            let onlineDevice = app.browserProxyDevices.first(where: { $0.id == deviceId })
            let name = onlineDevice?.name ?? app.deviceName(deviceId)
            dotColor = onlineDevice != nil ? Palette.success : Palette.warning
            titleText = "via \(name)"
        } else {
            dotColor = Palette.tertiary
            titleText = "Direct"
        }

        let dotConfig = UIImage.SymbolConfiguration(pointSize: 7, weight: .bold)
        config.image = UIImage(systemName: "circle.fill", withConfiguration: dotConfig)?
            .withTintColor(dotColor, renderingMode: .alwaysOriginal)

        let truncatedTitle = titleText.count > 18 ? String(titleText.prefix(17)) + "…" : titleText
        var attributed = AttributedString(truncatedTitle)
        attributed.font = Fonts.ui(.sansMedium, 12)
        config.attributedTitle = attributed

        hostPill.configuration = config
        hostPill.accessibilityLabel = "Route: \(titleText)"
    }

    private func updateEmptyState() {
        let hasURL = activeURL() != nil
        emptyStateView.isHidden = hasURL
        webView?.isHidden = !hasURL
        guard !hasURL else { return }

        if let deviceId = selectedDeviceId {
            let name = app.browserProxyDevices.first(where: { $0.id == deviceId })?.name ?? app.deviceName(deviceId)
            emptyTitleLabel.text = "Browse via \(name)"
            emptySubtitleLabel.text = "Enter localhost:3000 or any internal URL reachable from \(name)."
        } else {
            emptyTitleLabel.text = "Direct Browser"
            emptySubtitleLabel.text = "Enter a URL to browse directly from this device."
        }
    }

    // MARK: Proxy & WKWebView Management

    private func switchHost(to newDeviceId: String?) {
        guard newDeviceId != selectedDeviceId else { return }
        let urlToReload = activeURL()
        selectedDeviceId = newDeviceId
        updateHostPill()
        updateEmptyState()
        hideErrorBanner()
        configureForSelectedHost(urlToLoad: urlToReload)
    }

    private func configureForSelectedHost(urlToLoad: URL?) {
        proxyStartTask?.cancel()
        proxyStartTask = nil
        cookieSyncTask?.cancel()
        cookieSyncTask = nil

        guard let deviceId = selectedDeviceId else {
            stopProxyIfNeeded()
            proxyInfo = nil
            rebuildWebView(deviceId: nil, proxyInfo: nil)
            if let urlToLoad {
                load(urlToLoad)
            }
            return
        }

        if let existingInfo = proxyInfo, proxyRunning {
            app.setBrowserProxyDevice(deviceId)
            rebuildWebView(deviceId: deviceId, proxyInfo: existingInfo)
            if let urlToLoad {
                load(urlToLoad)
            }
            return
        }

        proxyStartTask = Task { @MainActor [weak self] in
            guard let self else { return }
            do {
                let info = try await self.app.startBrowserProxy(deviceId: deviceId)
                guard !Task.isCancelled, self.selectedDeviceId == deviceId else { return }
                self.proxyClient = self.app.client
                self.proxyRunning = true
                self.proxyInfo = info
                self.rebuildWebView(deviceId: deviceId, proxyInfo: info)
                if let target = urlToLoad ?? self.pendingURL {
                    self.load(target)
                }
            } catch {
                guard !Task.isCancelled, self.selectedDeviceId == deviceId else { return }
                self.rebuildWebView(deviceId: deviceId, proxyInfo: nil)
                let hostName = self.app.deviceName(deviceId)
                self.showErrorBanner("Couldn't start proxy via \(hostName): \(error.localizedDescription)")
            }
        }
    }

    private func rebuildWebView(deviceId: String?, proxyInfo: BrowserProxyInfo?) {
        observations.removeAll()
        webView?.stopLoading()
        webView?.navigationDelegate = nil
        webView?.uiDelegate = nil
        webView?.removeFromSuperview()

        let storeId = ProxiedBrowserURL.dataStoreIdentifier(forDeviceId: deviceId)
        let dataStore = WKWebsiteDataStore(forIdentifier: storeId)
        if deviceId != nil, let info = proxyInfo, let port = NWEndpoint.Port(rawValue: info.port) {
            let proxy = ProxyConfiguration(socksv5Proxy: .hostPort(host: "127.0.0.1", port: port))
            proxy.applyCredential(username: info.username, password: info.password)
            dataStore.proxyConfigurations = [proxy]
        } else {
            dataStore.proxyConfigurations = []
        }

        let config = WKWebViewConfiguration()
        config.websiteDataStore = dataStore
        config.allowsInlineMediaPlayback = true

        let wv = WKWebView(frame: .zero, configuration: config)
        wv.navigationDelegate = self
        wv.uiDelegate = self
        wv.allowsBackForwardNavigationGestures = true
        wv.backgroundColor = Palette.background
        wv.isOpaque = false
        wv.translatesAutoresizingMaskIntoConstraints = false

        webContainer.insertSubview(wv, belowSubview: emptyStateView)
        NSLayoutConstraint.activate([
            wv.topAnchor.constraint(equalTo: webContainer.topAnchor),
            wv.leadingAnchor.constraint(equalTo: webContainer.leadingAnchor),
            wv.trailingAnchor.constraint(equalTo: webContainer.trailingAnchor),
            wv.bottomAnchor.constraint(equalTo: webContainer.bottomAnchor),
        ])

        webView = wv
        observeWebView(wv)
        updateEmptyState()
        updateToolbarButtons()
    }

    private func observeWebView(_ wv: WKWebView) {
        observations = [
            wv.observe(\.estimatedProgress, options: [.new]) { [weak self] view, _ in
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    let p = Float(view.estimatedProgress)
                    self.progressView.isHidden = !view.isLoading && p >= 1.0
                    self.progressView.setProgress(p, animated: true)
                }
            },
            wv.observe(\.isLoading, options: [.new]) { [weak self] view, _ in
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    if !view.isLoading {
                        self.progressView.isHidden = true
                        self.progressView.progress = 0
                    } else {
                        self.progressView.isHidden = false
                    }
                    self.updateToolbarButtons()
                }
            },
            wv.observe(\.canGoBack, options: [.new]) { [weak self] _, _ in
                Task { @MainActor [weak self] in self?.updateToolbarButtons() }
            },
            wv.observe(\.canGoForward, options: [.new]) { [weak self] _, _ in
                Task { @MainActor [weak self] in self?.updateToolbarButtons() }
            },
            wv.observe(\.url, options: [.new]) { [weak self] view, _ in
                Task { @MainActor [weak self] in
                    guard let self, let url = view.url else { return }
                    self.currentURL = url
                    if !self.urlField.isFirstResponder {
                        self.urlField.text = url.absoluteString
                    }
                    self.updateEmptyState()
                    self.updateToolbarButtons()
                }
            },
        ]
    }

    private func load(_ url: URL) {
        cookieSyncTask?.cancel()
        cookieSyncTask = nil

        pendingURL = url
        currentURL = url
        if !urlField.isFirstResponder {
            urlField.text = url.absoluteString
        }
        hideErrorBanner()
        updateEmptyState()
        updateToolbarButtons()

        guard let targetWebView = webView else { return }

        if let deviceId = selectedDeviceId,
           ProxiedBrowserURL.isHTTP(url),
           let host = url.host, !host.isEmpty {
            let key = ProxiedBrowserURL.cookieSyncKey(deviceId: deviceId, host: host)
            if !syncedHosts.contains(key) {
                syncedHosts.insert(key)
                cookieSyncTask = Task { @MainActor [weak self, weak targetWebView] in
                    guard let self, let targetWebView else { return }
                    let cookies = await self.fetchCookiesNonFatal(deviceId: deviceId, host: host)
                    guard !Task.isCancelled, self.selectedDeviceId == deviceId, self.webView === targetWebView else { return }
                    await self.injectCookies(cookies, into: targetWebView)
                    guard !Task.isCancelled, self.selectedDeviceId == deviceId, self.webView === targetWebView else { return }
                    targetWebView.load(URLRequest(url: url))
                }
                return
            }
        }

        targetWebView.load(URLRequest(url: url))
    }

    private func retryCurrentLoad() {
        hideErrorBanner()
        if selectedDeviceId != nil, !proxyRunning {
            configureForSelectedHost(urlToLoad: activeURL())
            return
        }
        if let webView, webView.url != nil {
            webView.reload()
        } else if let url = activeURL() {
            load(url)
        }
    }

    private func stopProxyIfNeeded() {
        proxyStartTask?.cancel()
        proxyStartTask = nil
        cookieSyncTask?.cancel()
        cookieSyncTask = nil
        guard proxyRunning else { return }
        proxyRunning = false
        (proxyClient ?? app.client)?.stopBrowserProxy()
    }

    // MARK: Ora Cookie Sync

    /// Fetch matching Ora cookies for `host` from `deviceId`, racing against a
    /// short timeout without waiting on UniFFI's non-cancellable future.
    /// Errors and timeouts resolve silently to `[]` so hosts without Ora
    /// (e.g. Linux) never block navigation or show an error banner.
    private func fetchCookiesNonFatal(deviceId: String, host: String) async -> [BrowserCookie] {
        let app = self.app
        final class ResumeOnce: @unchecked Sendable {
            private var continuation: CheckedContinuation<[BrowserCookie], Never>?
            private var resolved: [BrowserCookie]?
            private let lock = NSLock()

            func setContinuation(_ continuation: CheckedContinuation<[BrowserCookie], Never>) {
                lock.lock()
                if let resolved {
                    lock.unlock()
                    continuation.resume(returning: resolved)
                    return
                }
                self.continuation = continuation
                lock.unlock()
            }

            func resolve(with value: [BrowserCookie]) {
                lock.lock()
                guard resolved == nil else {
                    lock.unlock()
                    return
                }
                resolved = value
                let cont = continuation
                continuation = nil
                lock.unlock()
                cont?.resume(returning: value)
            }
        }

        let gate = ResumeOnce()
        let timeoutTask = Task {
            try? await Task.sleep(nanoseconds: Self.autoCookieSyncTimeoutNanoseconds)
            gate.resolve(with: [])
        }
        Task {
            let cookies = (try? await app.fetchBrowserCookies(deviceId: deviceId, host: host)) ?? []
            timeoutTask.cancel()
            gate.resolve(with: cookies)
        }
        return await withTaskCancellationHandler {
            await withCheckedContinuation { continuation in
                gate.setContinuation(continuation)
            }
        } onCancel: {
            timeoutTask.cancel()
            gate.resolve(with: [])
        }
    }

    @discardableResult
    private func injectCookies(_ cookies: [BrowserCookie], into webView: WKWebView) async -> Int {
        let httpCookies = cookies.compactMap { ProxiedBrowserURL.httpCookie(from: $0) }
        guard !httpCookies.isEmpty else { return 0 }
        let store = webView.configuration.websiteDataStore.httpCookieStore
        for cookie in httpCookies {
            await store.setCookie(cookie)
        }
        return httpCookies.count
    }

    private func syncCookiesFromOra(deviceId: String, host: String) {
        cookieSyncTask?.cancel()
        let key = ProxiedBrowserURL.cookieSyncKey(deviceId: deviceId, host: host)
        syncedHosts.remove(key)

        cookieSyncTask = Task { @MainActor [weak self] in
            guard let self else { return }
            do {
                let cookies = try await self.app.fetchBrowserCookies(deviceId: deviceId, host: host)
                guard !Task.isCancelled, self.selectedDeviceId == deviceId, let targetWebView = self.webView else { return }
                self.syncedHosts.insert(key)
                let injected = await self.injectCookies(cookies, into: targetWebView)
                guard !Task.isCancelled, self.selectedDeviceId == deviceId, self.webView === targetWebView else { return }
                if targetWebView.url != nil {
                    targetWebView.reload()
                } else if let url = self.activeURL() {
                    targetWebView.load(URLRequest(url: url))
                }
                let message: String
                if injected == 0 {
                    message = "No Ora cookies for \(host)"
                } else if injected == 1 {
                    message = "Synced 1 cookie from Ora"
                } else {
                    message = "Synced \(injected) cookies from Ora"
                }
                Toast.show(message, in: self.view.window, above: self.bottomBar)
            } catch {
                guard !Task.isCancelled, self.selectedDeviceId == deviceId else { return }
                Toast.show("Couldn't sync cookies from Ora", in: self.view.window, above: self.bottomBar)
            }
        }
    }

    // MARK: Error Banner & Toolbar Helpers

    private func showErrorBanner(_ message: String) {
        errorLabel.text = message
        errorBanner.isHidden = false
        errorBannerHeightConstraint?.isActive = false
        UIView.animate(withDuration: 0.2) {
            self.view.layoutIfNeeded()
        }
    }

    private func hideErrorBanner() {
        guard !errorBanner.isHidden else { return }
        errorBanner.isHidden = true
        errorBannerHeightConstraint?.isActive = true
        UIView.animate(withDuration: 0.2) {
            self.view.layoutIfNeeded()
        }
    }

    private func activeURL() -> URL? {
        webView?.url ?? currentURL ?? pendingURL
    }

    private func updateToolbarButtons() {
        let isLoading = webView?.isLoading == true
        let hasURL = activeURL() != nil
        backButton.isEnabled = webView?.canGoBack == true
        forwardButton.isEnabled = webView?.canGoForward == true
        reloadButton.isEnabled = hasURL || isLoading
        shareButton.isEnabled = hasURL
        safariButton.isEnabled = hasURL

        var config = reloadButton.configuration
        let symbol = isLoading ? "xmark" : "arrow.clockwise"
        config?.image = UIImage(systemName: symbol, withConfiguration: UIImage.SymbolConfiguration(pointSize: 17, weight: .regular))
        reloadButton.configuration = config
        reloadButton.accessibilityLabel = isLoading ? "Stop" : "Reload"
    }

    private func shareCurrentURL() {
        guard let url = activeURL() else { return }
        let activity = UIActivityViewController(activityItems: [url], applicationActivities: nil)
        activity.popoverPresentationController?.sourceView = shareButton
        activity.popoverPresentationController?.sourceRect = shareButton.bounds
        present(activity, animated: true)
    }
}

// MARK: - UITextFieldDelegate

extension ProxiedBrowserViewController: UITextFieldDelegate {
    func textFieldDidBeginEditing(_ textField: UITextField) {
        // Select all text on focus for quick replacement.
        DispatchQueue.main.async {
            textField.selectAll(nil)
        }
    }

    func textFieldShouldReturn(_ textField: UITextField) -> Bool {
        textField.resignFirstResponder()
        guard let raw = textField.text, let url = ProxiedBrowserURL.normalizeInput(raw) else {
            return true
        }
        if selectedDeviceId != nil, !proxyRunning {
            pendingURL = url
            currentURL = url
            configureForSelectedHost(urlToLoad: url)
        } else {
            load(url)
        }
        return true
    }
}

// MARK: - WKNavigationDelegate

extension ProxiedBrowserViewController: WKNavigationDelegate {
    func webView(
        _ webView: WKWebView,
        decidePolicyFor navigationAction: WKNavigationAction
    ) async -> WKNavigationActionPolicy {
        guard webView === self.webView,
              navigationAction.targetFrame?.isMainFrame == true,
              let deviceId = selectedDeviceId,
              let url = navigationAction.request.url,
              ProxiedBrowserURL.isHTTP(url),
              let host = url.host, !host.isEmpty
        else {
            return .allow
        }

        let key = ProxiedBrowserURL.cookieSyncKey(deviceId: deviceId, host: host)
        guard !syncedHosts.contains(key) else {
            return .allow
        }

        syncedHosts.insert(key)
        let cookies = await fetchCookiesNonFatal(deviceId: deviceId, host: host)
        guard self.webView === webView, self.selectedDeviceId == deviceId else {
            return .cancel
        }
        await injectCookies(cookies, into: webView)
        guard self.webView === webView, self.selectedDeviceId == deviceId else {
            return .cancel
        }
        return .allow
    }

    func webView(_ webView: WKWebView, didStartProvisionalNavigation navigation: WKNavigation!) {
        hideErrorBanner()
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        hideErrorBanner()
        updateToolbarButtons()
    }

    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
        handleNavigationError(error)
    }

    func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
        handleNavigationError(error)
    }

    private func handleNavigationError(_ error: Error) {
        let nsError = error as NSError
        // Ignore user-initiated cancellations, redirects, and WebKit frame load interruptions.
        if nsError.domain == NSURLErrorDomain && nsError.code == NSURLErrorCancelled { return }
        if nsError.domain == "WebKitErrorDomain" && nsError.code == 102 { return }

        let prefix: String
        if let deviceId = selectedDeviceId {
            let name = app.browserProxyDevices.first(where: { $0.id == deviceId })?.name ?? app.deviceName(deviceId)
            prefix = "Couldn't load via \(name)"
        } else {
            prefix = "Couldn't load page"
        }
        showErrorBanner("\(prefix): \(error.localizedDescription)")
        updateToolbarButtons()
    }
}

// MARK: - WKUIDelegate

extension ProxiedBrowserViewController: WKUIDelegate {
    func webView(
        _ webView: WKWebView,
        createWebViewWith configuration: WKWebViewConfiguration,
        for navigationAction: WKNavigationAction,
        windowFeatures: WKWindowFeatures
    ) -> WKWebView? {
        if navigationAction.targetFrame == nil {
            webView.load(navigationAction.request)
        }
        return nil
    }
}

// MARK: - AppModel Proxy Helpers

extension AppModel {
    /// Online non-cloud execution devices eligible for proxied browsing.
    var browserProxyDevices: [DeviceView] {
        (client?.executionDevices() ?? []).filter { $0.online && !$0.id.hasPrefix("cloud-") }
    }

    /// The chat's online non-cloud host `(id, name)` if available for proxied browsing.
    func onlineProxyHost(forChatId chatId: String) -> (id: String, name: String)? {
        guard let row = row(chatId), !row.isCloud else { return nil }
        guard let device = browserProxyDevices.first(where: { $0.id == row.deviceId }) else { return nil }
        return (id: device.id, name: device.name)
    }

    func startBrowserProxy(deviceId: String) async throws -> BrowserProxyInfo {
        guard let client else {
            throw NSError(domain: "ZeronBrowserProxy", code: 1, userInfo: [NSLocalizedDescriptionKey: "Not signed in"])
        }
        return try await client.startBrowserProxy(deviceId: deviceId)
    }

    func setBrowserProxyDevice(_ deviceId: String) {
        client?.setBrowserProxyDevice(deviceId: deviceId)
    }

    func stopBrowserProxy() {
        client?.stopBrowserProxy()
    }

    func fetchBrowserCookies(deviceId: String, host: String) async throws -> [BrowserCookie] {
        guard let client else {
            throw NSError(domain: "ZeronBrowserProxy", code: 1, userInfo: [NSLocalizedDescriptionKey: "Not signed in"])
        }
        return try await client.fetchBrowserCookies(deviceId: deviceId, host: host)
    }
}

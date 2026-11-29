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
    private let scopeKey: String?
    private let sessionStore: ProxiedBrowserSessionStore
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
    private var faviconTask: Task<Void, Never>?
    /// `(deviceId, lowercased host)` keys already auto-synced from Ora in this session.
    private var syncedHosts: Set<String> = []
    /// Cached favicons keyed by `"<deviceId or direct>|<lowercased host>"`.
    private var faviconCache: [String: UIImage] = [:]
    private var appObserver: AnyObject?
    private var didAutoFocusURL = false

    private var scrollChrome = ProxiedBrowserScrollChrome()
    private var isChromeCollapsed = false
    private var lastAppliedTopLayout: ProxiedBrowserTopLayout?

    private static let autoCookieSyncTimeoutNanoseconds: UInt64 = 3_000_000_000
    private static let topBarHeight: CGFloat = 44
    private static let collapsedPillHeight: CGFloat = 34
    private static let bottomBarHeight: CGFloat = 44
    private static let bottomBarMargin: CGFloat = 8

    // MARK: Views

    private let topChrome = Glass.surface()
    private let closeButton = UIButton(type: .system)
    private let urlContainer = UIView()
    private let urlField = UITextField()
    private let hostPill = UIButton(type: .system)
    private let collapseButton = UIButton(type: .system)
    private let progressView = UIProgressView(progressViewStyle: .bar)

    private var topChromeTopConstraint: NSLayoutConstraint?
    private var topChromeLeadingConstraint: NSLayoutConstraint?
    private var topChromeTrailingConstraint: NSLayoutConstraint?

    private let collapsedPill = UIControl()
    private let collapsedPillGlass = Glass.surface(interactive: true)
    private let collapsedStatusDot = UIView()
    private let collapsedFaviconView = UIImageView()
    private let collapsedTitleLabel = UILabel()
    private let collapsedSeparatorLabel = UILabel()
    private let collapsedDomainLabel = UILabel()
    private var collapsedPillTopConstraint: NSLayoutConstraint?
    private var collapsedPillMaxWidthConstraint: NSLayoutConstraint?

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

    private let bottomBar = Glass.surface()
    private let backButton = UIButton(type: .system)
    private let forwardButton = UIButton(type: .system)
    private let reloadButton = UIButton(type: .system)
    private let shareButton = UIButton(type: .system)
    private let safariButton = UIButton(type: .system)

    // MARK: Lifecycle

    init(
        app: AppModel,
        url: URL? = nil,
        initialDeviceId: String? = nil,
        scopeKey: String? = nil,
        sessionStore: ProxiedBrowserSessionStore = ProxiedBrowserSessionStore()
    ) {
        self.app = app
        self.scopeKey = scopeKey
        self.sessionStore = sessionStore
        let launch = sessionStore.resolveLaunchState(
            explicitURL: url,
            explicitDeviceId: initialDeviceId,
            defaultDeviceId: app.browserProxyDevices.first?.id,
            scopeKey: scopeKey
        )
        self.pendingURL = launch.url
        self.currentURL = launch.url
        self.selectedDeviceId = launch.deviceId
        super.init(nibName: nil, bundle: nil)
        modalPresentationStyle = .fullScreen
        if let explicitURL = url, ProxiedBrowserURL.isHTTP(explicitURL) {
            sessionStore.save(
                ProxiedBrowserSession(url: explicitURL.absoluteString, deviceId: launch.deviceId),
                scopeKey: scopeKey
            )
        }
    }

    required init?(coder: NSCoder) { fatalError() }

    /// The browser manages its own top/bottom chrome with no system navigation
    /// bar, so opt out of iPhone Duo's trailing vertical bar gutter.
    @available(iOS 27.1, *)
    override var preferredVerticalBarBehavior: UIVerticalBarBehavior { .disabled }

    deinit {
        proxyStartTask?.cancel()
        cookieSyncTask?.cancel()
        faviconTask?.cancel()
        if proxyRunning {
            proxyClient?.stopBrowserProxy()
            proxyRunning = false
        }
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = Palette.background
        buildChrome()
        buildCollapsedPill()
        buildErrorBanner()
        buildWebContainer()
        buildBottomBar()
        layoutHierarchy()

        registerForTraitChanges([UITraitHorizontalSizeClass.self]) { (self: Self, _) in
            self.updateTopChromeLayout()
        }

        if let pendingURL {
            urlField.text = pendingURL.absoluteString
        }
        updateHostPill()
        updateCollapsedPillContent()
        updateEmptyState()
        updateToolbarButtons()

        appObserver = app.observe { [weak self] in
            self?.updateHostPill()
            self?.updateEmptyState()
        }

        configureForSelectedHost(urlToLoad: pendingURL)
    }

    override func viewSafeAreaInsetsDidChange() {
        super.viewSafeAreaInsetsDidChange()
        updateTopChromeLayout()
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        updateTopChromeLayout()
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
        topChrome.translatesAutoresizingMaskIntoConstraints = false

        var closeConfig = UIButton.Configuration.plain()
        closeConfig.image = UIImage(systemName: "xmark", withConfiguration: UIImage.SymbolConfiguration(pointSize: 13, weight: .semibold))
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

        urlContainer.backgroundColor = .clear
        urlContainer.translatesAutoresizingMaskIntoConstraints = false

        urlField.font = Fonts.ui(.sans, 14)
        urlField.textColor = Palette.text
        urlField.tintColor = Palette.accent
        urlField.backgroundColor = .clear
        urlField.placeholder = "Search or enter URL"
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

        var collapseConfig = UIButton.Configuration.plain()
        collapseConfig.image = UIImage(systemName: "chevron.up", withConfiguration: UIImage.SymbolConfiguration(pointSize: 13, weight: .semibold))
        collapseConfig.baseForegroundColor = Palette.secondary
        collapseConfig.contentInsets = NSDirectionalEdgeInsets(top: 6, leading: 6, bottom: 6, trailing: 6)
        collapseButton.configuration = collapseConfig
        collapseButton.accessibilityLabel = "Collapse address bar"
        collapseButton.accessibilityIdentifier = "browser-collapse-bar"
        collapseButton.translatesAutoresizingMaskIntoConstraints = false
        collapseButton.addAction(UIAction { [weak self] _ in
            self?.urlField.resignFirstResponder()
            self?.setChromeCollapsed(true, animated: true)
        }, for: .touchUpInside)

        progressView.progressTintColor = Palette.accent
        progressView.trackTintColor = .clear
        progressView.isHidden = true
        progressView.translatesAutoresizingMaskIntoConstraints = false

        topChrome.contentView.addSubview(closeButton)
        topChrome.contentView.addSubview(urlContainer)
        topChrome.contentView.addSubview(hostPill)
        topChrome.contentView.addSubview(collapseButton)
        topChrome.contentView.addSubview(progressView)

        NSLayoutConstraint.activate([
            urlField.leadingAnchor.constraint(equalTo: urlContainer.leadingAnchor, constant: 6),
            urlField.trailingAnchor.constraint(equalTo: urlContainer.trailingAnchor, constant: -6),
            urlField.topAnchor.constraint(equalTo: urlContainer.topAnchor),
            urlField.bottomAnchor.constraint(equalTo: urlContainer.bottomAnchor),

            closeButton.leadingAnchor.constraint(equalTo: topChrome.contentView.leadingAnchor, constant: 6),
            closeButton.centerYAnchor.constraint(equalTo: topChrome.contentView.centerYAnchor),
            closeButton.widthAnchor.constraint(equalToConstant: 32),
            closeButton.heightAnchor.constraint(equalToConstant: 32),

            urlContainer.leadingAnchor.constraint(equalTo: closeButton.trailingAnchor, constant: 4),
            urlContainer.centerYAnchor.constraint(equalTo: topChrome.contentView.centerYAnchor),
            urlContainer.heightAnchor.constraint(equalToConstant: 32),

            hostPill.leadingAnchor.constraint(equalTo: urlContainer.trailingAnchor, constant: 6),
            hostPill.centerYAnchor.constraint(equalTo: topChrome.contentView.centerYAnchor),
            hostPill.heightAnchor.constraint(equalToConstant: 30),

            collapseButton.leadingAnchor.constraint(equalTo: hostPill.trailingAnchor, constant: 4),
            collapseButton.trailingAnchor.constraint(equalTo: topChrome.contentView.trailingAnchor, constant: -6),
            collapseButton.centerYAnchor.constraint(equalTo: topChrome.contentView.centerYAnchor),
            collapseButton.widthAnchor.constraint(equalToConstant: 32),
            collapseButton.heightAnchor.constraint(equalToConstant: 32),

            progressView.leadingAnchor.constraint(equalTo: topChrome.contentView.leadingAnchor, constant: 22),
            progressView.trailingAnchor.constraint(equalTo: topChrome.contentView.trailingAnchor, constant: -22),
            progressView.bottomAnchor.constraint(equalTo: topChrome.contentView.bottomAnchor),
            progressView.heightAnchor.constraint(equalToConstant: 2),
        ])
    }

    private func buildCollapsedPill() {
        collapsedPill.translatesAutoresizingMaskIntoConstraints = false
        collapsedPill.alpha = 0
        collapsedPill.isUserInteractionEnabled = false
        collapsedPill.isAccessibilityElement = true
        collapsedPill.accessibilityTraits = .button
        collapsedPill.accessibilityIdentifier = "browser-collapsed-pill"
        collapsedPill.addAction(UIAction { [weak self] _ in
            self?.setChromeCollapsed(false, animated: true)
        }, for: .touchUpInside)

        collapsedPillGlass.isUserInteractionEnabled = false
        collapsedPillGlass.translatesAutoresizingMaskIntoConstraints = false
        collapsedPill.addSubview(collapsedPillGlass)

        collapsedStatusDot.layer.cornerRadius = 3
        collapsedStatusDot.clipsToBounds = true
        collapsedStatusDot.translatesAutoresizingMaskIntoConstraints = false

        collapsedFaviconView.contentMode = .scaleAspectFit
        collapsedFaviconView.layer.cornerRadius = 3
        collapsedFaviconView.clipsToBounds = true
        collapsedFaviconView.tintColor = Palette.secondary
        collapsedFaviconView.image = Self.defaultFaviconImage()
        collapsedFaviconView.translatesAutoresizingMaskIntoConstraints = false

        collapsedTitleLabel.font = Fonts.ui(.sansSemibold, 12)
        collapsedTitleLabel.textColor = Palette.text
        collapsedTitleLabel.lineBreakMode = .byTruncatingTail
        collapsedTitleLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)

        collapsedSeparatorLabel.text = "·"
        collapsedSeparatorLabel.font = Fonts.ui(.sans, 12)
        collapsedSeparatorLabel.textColor = Palette.tertiary
        collapsedSeparatorLabel.setContentHuggingPriority(.required, for: .horizontal)
        collapsedSeparatorLabel.setContentCompressionResistancePriority(.required, for: .horizontal)

        collapsedDomainLabel.font = Fonts.ui(.sans, 12)
        collapsedDomainLabel.textColor = Palette.secondary
        collapsedDomainLabel.lineBreakMode = .byTruncatingTail
        collapsedDomainLabel.setContentHuggingPriority(.defaultHigh, for: .horizontal)
        collapsedDomainLabel.setContentCompressionResistancePriority(.defaultHigh, for: .horizontal)

        let stack = UIStackView(arrangedSubviews: [
            collapsedStatusDot,
            collapsedFaviconView,
            collapsedTitleLabel,
            collapsedSeparatorLabel,
            collapsedDomainLabel,
        ])
        stack.axis = .horizontal
        stack.alignment = .center
        stack.spacing = 5
        stack.isUserInteractionEnabled = false
        stack.translatesAutoresizingMaskIntoConstraints = false
        collapsedPillGlass.contentView.addSubview(stack)

        NSLayoutConstraint.activate([
            collapsedPillGlass.topAnchor.constraint(equalTo: collapsedPill.topAnchor),
            collapsedPillGlass.bottomAnchor.constraint(equalTo: collapsedPill.bottomAnchor),
            collapsedPillGlass.leadingAnchor.constraint(equalTo: collapsedPill.leadingAnchor),
            collapsedPillGlass.trailingAnchor.constraint(equalTo: collapsedPill.trailingAnchor),

            collapsedStatusDot.widthAnchor.constraint(equalToConstant: 6),
            collapsedStatusDot.heightAnchor.constraint(equalToConstant: 6),

            collapsedFaviconView.widthAnchor.constraint(equalToConstant: 14),
            collapsedFaviconView.heightAnchor.constraint(equalToConstant: 14),

            stack.leadingAnchor.constraint(equalTo: collapsedPillGlass.contentView.leadingAnchor, constant: 12),
            stack.trailingAnchor.constraint(equalTo: collapsedPillGlass.contentView.trailingAnchor, constant: -12),
            stack.centerYAnchor.constraint(equalTo: collapsedPillGlass.contentView.centerYAnchor),
        ])
    }

    private func buildErrorBanner() {
        errorBanner.backgroundColor = Palette.color(.dangerWash)
        errorBanner.layer.cornerRadius = 14
        errorBanner.layer.cornerCurve = .continuous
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
        bottomBar.translatesAutoresizingMaskIntoConstraints = false

        func configureToolButton(_ button: UIButton, symbol: String, label: String, id: String, action: @escaping () -> Void) {
            var config = UIButton.Configuration.plain()
            config.image = UIImage(systemName: symbol, withConfiguration: UIImage.SymbolConfiguration(pointSize: 16, weight: .medium))
            config.baseForegroundColor = Palette.text
            config.contentInsets = NSDirectionalEdgeInsets(top: 8, leading: 10, bottom: 8, trailing: 10)
            button.configuration = config
            button.accessibilityLabel = label
            button.accessibilityIdentifier = id
            button.translatesAutoresizingMaskIntoConstraints = false
            button.addAction(UIAction { _ in action() }, for: .touchUpInside)
            NSLayoutConstraint.activate([
                button.widthAnchor.constraint(greaterThanOrEqualToConstant: 42),
                button.heightAnchor.constraint(equalToConstant: 40),
            ])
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
        stack.spacing = 4
        stack.alignment = .center
        stack.translatesAutoresizingMaskIntoConstraints = false
        bottomBar.contentView.addSubview(stack)

        NSLayoutConstraint.activate([
            stack.leadingAnchor.constraint(equalTo: bottomBar.contentView.leadingAnchor, constant: 8),
            stack.trailingAnchor.constraint(equalTo: bottomBar.contentView.trailingAnchor, constant: -8),
            stack.topAnchor.constraint(equalTo: bottomBar.contentView.topAnchor, constant: 2),
            stack.bottomAnchor.constraint(equalTo: bottomBar.contentView.bottomAnchor, constant: -2),
        ])
    }

    private func layoutHierarchy() {
        view.addSubview(webContainer)
        view.addSubview(errorBanner)
        view.addSubview(topChrome)
        view.addSubview(collapsedPill)
        view.addSubview(bottomBar)

        let bannerZeroHeight = errorBanner.heightAnchor.constraint(equalToConstant: 0)
        errorBannerHeightConstraint = bannerZeroHeight

        let topTop = topChrome.topAnchor.constraint(equalTo: view.topAnchor, constant: 8)
        let topLeading = topChrome.leadingAnchor.constraint(equalTo: view.leadingAnchor, constant: ProxiedBrowserTopLayout.standardHorizontalMargin)
        let topTrailing = topChrome.trailingAnchor.constraint(equalTo: view.trailingAnchor, constant: -ProxiedBrowserTopLayout.standardHorizontalMargin)
        topChromeTopConstraint = topTop
        topChromeLeadingConstraint = topLeading
        topChromeTrailingConstraint = topTrailing

        let pillTop = collapsedPill.topAnchor.constraint(equalTo: view.topAnchor, constant: 8)
        let pillMaxWidth = collapsedPill.widthAnchor.constraint(lessThanOrEqualToConstant: 260)
        collapsedPillTopConstraint = pillTop
        collapsedPillMaxWidthConstraint = pillMaxWidth

        NSLayoutConstraint.activate([
            webContainer.topAnchor.constraint(equalTo: view.topAnchor),
            webContainer.leadingAnchor.constraint(equalTo: view.safeAreaLayoutGuide.leadingAnchor),
            webContainer.trailingAnchor.constraint(equalTo: view.safeAreaLayoutGuide.trailingAnchor),
            webContainer.bottomAnchor.constraint(equalTo: view.safeAreaLayoutGuide.bottomAnchor),

            topTop,
            topLeading,
            topTrailing,
            topChrome.heightAnchor.constraint(equalToConstant: Self.topBarHeight),

            pillTop,
            collapsedPill.centerXAnchor.constraint(equalTo: view.centerXAnchor),
            collapsedPill.heightAnchor.constraint(equalToConstant: Self.collapsedPillHeight),
            pillMaxWidth,

            errorBanner.topAnchor.constraint(equalTo: topChrome.bottomAnchor, constant: 6),
            errorBanner.leadingAnchor.constraint(equalTo: topChrome.leadingAnchor),
            errorBanner.trailingAnchor.constraint(equalTo: topChrome.trailingAnchor),
            bannerZeroHeight,

            bottomBar.centerXAnchor.constraint(equalTo: view.centerXAnchor),
            bottomBar.bottomAnchor.constraint(equalTo: view.safeAreaLayoutGuide.bottomAnchor, constant: -Self.bottomBarMargin),
            bottomBar.heightAnchor.constraint(equalToConstant: Self.bottomBarHeight),
            bottomBar.leadingAnchor.constraint(greaterThanOrEqualTo: view.safeAreaLayoutGuide.leadingAnchor, constant: 12),
            bottomBar.trailingAnchor.constraint(lessThanOrEqualTo: view.safeAreaLayoutGuide.trailingAnchor, constant: -12),
        ])
    }

    // MARK: Floating Chrome Layout & Scroll Collapse

    private func updateTopChromeLayout() {
        guard view.bounds.width > 0 else { return }
        let layout = ProxiedBrowserTopLayout.compute(
            viewWidth: view.bounds.width,
            safeAreaTop: view.safeAreaInsets.top,
            safeAreaLeft: view.safeAreaInsets.left,
            safeAreaRight: view.safeAreaInsets.right,
            isRegularHorizontal: traitCollection.horizontalSizeClass == .regular
        )
        guard layout != lastAppliedTopLayout else { return }
        lastAppliedTopLayout = layout

        topChromeTopConstraint?.constant = layout.expandedTopOffset
        topChromeLeadingConstraint?.constant = layout.expandedLeadingOffset
        topChromeTrailingConstraint?.constant = -layout.expandedTrailingOffset
        collapsedPillTopConstraint?.constant = layout.collapsedTopOffset
        collapsedPillMaxWidthConstraint?.constant = layout.collapsedMaxWidth
    }

    private func setChromeCollapsed(_ collapsed: Bool, animated: Bool) {
        scrollChrome.setCollapsed(collapsed)
        applyChromeCollapsed(collapsed, animated: animated)
    }

    private func applyChromeCollapsed(_ collapsed: Bool, animated: Bool) {
        guard isChromeCollapsed != collapsed || !animated else { return }
        isChromeCollapsed = collapsed

        let reduceMotion = UIAccessibility.isReduceMotionEnabled
        let apply = {
            if collapsed {
                self.topChrome.alpha = 0
                self.topChrome.transform = reduceMotion ? .identity : CGAffineTransform(translationX: 0, y: -12)
                self.topChrome.isUserInteractionEnabled = false

                self.collapsedPill.alpha = 1
                self.collapsedPill.transform = .identity
                self.collapsedPill.isUserInteractionEnabled = true

                self.bottomBar.alpha = 0
                self.bottomBar.transform = reduceMotion ? .identity : CGAffineTransform(translationX: 0, y: 64)
                self.bottomBar.isUserInteractionEnabled = false
            } else {
                self.topChrome.alpha = 1
                self.topChrome.transform = .identity
                self.topChrome.isUserInteractionEnabled = true

                self.collapsedPill.alpha = 0
                self.collapsedPill.transform = reduceMotion ? .identity : CGAffineTransform(translationX: 0, y: -8)
                self.collapsedPill.isUserInteractionEnabled = false

                self.bottomBar.alpha = 1
                self.bottomBar.transform = .identity
                self.bottomBar.isUserInteractionEnabled = true
            }
        }

        if !animated {
            apply()
            return
        }

        if reduceMotion {
            UIView.animate(withDuration: 0.2, delay: 0, options: [.beginFromCurrentState, .allowUserInteraction], animations: apply)
        } else {
            UIView.animate(
                withDuration: 0.26,
                delay: 0,
                usingSpringWithDamping: 0.88,
                initialSpringVelocity: 0,
                options: [.beginFromCurrentState, .allowUserInteraction],
                animations: apply
            )
        }
    }

    private func updateCollapsedPillContent() {
        let url = activeURL()
        let display = ProxiedBrowserPillDisplay.format(pageTitle: webView?.title, url: url)

        if let title = display.title, !display.domain.isEmpty {
            collapsedTitleLabel.text = title
            collapsedTitleLabel.isHidden = false
            collapsedSeparatorLabel.isHidden = false
            collapsedDomainLabel.text = display.domain
            collapsedDomainLabel.isHidden = false
            collapsedPill.accessibilityLabel = "Expand address bar, \(title), \(display.domain)"
        } else if let title = display.title {
            collapsedTitleLabel.text = title
            collapsedTitleLabel.isHidden = false
            collapsedSeparatorLabel.isHidden = true
            collapsedDomainLabel.isHidden = true
            collapsedPill.accessibilityLabel = "Expand address bar, \(title)"
        } else {
            collapsedTitleLabel.isHidden = true
            collapsedSeparatorLabel.isHidden = true
            collapsedDomainLabel.text = display.domain
            collapsedDomainLabel.isHidden = display.domain.isEmpty
            collapsedPill.accessibilityLabel = display.domain.isEmpty
                ? "Expand address bar"
                : "Expand address bar, \(display.domain)"
        }

        if let deviceId = selectedDeviceId {
            let online = app.browserProxyDevices.contains(where: { $0.id == deviceId })
            collapsedStatusDot.backgroundColor = online ? Palette.success : Palette.warning
            collapsedStatusDot.isHidden = false
        } else {
            collapsedStatusDot.isHidden = true
        }

        if let key = faviconCacheKey(for: url), let cached = faviconCache[key] {
            collapsedFaviconView.image = cached
        } else {
            collapsedFaviconView.image = Self.defaultFaviconImage()
        }
    }

    private func faviconCacheKey(for url: URL?) -> String? {
        guard let host = url?.host?.lowercased(), !host.isEmpty else { return nil }
        return "\(selectedDeviceId ?? "direct")|\(host)"
    }

    private static func defaultFaviconImage() -> UIImage? {
        UIImage(systemName: "globe", withConfiguration: UIImage.SymbolConfiguration(pointSize: 12, weight: .medium))
    }

    private func fetchFavicon(for targetWebView: WKWebView) {
        faviconTask?.cancel()
        guard let url = targetWebView.url, ProxiedBrowserURL.isHTTP(url),
              let cacheKey = faviconCacheKey(for: url)
        else {
            collapsedFaviconView.image = Self.defaultFaviconImage()
            return
        }

        if let cached = faviconCache[cacheKey] {
            collapsedFaviconView.image = cached
        }

        let js = """
        const links = Array.from(document.querySelectorAll('link[rel]')).filter(el => {
          const rel = (el.getAttribute('rel') || '').toLowerCase().split(/\\s+/);
          return rel.includes('icon') || rel.includes('apple-touch-icon');
        });
        const candidates = [];
        for (const el of links) {
          if (el.href) candidates.push(el.href);
        }
        if (location.origin && location.origin !== 'null') {
          candidates.push(location.origin + '/favicon.ico');
        }
        async function rasterizeIfSVG(dataUrl) {
          if (!dataUrl.startsWith('data:image/svg+xml')) return dataUrl;
          return await new Promise((resolve) => {
            const img = new Image();
            img.onload = () => {
              try {
                const canvas = document.createElement('canvas');
                canvas.width = 48;
                canvas.height = 48;
                const ctx = canvas.getContext('2d');
                if (!ctx) return resolve(null);
                ctx.drawImage(img, 0, 0, 48, 48);
                resolve(canvas.toDataURL('image/png'));
              } catch (_) {
                resolve(null);
              }
            };
            img.onerror = () => resolve(null);
            img.src = dataUrl;
          });
        }
        const seen = new Set();
        for (const iconUrl of candidates) {
          if (!iconUrl || seen.has(iconUrl)) continue;
          seen.add(iconUrl);
          if (iconUrl.startsWith('data:image/')) {
            const out = await rasterizeIfSVG(iconUrl);
            if (out) return out;
            continue;
          }
          try {
            const resp = await fetch(iconUrl, { credentials: 'include' });
            if (!resp.ok) continue;
            const ct = (resp.headers.get('content-type') || '').toLowerCase();
            if (ct.includes('text/html')) continue;
            const blob = await resp.blob();
            if (!blob.size || blob.size > 512 * 1024) continue;
            const dataUrl = await new Promise((resolve) => {
              const reader = new FileReader();
              reader.onloadend = () => resolve(typeof reader.result === 'string' ? reader.result : null);
              reader.onerror = () => resolve(null);
              reader.readAsDataURL(blob);
            });
            if (!dataUrl) continue;
            const out = await rasterizeIfSVG(dataUrl);
            if (out) return out;
          } catch (_) {}
        }
        return null;
        """

        faviconTask = Task { @MainActor [weak self, weak targetWebView] in
            guard let self, let targetWebView else { return }
            let result = try? await targetWebView.callAsyncJavaScript(js, arguments: [:], in: nil, contentWorld: .page)
            guard !Task.isCancelled, self.webView === targetWebView else { return }
            guard let dataURL = result as? String,
                  let data = ProxiedBrowserChrome.decodeDataURLImageData(dataURL),
                  let image = UIImage(data: data)
            else { return }

            self.faviconCache[cacheKey] = image
            if self.faviconCacheKey(for: self.activeURL()) == cacheKey {
                self.collapsedFaviconView.image = image
            }
        }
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
        config.baseBackgroundColor = Palette.controlFill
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
        updateCollapsedPillContent()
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
        if let urlToReload {
            persistSession(url: urlToReload)
        }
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
        faviconTask?.cancel()
        faviconTask = nil
        webView?.stopLoading()
        webView?.navigationDelegate = nil
        webView?.uiDelegate = nil
        webView?.scrollView.delegate = nil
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
        wv.isOpaque = true
        wv.underPageBackgroundColor = nil
        wv.scrollView.contentInsetAdjustmentBehavior = .never
        wv.scrollView.contentInset = .zero
        wv.scrollView.verticalScrollIndicatorInsets = .zero
        wv.scrollView.horizontalScrollIndicatorInsets = .zero
        wv.scrollView.delegate = self
        wv.translatesAutoresizingMaskIntoConstraints = false

        webContainer.insertSubview(wv, belowSubview: emptyStateView)
        NSLayoutConstraint.activate([
            wv.topAnchor.constraint(equalTo: webContainer.topAnchor),
            wv.leadingAnchor.constraint(equalTo: webContainer.leadingAnchor),
            wv.trailingAnchor.constraint(equalTo: webContainer.trailingAnchor),
            wv.bottomAnchor.constraint(equalTo: webContainer.bottomAnchor),
        ])

        webView = wv
        scrollChrome.reset()
        applyChromeCollapsed(false, animated: false)
        observeWebView(wv)
        updateCollapsedPillContent()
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
            wv.observe(\.title, options: [.new]) { [weak self] _, _ in
                Task { @MainActor [weak self] in self?.updateCollapsedPillContent() }
            },
            wv.observe(\.url, options: [.new]) { [weak self] view, _ in
                Task { @MainActor [weak self] in
                    guard let self, let url = view.url else { return }
                    self.currentURL = url
                    if !self.urlField.isFirstResponder {
                        self.urlField.text = url.absoluteString
                    }
                    self.persistSession(url: url)
                    self.updateCollapsedPillContent()
                    self.updateEmptyState()
                    self.updateToolbarButtons()
                }
            },
        ]
    }

    private func load(_ url: URL) {
        cookieSyncTask?.cancel()
        cookieSyncTask = nil
        faviconTask?.cancel()
        faviconTask = nil

        pendingURL = url
        currentURL = url
        if !urlField.isFirstResponder {
            urlField.text = url.absoluteString
        }
        persistSession(url: url)
        hideErrorBanner()
        setChromeCollapsed(false, animated: true)
        updateCollapsedPillContent()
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
        faviconTask?.cancel()
        faviconTask = nil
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
                Toast.show(message, in: self.view.window, above: self.isChromeCollapsed ? nil : self.bottomBar)
            } catch {
                guard !Task.isCancelled, self.selectedDeviceId == deviceId else { return }
                Toast.show("Couldn't sync cookies from Ora", in: self.view.window, above: self.isChromeCollapsed ? nil : self.bottomBar)
            }
        }
    }

    // MARK: Error Banner & Toolbar Helpers

    private func showErrorBanner(_ message: String) {
        setChromeCollapsed(false, animated: true)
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

    private func persistSession(url: URL) {
        guard ProxiedBrowserURL.isHTTP(url) else { return }
        sessionStore.save(
            ProxiedBrowserSession(url: url.absoluteString, deviceId: selectedDeviceId),
            scopeKey: scopeKey
        )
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
        config?.image = UIImage(systemName: symbol, withConfiguration: UIImage.SymbolConfiguration(pointSize: 16, weight: .medium))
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
        setChromeCollapsed(false, animated: true)
        // Select all text on focus for quick replacement.
        DispatchQueue.main.async {
            textField.selectAll(nil)
        }
    }

    func textFieldShouldReturn(_ textField: UITextField) -> Bool {
        textField.resignFirstResponder()
        guard let raw = textField.text, let url = ProxiedBrowserChrome.resolveAddressBarInput(raw) else {
            return true
        }
        if selectedDeviceId != nil, !proxyRunning {
            pendingURL = url
            currentURL = url
            persistSession(url: url)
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

    func webView(_ webView: WKWebView, didCommit navigation: WKNavigation!) {
        if let url = webView.url {
            persistSession(url: url)
        }
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        hideErrorBanner()
        if let url = webView.url {
            persistSession(url: url)
        }
        updateCollapsedPillContent()
        updateToolbarButtons()
        fetchFavicon(for: webView)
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

// MARK: - UIScrollViewDelegate

extension ProxiedBrowserViewController: UIScrollViewDelegate {
    func scrollViewDidScroll(_ scrollView: UIScrollView) {
        guard scrollView === webView?.scrollView,
              scrollView.isDragging || scrollView.isDecelerating
        else { return }
        let shouldCollapse = scrollChrome.didScroll(
            offsetY: scrollView.contentOffset.y,
            contentHeight: scrollView.contentSize.height,
            boundsHeight: scrollView.bounds.height,
            topInset: scrollView.contentInset.top,
            bottomInset: scrollView.contentInset.bottom,
            isEditingURL: urlField.isFirstResponder,
            isShowingError: !errorBanner.isHidden
        )
        if shouldCollapse != isChromeCollapsed {
            applyChromeCollapsed(shouldCollapse, animated: true)
        }
    }

    func scrollViewShouldScrollToTop(_ scrollView: UIScrollView) -> Bool {
        if scrollView === webView?.scrollView {
            setChromeCollapsed(false, animated: true)
        }
        return true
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

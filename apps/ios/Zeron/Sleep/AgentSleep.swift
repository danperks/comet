// Sleeping chats on the phone — the iOS half of Zeron's agent `sleep`
// (crates/ui/src/agent_sleep.rs on the desktop, crates/proto/src/sleep.rs).
//
// A sleep lives on the chat's HOST engine. `SleepDirectory` follows each
// host's `WatchSleeps` (a stream of `{ sleeps: [SleepRecord] }`, current list
// first) once, for the home lists and the open chat alike. While a chat is
// open, the banner shows "Sleeping · wakes in …", the reason and Wake now
// (`WakeNow { chatId }` brings the promised wake forward; it does not cancel
// it); on the home lists a sleeping chat's corner and a sleeping Agent's
// subline say the same. A sleeping agent is idle by every other measure, so
// without this the transcript just stops and hours of waiting read as a
// crash.
//
// The wording comes from the core (`sleepTrailerLabel`), and the wake prompt
// that lands on the transcript is drawn as a badge by the layout engine.

import UIKit

/// proto/src/sleep.rs `SleepRecord`.
struct SleepRecord: Decodable, Hashable {
    var id: String
    var chatId: String
    var wakeAtMs: Int64
    var sleptAtMs: Int64
    var reason: String?
    var wakePrompt: String?
}

/// One `WatchSleeps` frame.
struct SleepsFrame: Decodable {
    var sleeps: [SleepRecord]
}

enum AgentSleep {
    static let watchMethod = "WatchSleeps"
    static let wakeMethod = "WakeNow"

    /// The Agents-row subline. Needs you, a live turn, and an error keep their
    /// own wording; Idle, Paused, and Unread become the sleep countdown when
    /// the host lists one (the bold title still carries the unread mark).
    static func rowLine(status: AgentStatusKind, sleepLabel: String?) -> String? {
        switch status {
        case .needsYou, .working, .errored: return nil
        case .paused, .idle, .unread: return sleepLabel.flatMap { $0.isEmpty ? nil : $0 }
        }
    }

    /// The open chat's pending sleep in a frame, if any.
    static func record(for chatId: String, in frame: SleepsFrame) -> SleepRecord? {
        frame.sleeps.first { $0.chatId == chatId }
    }

    static func nowMs() -> Int64 { Int64(Date().timeIntervalSince1970 * 1000) }

    /// A row's countdown, in the transcript trailer's words. Rows refresh
    /// twice a minute (`SleepDirectory.tick`), so the last minute and a half
    /// reads "1 minute" where the open chat's banner counts the seconds.
    static func rowLabel(remainingMs: Int64) -> String {
        sleepTrailerLabel(remainingMs: remainingMs <= 0 ? 0 : max(remainingMs, 90_000))
    }

    /// How long until the wake, as short as a row's times: "45m", "2h",
    /// "3d" (days from 36 hours, as the core counts them); nil once due.
    static func countdown(remainingMs: Int64) -> String? {
        guard remainingMs > 0 else { return nil }
        let minutes = max(1, Int((Double(remainingMs) / 60_000).rounded(.up)))
        if minutes < 60 { return "\(minutes)m" }
        let hours = Int((Double(minutes) / 60).rounded())
        return hours < 36 ? "\(hours)h" : "\(hours / 24)d"
    }

    /// A chat row's corner while its agent sleeps: "Wakes in 2h", and
    /// "Waking…" once the wake is due.
    static func cornerWord(remainingMs: Int64) -> String {
        countdown(remainingMs: remainingMs).map { "Wakes in \($0)" } ?? "Waking\u{2026}"
    }

    /// A sleeping chat's row: its corner's word, the countdown alone (the
    /// status-dot look, beside the moon), and the whole line for VoiceOver.
    /// Text, so a row redraws only when what it says changes.
    struct Row: Hashable {
        var corner: String
        var brief: String
        var label: String

        init(remainingMs: Int64) {
            corner = AgentSleep.cornerWord(remainingMs: remainingMs)
            brief = AgentSleep.countdown(remainingMs: remainingMs) ?? "now"
            label = AgentSleep.rowLabel(remainingMs: remainingMs)
        }
    }

    /// `WakeNow` on the chat's host. The wake arrives on the transcript and
    /// the sleep leaves `WatchSleeps`; the reply says nothing more.
    static func wakeNow(chatId: String, relay: HostRelay) async throws {
        let _: WakeNowReply = try await relay.call(method: wakeMethod, params: ["chatId": chatId])
    }

    private struct WakeNowReply: Decodable {}
}

/// Keeps the banner above the composer in step with the chat's sleep, read
/// from the app's `SleepDirectory` (which follows the chat's host for as
/// long as this holds its claim). Lives as long as the session screen.
@MainActor
final class SleepPresenter {
    private weak var composer: ComposerBar?
    private weak var app: AppModel?
    private let chatId: String
    private let claim: SleepDirectory.Claim
    private var tokens: [AnyObject] = []
    private var banner: SleepBanner?

    static func attach(_ controller: UIViewController, chatId: String, app: AppModel, composer: ComposerBar) {
        guard !app.isDemo else { return }
        ZeronSessionHooks.keep(SleepPresenter(chatId: chatId, app: app, composer: composer), aliveWith: controller)
    }

    private init(chatId: String, app: AppModel, composer: ComposerBar) {
        self.chatId = chatId
        self.app = app
        self.composer = composer
        claim = app.sleeps.claim()
        tokens.append(app.sleeps.observe { [weak self] in self?.refresh() })
        // The chat's host is unknown until its row has synced, and can change.
        tokens.append(app.observe { [weak self] in self?.followHost() })
        followHost()
        // A sleep the home list already had: shown once the screen has built
        // the composer's stack, which the banner goes into.
        DispatchQueue.main.async { [weak self] in self?.refresh() }
    }

    private func followHost() {
        guard let app else { return }
        app.sleeps.follow(Set([app.hostDeviceId(ofChat: chatId)].compactMap { $0 }), for: claim)
    }

    private func refresh() {
        let record = app?.sleeps.record(chatId: chatId)
        // The directory's countdown tick: the banner keeps its own time.
        if record == banner?.record { return }
        show(record)
    }

    private func show(_ record: SleepRecord?) {
        if record == nil, banner == nil { return }
        guard let banner = banner ?? install() else { return }
        banner.record = record
        let hidden = record == nil
        guard banner.isHidden != hidden else { return }
        let stack = banner.superview
        UIView.animate(withDuration: 0.3, delay: 0, options: [.beginFromCurrentState, .allowUserInteraction]) {
            banner.isHidden = hidden
            banner.alpha = hidden ? 0 : 1
            stack?.layoutIfNeeded()
            stack?.superview?.layoutIfNeeded()
        }
    }

    /// The banner goes into the session's bottom stack, right above the
    /// composer, so it rides the keyboard and the transcript insets for it.
    private func install() -> SleepBanner? {
        guard let composer, let stack = composer.superview as? UIStackView,
              let index = stack.arrangedSubviews.firstIndex(of: composer) else { return nil }
        let banner = SleepBanner()
        banner.isHidden = true
        banner.alpha = 0
        let chatId = chatId
        banner.onWake = { [weak app] in app?.hostRelay(forChat: chatId) }
        stack.insertArrangedSubview(banner, at: index)
        self.banner = banner
        return banner
    }
}

/// "Sleeping · wakes in 2 hours  the deploy   [Wake now]" on a glass capsule.
final class SleepBanner: UIView {
    var record: SleepRecord? {
        didSet {
            if record?.id != oldValue?.id { waking = false; wakeFailed = false }
            update()
        }
    }
    /// The relay to send Wake now through (nil: the host isn't reachable).
    var onWake: (() -> HostRelay?)?

    private let glass = Glass.surface()
    private let moon = UIImageView(image: UIImage(systemName: "moon", withConfiguration: UIImage.SymbolConfiguration(pointSize: 12, weight: .medium)))
    private let label = UILabel()
    private let reason = UILabel()
    private let wake = UIButton(type: .system)
    private var timer: Timer?
    private var waking = false { didSet { update() } }
    private var wakeFailed = false { didSet { update() } }

    override init(frame: CGRect) {
        super.init(frame: frame)
        glass.translatesAutoresizingMaskIntoConstraints = false
        addSubview(glass)
        moon.tintColor = Palette.secondary
        moon.setContentHuggingPriority(.required, for: .horizontal)
        label.font = Fonts.ui(.sansMedium, 13)
        label.textColor = Palette.secondary
        label.setContentCompressionResistancePriority(.defaultHigh + 1, for: .horizontal)
        // Below the session stack's width constraint (.defaultHigh). Required
        // hugging here collapses that stack to the banner's text width.
        label.setContentHuggingPriority(.defaultLow, for: .horizontal)
        setContentHuggingPriority(.defaultLow, for: .horizontal)
        reason.font = Fonts.ui(.sans, 13)
        reason.textColor = Palette.tertiary
        reason.lineBreakMode = .byTruncatingTail
        reason.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        var config = UIButton.Configuration.gray()
        config.cornerStyle = .capsule
        config.contentInsets = NSDirectionalEdgeInsets(top: 4, leading: 10, bottom: 4, trailing: 10)
        config.titleTextAttributesTransformer = UIConfigurationTextAttributesTransformer { attrs in
            var attrs = attrs
            attrs.font = Fonts.ui(.sansMedium, 12)
            return attrs
        }
        wake.configuration = config
        wake.setContentCompressionResistancePriority(.required, for: .horizontal)
        wake.setContentHuggingPriority(.required, for: .horizontal)
        wake.addAction(UIAction { [weak self] _ in self?.wakeNow() }, for: .touchUpInside)
        wake.accessibilityIdentifier = "sleep-wake-now"
        let row = UIStackView(arrangedSubviews: [moon, label, reason, wake])
        row.axis = .horizontal
        row.alignment = .center
        row.spacing = 8
        row.setCustomSpacing(10, after: reason)
        row.translatesAutoresizingMaskIntoConstraints = false
        glass.contentView.addSubview(row)
        NSLayoutConstraint.activate([
            glass.topAnchor.constraint(equalTo: topAnchor),
            glass.bottomAnchor.constraint(equalTo: bottomAnchor),
            glass.leadingAnchor.constraint(equalTo: leadingAnchor),
            glass.trailingAnchor.constraint(equalTo: trailingAnchor),
            heightAnchor.constraint(equalToConstant: 40),
            row.leadingAnchor.constraint(equalTo: glass.contentView.leadingAnchor, constant: 14),
            row.trailingAnchor.constraint(equalTo: glass.contentView.trailingAnchor, constant: -6),
            row.centerYAnchor.constraint(equalTo: glass.contentView.centerYAnchor),
        ])
        isAccessibilityElement = false
    }

    required init?(coder: NSCoder) { fatalError() }

    private func update() {
        guard let record else {
            timer?.invalidate()
            timer = nil
            return
        }
        label.text = sleepTrailerLabel(remainingMs: record.wakeAtMs - AgentSleep.nowMs())
        reason.text = record.reason
        reason.isHidden = record.reason?.isEmpty ?? true
        wake.configuration?.title = wakeFailed ? "Retry wake" : "Wake now"
        wake.configuration?.baseForegroundColor = wakeFailed ? Palette.danger : Palette.secondary
        wake.isEnabled = !waking
        if timer == nil, window != nil {
            // Seconds show under 90s; a 1s tick keeps them honest.
            timer = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in self?.update() }
            timer?.tolerance = 0.2
        }
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        if window == nil {
            timer?.invalidate()
            timer = nil
        } else {
            update()
        }
    }

    /// Fire and forget: the sleep leaving `WatchSleeps` takes the banner down.
    private func wakeNow() {
        guard let record, !waking else { return }
        guard let relay = onWake?() else {
            wakeFailed = true
            return
        }
        waking = true
        wakeFailed = false
        Task { @MainActor [weak self] in
            do {
                try await AgentSleep.wakeNow(chatId: record.chatId, relay: relay)
            } catch {
                self?.waking = false
                self?.wakeFailed = true
            }
        }
    }
}

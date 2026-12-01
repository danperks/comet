// Every sleeping chat the phone can see, in one place.
//
// A sleep lives on the chat's host engine and the registry doesn't carry it,
// so the home lists (chat rows, Agent rows) and the open chat's banner all
// read this directory. It follows `WatchSleeps` once per host, however many
// rows and screens want that host, keeps what each host lists by chat, and
// tells its observers when a sleep comes or goes or the countdown moves on.
// The desktop's counterpart is the `SleepingChats` global in
// crates/ui/src/agent_sleep.rs.

import UIKit

/// What each followed host lists, by chat. A host listing none has no entry.
struct SleepBook: Equatable {
    private(set) var hosts: [String: [String: SleepRecord]] = [:]

    var isEmpty: Bool { hosts.isEmpty }

    /// `host` now lists exactly `sleeps`. False when that is what it already
    /// listed, so a repeated frame redraws nothing.
    @discardableResult
    mutating func set(_ sleeps: [SleepRecord], host: String) -> Bool {
        var byChat: [String: SleepRecord] = [:]
        for record in sleeps { byChat[record.chatId] = record }
        guard (hosts[host] ?? [:]) != byChat else { return false }
        hosts[host] = byChat.isEmpty ? nil : byChat
        return true
    }

    /// `chatId`'s pending sleep, and the host that listed it.
    func sleep(chatId: String) -> (record: SleepRecord, host: String)? {
        for (host, chats) in hosts {
            if let record = chats[chatId] { return (record, host) }
        }
        return nil
    }
}

@MainActor
final class SleepDirectory {
    /// The hosts something on screen wants followed: a list for its rows, an
    /// open chat for its own. They are followed for as long as it lives.
    final class Claim {
        fileprivate let id = UUID()
        private let release: (UUID) -> Void

        fileprivate init(release: @escaping (UUID) -> Void) {
            self.release = release
        }

        deinit {
            let id = id, release = release
            if Thread.isMainThread { release(id) } else { DispatchQueue.main.async { release(id) } }
        }
    }

    /// Countdown refresh while anything sleeps; rows read in minutes.
    static let tick: TimeInterval = 30

    private let relay: (String) -> HostRelay?
    private let active: () -> Bool
    private var book = SleepBook()
    /// Hosts whose latest frame has been applied. Cleared when the stream
    /// ends, so "listed nothing" and "not heard from" stay apart.
    private var listedHosts = Set<String>()
    private var follows: [String: HostFollow<SleepsFrame>] = [:]
    private var claims: [UUID: Set<String>] = [:]
    private var observers: [UUID: () -> Void] = [:]
    private var timer: Timer?

    /// `relay` is the link to a host, asked afresh each time its stream is
    /// (re)opened. Nothing is followed while `active` is false.
    init(relay: @escaping (String) -> HostRelay?, active: @escaping () -> Bool) {
        self.relay = relay
        self.active = active
    }

    /// The app's directory: no host to follow while signed out or in the demo.
    convenience init(app: AppModel) {
        self.init(
            relay: { [weak app] host in app?.hostRelay(for: host) },
            active: { [weak app] in app.map { $0.isSignedIn && !$0.isDemo } ?? false }
        )
    }

    // MARK: Reading

    /// A frame from `host` has been applied and its stream is still up.
    /// False while the host is offline or not yet followed: its chats are
    /// not safe to treat as unsleeping.
    func listKnown(_ host: String) -> Bool {
        listedHosts.contains(host)
    }

    /// `chatId`'s pending sleep, if a followed host lists one.
    func record(chatId: String) -> SleepRecord? {
        book.sleep(chatId: chatId)?.record
    }

    var isEmpty: Bool { book.isEmpty }

    /// Called when a sleep comes or goes, and every `tick` while any is
    /// pending. Stops when the returned token is released.
    func observe(_ handler: @escaping () -> Void) -> AnyObject {
        let id = UUID()
        observers[id] = handler
        return Claim { [weak self] _ in self?.observers[id] = nil }
    }

    // MARK: Following

    /// The hosts being followed: one stream each.
    var followedHosts: Set<String> { Set(follows.keys) }

    func claim() -> Claim {
        Claim { [weak self] id in
            guard let self, self.claims.removeValue(forKey: id) != nil else { return }
            self.sync()
        }
    }

    /// `claim` wants exactly `hosts` followed from now on.
    func follow(_ hosts: Set<String>, for claim: Claim) {
        claims[claim.id] = hosts
        sync()
    }

    /// Signed out: nothing is followed and nothing sleeps. What was claimed
    /// is followed again, on the next account's links, once someone asks.
    func signOut() {
        claims.removeAll()
        sync()
    }

    /// Foreground / refresh: wake every followed host out of retry backoff so
    /// sleeps reappear right away instead of waiting out the delay.
    func willEnterForeground() {
        for follow in follows.values { follow.retryNow() }
    }

    /// One follow per wanted host. A host nobody wants any more is let go and
    /// what it listed is forgotten: nothing is watching for its wake. That
    /// is told on the next turn, not from inside the caller's own `follow`
    /// (a list claims its hosts while it is rebuilding).
    private func sync() {
        var wanted = Set<String>()
        if active() {
            for hosts in claims.values { wanted.formUnion(hosts) }
            wanted.remove("")
        }
        var changed = false
        for host in follows.keys where !wanted.contains(host) {
            follows.removeValue(forKey: host)?.stop()
            listedHosts.remove(host)
            if book.set([], host: host) { changed = true }
        }
        for host in wanted where follows[host] == nil {
            let relay = relay
            let follow = HostFollow<SleepsFrame>(
                method: AgentSleep.watchMethod,
                relay: { relay(host) },
                onItem: { [weak self] frame in self?.ingest(frame.sleeps, host: host) },
                // The stream ended (host offline, link dropped): what it
                // listed is no longer known to be true.
                onGone: { [weak self] in self?.lose(host) }
            )
            follows[host] = follow
            follow.start()
        }
        guard changed else { return }
        retime()
        DispatchQueue.main.async { [weak self] in self?.notify() }
    }

    /// `host` lists `sleeps` now (its whole list, every frame).
    func ingest(_ sleeps: [SleepRecord], host: String) {
        // A frame that was already on its way when the host was let go.
        guard follows[host] != nil else { return }
        let fresh = listedHosts.insert(host).inserted
        guard book.set(sleeps, host: host) || fresh else { return }
        retime()
        notify()
    }

    /// The stream ended. What it listed is no longer known to be true, and
    /// an empty book must not read as "this host has no sleeps".
    private func lose(_ host: String) {
        guard follows[host] != nil else { return }
        listedHosts.remove(host)
        guard book.set([], host: host) else { return }
        retime()
        notify()
    }

    /// The countdown ticks only while something sleeps.
    private func retime() {
        if book.isEmpty {
            timer?.invalidate()
            timer = nil
        } else if timer == nil {
            let timer = Timer.scheduledTimer(withTimeInterval: Self.tick, repeats: true) { [weak self] _ in
                MainActor.assumeIsolated { self?.notify() }
            }
            timer.tolerance = 5
            self.timer = timer
        }
    }

    private func notify() {
        observers.values.forEach { $0() }
    }

    // MARK: Wake now

    /// Bring `chatId`'s wake forward, from a row. The sleep leaving its
    /// host's list is what clears the row; only a failure is said.
    func wakeNow(chatId: String) {
        guard let host = book.sleep(chatId: chatId)?.host, let relay = relay(host) else {
            return Self.toast("Couldn\u{2019}t reach this chat\u{2019}s computer to wake it")
        }
        Task { @MainActor in
            do {
                try await AgentSleep.wakeNow(chatId: chatId, relay: relay)
            } catch {
                Self.toast("Couldn\u{2019}t wake this chat")
            }
        }
    }

    /// Wake Now for the menu of a row (a chat's, an Agent's) whose chat has
    /// a sleep pending: the open chat's banner button, from the list.
    func wakeNowAction(chatId: String) -> UIAction? {
        guard record(chatId: chatId) != nil else { return nil }
        let action = UIAction(title: "Wake Now", image: UIImage(systemName: "alarm")) { [weak self] _ in
            self?.wakeNow(chatId: chatId)
        }
        action.accessibilityIdentifier = "row-wake-now"
        return action
    }

    private static func toast(_ text: String) {
        let window = UIApplication.shared.connectedScenes.compactMap { ($0 as? UIWindowScene)?.keyWindow }.first
        Toast.show(text, in: window)
    }
}

// MARK: Rows

extension SleepDirectory {
    /// The Agents-row countdown for `chatId`, in the transcript's words.
    func rowLabel(chatId: String, nowMs: Int64 = AgentSleep.nowMs()) -> String? {
        record(chatId: chatId).map { AgentSleep.rowLabel(remainingMs: $0.wakeAtMs - nowMs) }
    }

    /// A chat row with its sleep on it, when a followed host lists one.
    func decorate(_ vm: SessionRowVM, nowMs: Int64 = AgentSleep.nowMs()) -> SessionRowVM {
        guard !book.isEmpty, let record = record(chatId: vm.id) else { return vm }
        var vm = vm
        vm.agentSleep = AgentSleep.Row(remainingMs: record.wakeAtMs - nowMs)
        return vm
    }
}

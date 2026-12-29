import UIKit

/// A live session backed by the Rust core. The transcript flows Rust→Rust
/// (`TranscriptView.attach`); this maps the composer-facing state.
final class CoreSessionSource: SessionSource {
    private(set) var chrome = SessionChrome()
    var onChange: (() -> Void)?
    private weak var app: AppModel?
    private let client: CoreClient
    private let handle: SessionHandle
    private let chatId: String
    private var token: AnyObject?
    private var appToken: AnyObject?
    private var hostDevice = "" {
        didSet { if hostDevice != oldValue { connectVisuals() } }
    }
    /// On a host that switches providers, the model menu offers the other
    /// providers too: between turns, and mid-turn when the host parks a
    /// pick for the next turn (`hostParksPicks`).
    private var canSwitchProvider = false
    private var hostSwitchesProviders = false
    private var hostParksPicks = false
    private var hostForksAtMessage = false
    private var turnRunning = false
    private var sendPending = false
    /// A provider or model picked while a turn ran, waiting on the chat row
    /// for the next turn.
    private var pendingConfig: ChatConfig?
    /// The host's providers, read ahead: a menu whose top level waits on the
    /// host doesn't open until it answers.
    private var hostHarnesses: [HarnessInfo] = []
    private var harnessesDevice = ""
    /// What a chat with no model of its own runs: its host's default (the
    /// catalog's first model), by "device|harness". Seeded from the built-in
    /// list so the chip never shows a bare provider name, then the host's.
    private var defaultModels: [String: ModelPickerRow] = [:]
    private var defaultModelsLoading: Set<String> = []
    private weak var engine: TranscriptView?

    init(app: AppModel, client: CoreClient, handle: SessionHandle, chatId: String) {
        self.app = app
        self.client = client
        self.handle = handle
        self.chatId = chatId
        token = app.observeSession(chatId) { [weak self] in self?.refresh() }
        appToken = app.observe { [weak self] in self?.refresh() }
        refresh()
    }

    func attach(_ engine: TranscriptView) {
        _ = engine.attach(client: client, chatId: chatId)
        self.engine = engine
        connectVisuals()
        handle.setViewAttached(attached: true)
    }

    /// Agent visuals load their scripts from the chat's host device.
    private func connectVisuals() {
        guard let engine, !hostDevice.isEmpty else { return }
        engine.setVisualSource(client: client, deviceId: hostDevice, pixelScale: Float(max(2, UITraitCollection.current.displayScale)))
    }

    func detach() {
        handle.setViewAttached(attached: false)
    }

    var isUnused: Bool {
        let t = handle.transcriptStatus()
        return t.entryCount == 0 && t.pendingCount == 0 && handle.composer().queue.isEmpty
    }

    func reattach() {
        handle.setViewAttached(attached: true)
    }

    func firstUnread() -> FirstUnread? { handle.firstUnread() }

    var supportsForkAtMessage: Bool { hostForksAtMessage }

    private func refresh() {
        let c = handle.composer()
        let row = app?.row(chatId)
        hostDevice = c.host.deviceId
        hostSwitchesProviders = c.host.capabilities.providerSwitch
        hostParksPicks = c.host.capabilities.nextTurnConfig
        hostForksAtMessage = c.host.capabilities.forkAtMessage
        turnRunning = c.live.turnRunning
        // A message still on its way starts a turn on the current provider:
        // a pick now is for the one after, like a pick mid-turn.
        sendPending = c.sendState == .sending || c.sendState == .queued
        canSwitchProvider = hostSwitchesProviders && (hostParksPicks || (!turnRunning && !sendPending))
        pendingConfig = hostParksPicks ? client.sessionNextConfig(chatId: chatId) : nil
        if canSwitchProvider, harnessesDevice != hostDevice {
            let device = hostDevice
            harnessesDevice = device
            Task { @MainActor [weak self] in
                guard let self else { return }
                let list = await self.client.listHarnesses(deviceId: device)
                guard self.hostDevice == device else { return }
                // Nothing back (offline, slow): ask again on the next refresh.
                guard !list.isEmpty else {
                    self.harnessesDevice = ""
                    return
                }
                self.hostHarnesses = list
                self.onChange?()
            }
        }
        var next = SessionChrome()
        next.title = c.title
        let project = row?.project?.name ?? "No project"
        // A Cloud chat's machine is "Cloud", not its own device name.
        let hostName = row?.isCloud == true ? row?.deviceName : c.host.name
        next.subtitle = hostName.map { "\(project) @ \($0)" } ?? project
        next.running = c.live.turnRunning && c.live.canInterrupt
        next.canSteer = c.host.capabilities.midTurnSteering ?? false
        next.placeholder = "Message \(row?.harnessLabel ?? "the agent")"
        // A Grok Bot is no chat row: it has no project, host or model.
        if let bot = app?.bots.first(where: { $0.id == chatId }) {
            next.subtitle = ["Grok Bot", Set(app?.bots.map(\.accountSlot) ?? []).count > 1 ? bot.accountEmail : nil].compactMap { $0 }.joined(separator: " · ")
            next.placeholder = "Message \(bot.name)"
        }
        var chips: [ComposerChip] = []
        if let pending = pendingConfig {
            // The pick waiting for the next turn, on its provider's mark.
            let label = pending.model.map { modelLabel(harness: pending.harness, model: $0) } ?? HarnessNames.label(pending.harness)
            chips.append(ComposerChip(id: "model", title: ModelPickerPlan.pendingChipTitle(modelLabel: label), symbol: nil, tint: Palette.accent, icon: BrandMarks.image(for: pending.harness, side: 13)))
        } else if let model = row?.modelLabel ?? row.flatMap({ defaultModel(for: $0)?.label }) ?? row?.harnessLabel {
            chips.append(ComposerChip(id: "model", title: model, symbol: nil, icon: BrandMarks.image(for: row?.harness ?? "claude-code", side: 13)))
        }
        if let r = row?.reasoning, !r.isEmpty {
            chips.append(ComposerChip(id: "effort", title: reasoningLabel(level: r), symbol: "gauge.with.dots.needle.67percent"))
        }
        if let pr = row?.pullRequest {
            let state: SessionRowVM.PR = switch pr.state { case .open: .open; case .merged: .merged; case .closed: .closed }
            chips.append(ComposerChip(id: "pr", title: "\(pr.number)", symbol: nil, tint: PRBadgeView.tone(state), icon: PRIcon.image(side: 12)))
        } else if let b = row?.branch, !b.isEmpty {
            chips.append(ComposerChip(id: "branch", title: b, symbol: nil, icon: BranchIcon.sized()))
        }
        if let usage = c.contextUsage, let tokens = usage.tokens, let window = usage.window, window > 0 {
            let fraction = Double(tokens) / Double(window)
            if fraction >= 0.5 {
                chips.append(ComposerChip(
                    id: "context",
                    title: "\(Int((fraction * 100).rounded()))% context",
                    symbol: fraction >= 0.85 ? "exclamationmark.circle" : "circle.lefthalf.filled",
                    tint: fraction >= 0.85 ? Palette.warning : nil
                ))
            }
        }
        next.chips = chips
        if let sendFailure {
            next.banner = .failed(sendFailure)
        } else if c.sendState == .failed {
            next.banner = .notDelivered
        } else if app?.connectivity?.state == .offline, c.sendState != nil {
            // This phone has no network: it can't know whether the host is there, and
            // the send waits on the network first. Saying the host is offline blamed it.
            // No banner: the pill row's connection pill says "Phone offline".
        } else if c.sendState == .queued {
            // A Cloud chat's message waits for its machine to start, wake or
            // update first — the transcript's setup step says so (the core
            // follows the machine's stage), as on the desktop.
            if row?.isCloud != true {
                next.banner = .failed("\(c.host.name ?? "Host") is offline — will send when it's back")
            }
        } else if c.sendState == .sending {
            next.banner = .sending
        }
        // Offline and reconnecting are the pill row's connection pill.
        next.uploadProgress = c.transferProgress
        // Working state is shown at the transcript tail (layout engine), not here.
        if let input = c.openInput {
            next.questions = (input.requestId, input.questions.map {
                SessionChrome.Question(id: $0.id, header: $0.header, text: $0.question, options: $0.options, multiSelect: $0.multiSelect, prefill: $0.prefill, multiline: $0.multiline)
            })
        }
        next.queue = c.queue.map { q in
            let gate: String? = switch q.gate {
            case let .editing(_, _, mine)?: mine ? "Editing" : "Being edited"
            case .reviewRequired?: "Needs review"
            case nil: q.actionPending ? "Updating" : nil
            }
            return SessionChrome.QueuedItem(id: q.id, text: q.visibleText, thumbnail: nil, gate: gate)
        }
        next.error = c.queueError
        next.emptyNotice = switch c.transcriptLoad {
        case .ready: nil
        case .syncing: .syncing
        case .reconnecting: .reconnecting
        case .offline: .offline
        case .hostAway: .hostAway
        }
        if next != chrome {
            chrome = next
            onChange?()
        }
    }

    /// False when the core refused the message (it stays in the composer).
    @discardableResult
    func send(text: String, images: [StagedImage], mode: DeliveryMode) -> Bool {
        do {
            // Interrupt is not Stop. Stop cancels messages from the stopped
            // turn. Parking then `sendQueuedNow` is the desktop "send now"
            // path: stop_turn, then run this message. Rows already queued stay.
            let outcome = try handle.send(request: SendRequest(text: text, attachments: images.map(\.outgoing), worktree: nil, busy: mode == .steer ? .steer : .queue))
            if mode == .interrupt, case let .queued(queueId) = outcome {
                Task { _ = try? await handle.sendQueuedNow(id: queueId) }
            }
            app?.forgetFreshSideChat(chatId)
            app?.noteDeliveryActivity()
            sendFailure = nil
            return true
        } catch {
            // Kept across refreshes (which rebuild the chrome) until the next send.
            sendFailure = "Couldn't send: \(error)"
            refresh()
            return false
        }
    }

    private var sendFailure: String?

    func stop() {
        try? handle.interrupt()
    }

    func answer(requestId: String, answers: [(questionId: String, labels: [String])]) {
        try? handle.respondInput(requestId: requestId, answers: answers.map { UserInputAnswer(questionId: $0.questionId, labels: $0.labels) })
    }

    func queueAction(_ id: String, _ action: QueueAction) {
        switch action {
        case .sendNow: Task { _ = try? await deliver(queued: id, mode: ComposerDelivery.queueRowSend) }
        case .remove: Task { _ = try? await handle.removeQueued(id: id) }
        case .moveUp: _ = try? handle.moveQueuedBy(id: id, delta: -1)
        case .moveDown: _ = try? handle.moveQueuedBy(id: id, delta: 1)
        case .edit: break // Driven by the view: beginEdit / finishEdit.
        }
    }

    /// Hand a queued row to the core in the asked-for mode. Interrupt is the
    /// desktop "Send now": `stop_turn`, then run this row (rows ahead of it
    /// stay queued). Steer never interrupts: text rides into a live turn that
    /// reads mid-turn, attachment rows send now.
    private func deliver(queued id: String, mode: DeliveryMode) async throws -> Bool {
        switch mode {
        case .interrupt: return try await handle.sendQueuedNow(id: id)
        case .steer: return try await handle.deliverQueuedNow(id: id)
        case .queue: return false // already where it belongs
        }
    }

    private var lease: QueueEditLease?
    private var renewal: Task<Void, Never>?
    /// The row as it was when the edit began: the composer only edits its
    /// visible text, the rest (Appshot context, attachment trailer) rides along.
    private var editBase: (raw: String, visible: String)?

    func beginEdit(_ id: String) async -> String? {
        let start = await handle.beginQueuedEdit(id: id, instanceId: UUID().uuidString)
        guard case let .acquired(lease) = start else { return nil }
        self.lease = lease
        renewal?.cancel()
        renewal = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(20))
                guard let self, let lease = self.lease, !Task.isCancelled else { return }
                if await !self.handle.renewQueuedEdit(lease: lease) { return }
            }
        }
        guard let item = handle.composer().queue.first(where: { $0.id == id }) else { return nil }
        editBase = (item.text, item.visibleText)
        return item.visibleText
    }

    func finishEdit(text: String?) async {
        renewal?.cancel()
        let base = editBase
        editBase = nil
        guard let lease else { return }
        self.lease = nil
        var body = text
        if let edited = text, let base {
            // Unchanged: release the row as it was (a commit would drop what
            // the composer never showed).
            body = edited == base.visible ? nil : Self.replacingVisible(in: base.raw, visible: base.visible, with: edited)
        }
        _ = await handle.finishQueuedEdit(lease: lease, action: body == nil ? .cancel : .commit, text: body)
    }

    /// The row's raw text with its visible part replaced, keeping the hidden
    /// context after it. Blank edits stay blank (the host removes the row).
    static func replacingVisible(in raw: String, visible: String, with edited: String) -> String {
        if edited.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || raw == visible { return edited }
        let body = raw.drop(while: \.isWhitespace)
        if body.hasPrefix(visible) { return edited + body.dropFirst(visible.count) }
        // Attachment-only rows show a placeholder: all of the raw text is context.
        return body.isEmpty ? edited : edited + "\n\n" + body
    }

    func retryDelivery() {
        try? handle.retryDelivery()
    }

    func chipMenu(_ id: String) -> UIMenu? {
        guard let row = app?.row(chatId) else { return nil }
        let harness = row.harness ?? "claude-code"
        switch id {
        case "model":
            // The picker sheet takes the tap (see `modelPicker`).
            return nil
        case "effort":
            return UIMenu(title: "Reasoning effort", children: [UIDeferredMenuElement { [weak self] done in
                guard let self else { return done([]) }
                Task { @MainActor in
                    let models = (try? await self.client.listModels(deviceId: self.hostDevice, harness: harness)) ?? fallbackModels(harness: harness)
                    let levels = models.first { $0.id == row.model }?.reasoningLevels ?? models.first?.reasoningLevels ?? []
                    done(levels.map { l in
                        UIAction(title: reasoningLabel(level: l), state: l == row.reasoning ? .on : .off) { [weak self] _ in
                            self?.setConfig { $0.reasoning = l }
                        }
                    })
                }
            }])
        case "pr":
            guard let url = row.pullRequest.flatMap({ URL(string: $0.url) }) else { return nil }
            return UIMenu(title: row.pullRequest?.title ?? "", children: [
                UIAction(title: "Open Pull Request", image: UIImage(systemName: "safari")) { _ in UIApplication.shared.open(url) },
                UIAction(title: "Copy Link", image: UIImage(systemName: "link")) { _ in UIPasteboard.general.url = url },
            ])
        default:
            return nil
        }
    }

    func modelPicker() -> UIViewController? {
        guard let row = app?.row(chatId) else { return nil }
        let harness = row.harness ?? "claude-code"
        let rows: (String) async -> [ModelPickerRow] = { [weak self] id in
            guard let self else { return [] }
            let models = (try? await self.client.listModels(deviceId: self.hostDevice, harness: id)) ?? fallbackModels(harness: id)
            return models.map { ModelPickerRow(id: $0.id, label: $0.label, detail: $0.description) }
        }
        let plan = pickerPlan(for: row)
        let offered = providers(cloud: row.isCloud)
        var tabs = plan.providers.map { id in
            let label = id == harness ? row.harnessLabel ?? HarnessNames.label(id) : offered.first { $0.id == id }?.label ?? HarnessNames.label(id)
            return ModelPickerTab(harness: id, label: label, footer: id == plan.ticked.harness ? nil : plan.footer(for: label)) { await rows(id) }
        }
        #if DEBUG
        // Screenshots: `-all-providers` offers every agent there is.
        if ProcessInfo.processInfo.arguments.contains("-all-providers") {
            tabs = [tabs[0]] + ["claude-code", "codex", "opencode", "cursor", "devin", "grok", "hermes", "fx", "pi", "antigravity", "muse"]
                .filter { $0 != harness }
                .map { id in ModelPickerTab(harness: id, label: HarnessNames.label(id)) { await rows(id) } }
        }
        #endif
        let host = row.isCloud ? (name: "Cloud", symbol: "cloud") : (name: app?.deviceName(hostDevice) ?? "This computer", symbol: "desktopcomputer")
        return ModelPickerViewController.sheet(tabs: tabs, harness: plan.ticked.harness, model: plan.ticked.model, host: host, note: plan.note) { [weak self] pickedHarness, model in
            guard let self, let row = self.app?.row(self.chatId) else { return }
            // Worked out again at the pick: a turn may have started or ended
            // since the sheet opened.
            let plan = self.pickerPlan(for: row)
            let pick = ModelPickerPlan.Pick(harness: pickedHarness, model: model.id)
            if pickedHarness != row.harness ?? harness, plan.effect == .lockedToProvider || plan.effect == .noProviderSwitch { return }
            switch plan.outcome(of: pick, current: self.currentPick(for: row)) {
            case .apply:
                self.setConfig { Self.applyPick(pick, to: &$0) }
            case .park:
                var config = self.client.sessionConfig(chatId: self.chatId) ?? Self.freshConfig(harness: row.harness)
                Self.applyPick(pick, to: &config)
                try? self.client.setSessionNextConfig(chatId: self.chatId, config: config)
            case .withdraw:
                try? self.client.setSessionNextConfig(chatId: self.chatId, config: nil)
            }
            self.refresh()
        }
    }

    /// The picker's offer for `row` as things stand now.
    private func pickerPlan(for row: SessionRow) -> ModelPickerPlan {
        let harness = row.harness ?? "claude-code"
        let pending = pendingConfig.map { ModelPickerPlan.Pick(harness: $0.harness, model: $0.model) }
        let pendingLabel = pendingConfig.map { pending in
            let provider = providers(cloud: row.isCloud).first { $0.id == pending.harness }?.label ?? HarnessNames.label(pending.harness)
            let model = pending.model.map { modelLabel(harness: pending.harness, model: $0) } ?? "default model"
            return ModelPickerPlan.pendingLabel(providerLabel: provider, modelLabel: model)
        }
        return ModelPickerPlan.make(
            current: currentPick(for: row),
            currentLabel: row.harnessLabel ?? HarnessNames.label(harness),
            pending: pending,
            pendingLabel: pendingLabel,
            offered: providers(cloud: row.isCloud).map(\.id),
            hostSwitchesProviders: hostSwitchesProviders,
            hostParksPicks: hostParksPicks,
            turnRunning: turnRunning,
            sendPending: sendPending
        )
    }

    /// The chat's own provider and model. No model of its own: it runs the
    /// default, so that's the one ticked (and the one a re-pick matches).
    private func currentPick(for row: SessionRow) -> ModelPickerPlan.Pick {
        ModelPickerPlan.Pick(harness: row.harness ?? "claude-code", model: row.model ?? defaultModel(for: row)?.id)
    }

    private static func applyPick(_ pick: ModelPickerPlan.Pick, to config: inout ChatConfig) {
        if pick.harness != config.harness {
            config.harness = pick.harness
            // The old provider's effort and options don't carry over.
            config.reasoning = nil
            config.modelOptions = [:]
        }
        config.model = pick.model
    }

    private static func freshConfig(harness: String?) -> ChatConfig {
        ChatConfig(harness: harness ?? "claude-code", model: nil, reasoning: nil, modelOptions: [:], sandbox: .workspaceWrite)
    }

    /// The chat's provider, where it runs: Cloud's account for a Cloud chat,
    /// else the computer hosting it.
    func signInTarget() -> AgentAccountsViewController.Target? {
        guard let row = app?.row(chatId) else { return nil }
        let harness = row.harness ?? "claude-code"
        if row.isCloud {
            return CloudStore.agents.first { $0.harness == harness }.map { .cloud($0) }
        }
        guard !hostDevice.isEmpty, let app else { return nil }
        return .device(id: hostDevice, name: app.deviceName(hostDevice), harness: harness, label: row.harnessLabel ?? HarnessNames.label(harness))
    }

    /// The model a chat without one runs: the host's default for its
    /// provider. The built-in list answers at once; the host's (or Cloud's)
    /// own list replaces it when it arrives.
    private func defaultModel(for row: SessionRow) -> ModelPickerRow? {
        let harness = row.harness ?? "claude-code"
        let key = "\(hostDevice)|\(harness)"
        if defaultModels[key] == nil, let first = fallbackModels(harness: harness).first {
            defaultModels[key] = ModelPickerRow(id: first.id, label: first.label, detail: first.description)
        }
        if !hostDevice.isEmpty, defaultModelsLoading.insert(key).inserted {
            let device = hostDevice
            Task { @MainActor [weak self] in
                guard let self, let first = await self.client.listModels(deviceId: device, harness: harness).first else { return }
                let row = ModelPickerRow(id: first.id, label: first.label, detail: first.description)
                guard self.defaultModels[key] != row else { return }
                self.defaultModels[key] = row
                self.refresh()
            }
        }
        return defaultModels[key]
    }

    /// The providers a chat on this host can move to: Cloud runs Claude
    /// Code and Codex; a computer, the agents it offers.
    private func providers(cloud: Bool) -> [HarnessInfo] {
        // A computer offers what it reports; until it has, only the current
        // provider (a built-in guess could offer one it doesn't have).
        cloud
            ? fallbackHarnesses().filter { AppModel.cloudHarnesses.contains($0.id) }
            : hostHarnesses.filter(\.offered)
    }

    private func setConfig(_ change: (inout ChatConfig) -> Void) {
        var config = client.sessionConfig(chatId: chatId) ?? Self.freshConfig(harness: app?.row(chatId)?.harness)
        change(&config)
        try? client.setSessionConfig(chatId: chatId, config: config)
    }

    func searchFiles(_ query: String) async -> [FileMatch] {
        (try? await client.searchFiles(deviceId: hostDevice, chatId: chatId, spaceId: nil, query: query)) ?? []
    }

    private static let images = NSCache<NSString, UIImage>()

    func image(_ reference: String) async -> UIImage? {
        if let hit = Self.images.object(forKey: reference as NSString) { return hit }
        guard let data = try? await client.readAttachment(deviceId: hostDevice, path: reference),
              let image = await UIImage(data: data)?.byPreparingForDisplay()
        else { return nil }
        Self.images.setObject(image, forKey: reference as NSString)
        return image
    }

    func loadImage(_ reference: String, into view: UIImageView) {
        // Claim the view first: a slower load for a row it used to show
        // must not land on top of this one.
        view.accessibilityIdentifier = reference
        if let hit = Self.images.object(forKey: reference as NSString) {
            view.image = hit
            return
        }
        let device = hostDevice
        let client = self.client
        view.accessibilityIdentifier = reference
        Task.detached(priority: .userInitiated) {
            guard let data = try? await client.readAttachment(deviceId: device, path: reference),
                  let image = UIImage(data: data)?.preparingForDisplay()
            else { return }
            Self.images.setObject(image, forKey: reference as NSString)
            await MainActor.run {
                guard view.accessibilityIdentifier == reference else { return }
                UIView.transition(with: view, duration: 0.2, options: .transitionCrossDissolve) { view.image = image }
            }
        }
    }
}

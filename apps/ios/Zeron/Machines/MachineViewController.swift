// One machine — the phone's shape of the desktop's Machines page. The core
// builds the page (`CoreClient.machinePage`: identity, presence, projects and
// the sessions working or waiting on it) and follows the machine's vitals
// (`MachineMonitor`: `GetHostMetrics` every 2s while visible, history per
// range); this paints them. A Mac also shows a still of its screen, which
// opens the screen viewer. No files or terminal on the phone.

import Charts
import SwiftUI
import UIKit

final class MachineViewController: UIViewController, UICollectionViewDelegate {
    enum Item: Hashable {
        case identity
        case screen
        case note(String)
        case vitals
        case chart
        case project(String)
        case session(String)
        case header(String)
    }

    private let app: AppModel
    let deviceId: String
    private let monitor: MachineMonitor?
    private var collectionView: UICollectionView!
    private var dataSource: UICollectionViewDiffableDataSource<String, Item>!
    private var token: AnyObject?
    private var poll: Task<Void, Never>?
    private var stills: Task<Void, Never>?

    private(set) var page: MachinePageView?
    private(set) var vitals: MachineVitalsView?
    private var chartMetric = "cpu"
    private var screen = ScreenStill.State.idle
    private var headers: [String: String] = [:]
    private var sessionVMs: [String: SessionRowVM] = [:]

    init(app: AppModel, deviceId: String) {
        self.app = app
        self.deviceId = deviceId
        monitor = app.client?.machineMonitor(deviceId: deviceId)
        super.init(nibName: nil, bundle: nil)
    }

    required init?(coder: NSCoder) { fatalError() }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = Palette.background
        navigationItem.largeTitleDisplayMode = .never
        var config = UICollectionLayoutListConfiguration(appearance: .plain)
        config.backgroundColor = .clear
        config.showsSeparators = false
        collectionView = UICollectionView(frame: view.bounds, collectionViewLayout: UICollectionViewCompositionalLayout.list(using: config))
        collectionView.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        collectionView.backgroundColor = .clear
        collectionView.delegate = self
        collectionView.accessibilityIdentifier = "machine"
        view.addSubview(collectionView)

        let hosted = UICollectionView.CellRegistration<UICollectionViewListCell, Item> { [weak self] cell, _, item in
            guard let self else { return }
            cell.contentConfiguration = self.content(for: item)
            cell.backgroundConfiguration = .clear()
        }
        let header = UICollectionView.CellRegistration<UICollectionViewListCell, String> { [weak self] cell, _, id in
            var c = UIListContentConfiguration.header()
            c.text = self?.headers[id]
            c.textProperties.font = Fonts.ui(.sansSemibold, 13)
            c.textProperties.color = Palette.secondary
            c.directionalLayoutMargins = NSDirectionalEdgeInsets(top: 18, leading: 20, bottom: 6, trailing: 20)
            cell.contentConfiguration = c
            cell.backgroundConfiguration = .clear()
        }
        let project = UICollectionView.CellRegistration<UICollectionViewListCell, String> { [weak self] cell, _, id in
            guard let p = self?.page?.projects.first(where: { $0.id == id }) else { return }
            var c = UIListContentConfiguration.subtitleCell()
            c.image = UIImage(systemName: "folder", withConfiguration: UIImage.SymbolConfiguration(pointSize: 15))
            c.imageProperties.tintColor = p.attention.map(Self.tone) ?? Palette.secondary
            c.text = p.name
            c.textProperties.font = Fonts.ui(.sansMedium, 15)
            c.textProperties.color = Palette.text
            c.secondaryText = p.detail
            c.secondaryTextProperties.font = Fonts.ui(.sans, 12.5)
            c.secondaryTextProperties.color = Palette.tertiary
            c.directionalLayoutMargins = NSDirectionalEdgeInsets(top: 8, leading: 20, bottom: 8, trailing: 20)
            cell.contentConfiguration = c
            cell.accessories = [.disclosureIndicator(options: .init(tintColor: Palette.tertiary))]
            cell.accessibilityHint = "Starts a new session in this project"
            var bg = UIBackgroundConfiguration.listCell()
            bg.backgroundColor = .clear
            cell.backgroundConfiguration = bg
        }
        let session = UICollectionView.CellRegistration<SessionCell, String> { [weak self] cell, _, id in
            guard let vm = self?.sessionVMs[id] else { return }
            cell.configure(vm)
        }
        dataSource = UICollectionViewDiffableDataSource(collectionView: collectionView) { cv, path, item in
            switch item {
            case let .header(id): cv.dequeueConfiguredReusableCell(using: header, for: path, item: id)
            case let .project(id): cv.dequeueConfiguredReusableCell(using: project, for: path, item: id)
            case let .session(id): cv.dequeueConfiguredReusableCell(using: session, for: path, item: id)
            default: cv.dequeueConfiguredReusableCell(using: hosted, for: path, item: item)
            }
        }
        token = app.observe { [weak self] in self?.reload() }
        reload()
    }

    override func viewWillAppear(_ animated: Bool) {
        super.viewWillAppear(animated)
        startPolling()
    }

    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        poll?.cancel()
        poll = nil
        stills?.cancel()
        stills = nil
    }

    // MARK: Data

    func reload() {
        page = app.client?.machinePage(deviceId: deviceId)
        title = page?.name ?? "Machine"
        let active = SessionListLook.nested((page?.active ?? []).map(AppModel.vm)) { [app] id in
            app.listedSideChats(of: id)
        }
        sessionVMs = Dictionary(uniqueKeysWithValues: active.map { ($0.id, $0) })
        var s = NSDiffableDataSourceSnapshot<String, Item>()
        guard let page else {
            s.appendSections(["top"])
            s.appendItems([.note("This machine is no longer on your account.")], toSection: "top")
            return apply(s)
        }
        s.appendSections(["top"])
        s.appendItems(page.canShowScreen ? [.identity, .screen] : [.identity], toSection: "top")

        s.appendSections(["vitals"])
        headers["vitals"] = "Vitals"
        var vitalsItems: [Item] = [.header("vitals")]
        if vitals?.tiles.isEmpty ?? true {
            let waiting = monitor == nil ? "Not connected." : "Waiting for the first reading…"
            vitalsItems.append(.note(vitals.map { $0.note ?? "This machine reports no vitals." } ?? waiting))
        } else {
            vitalsItems.append(.vitals)
            if vitals?.series.isEmpty == false { vitalsItems.append(.chart) }
        }
        s.appendItems(vitalsItems, toSection: "vitals")

        s.appendSections(["projects"])
        headers["projects"] = page.projects.isEmpty ? "Projects" : "Projects · \(page.projects.count)"
        s.appendItems([.header("projects")] + (page.projects.isEmpty ? [.note("No projects on this machine.")] : page.projects.map { .project($0.id) }), toSection: "projects")

        s.appendSections(["active"])
        headers["active"] = active.isEmpty ? "Active" : "Active · \(active.count)"
        s.appendItems([.header("active")] + (active.isEmpty ? [.note("Nothing running on this machine.")] : active.map { .session($0.id) }), toSection: "active")
        apply(s)
    }

    private func apply(_ s: NSDiffableDataSourceSnapshot<String, Item>) {
        var s = s
        // Hosted rows read live state: reconfigure them on every pass.
        s.reconfigureItems(s.itemIdentifiers.filter {
            switch $0 {
            case .identity, .screen, .vitals, .chart, .project, .session: true
            default: false
            }
        })
        dataSource.apply(s, animatingDifferences: view.window != nil)
    }

    private func startPolling() {
        guard poll == nil, let monitor else { return }
        poll = Task { @MainActor [weak self] in
            while !Task.isCancelled {
                await monitor.poll()
                guard !Task.isCancelled, let self else { return }
                self.vitals = monitor.vitals()
                self.reload()
                try? await Task.sleep(for: .seconds(2))
            }
        }
        guard stills == nil, page?.canShowScreen == true, let signalling = app.screenSignalling(for: deviceId) else { return }
        let deviceId = deviceId
        stills = Task { @MainActor [weak self] in
            while !Task.isCancelled {
                // Each still is a short host capture: slow, and never while a
                // live share (on screen or in PiP) already owns the screen.
                let sharing = ScreenShareCenter.shared.share?.deviceId == deviceId
                if !sharing, self?.page?.online == true {
                    let state = await ScreenStill.fetch(signalling)
                    guard !Task.isCancelled, let self else { return }
                    if case .failed = state, case .image = self.screen {} else { self.screen = state }
                    self.reload()
                }
                try? await Task.sleep(for: .seconds(30))
            }
        }
    }

    private func setRange(_ range: String) {
        guard let monitor else { return }
        UISelectionFeedbackGenerator().selectionChanged()
        Task { @MainActor [weak self] in
            await monitor.setRange(range: range)
            self?.vitals = monitor.vitals()
            self?.reload()
        }
    }

    // MARK: Cells

    private func content(for item: Item) -> UIContentConfiguration {
        let page = page
        switch item {
        case .identity:
            return UIHostingConfiguration {
                MachineIdentity(name: page?.name ?? "", meta: page?.meta ?? "", symbol: page?.symbol ?? "desktopcomputer",
                                online: page?.online ?? false, sessions: page?.sessionsLabel, version: page?.version)
            }.margins(.horizontal, 16).margins(.vertical, 6)
        case .screen:
            return UIHostingConfiguration {
                ScreenStill(state: page?.online == false ? .offline : screen) { [weak self] in self?.openScreen() }
            }.margins(.horizontal, 16).margins(.vertical, 6)
        case .vitals:
            return UIHostingConfiguration {
                VitalGrid(tiles: vitals?.tiles ?? [], selected: chartMetric) { [weak self] id in
                    guard let self, self.vitals?.series.contains(where: { $0.id == id }) == true else { return }
                    self.chartMetric = id
                    self.reload()
                }
            }.margins(.horizontal, 16).margins(.vertical, 6)
        case .chart:
            let series = vitals?.series ?? []
            let shown = series.first { $0.id == chartMetric } ?? series.first
            return UIHostingConfiguration {
                if let shown {
                    MetricChart(series: shown, range: vitals?.range ?? "5m", ranges: vitals?.ranges ?? []) { [weak self] in self?.setRange($0) }
                }
            }.margins(.horizontal, 16).margins(.vertical, 6)
        case let .note(text):
            var c = UIListContentConfiguration.cell()
            c.text = text
            c.textProperties.font = Fonts.ui(.sans, 13)
            c.textProperties.color = Palette.tertiary
            c.directionalLayoutMargins = NSDirectionalEdgeInsets(top: 8, leading: 20, bottom: 8, trailing: 20)
            return c
        case .project, .session, .header:
            return UIListContentConfiguration.cell()
        }
    }

    static func tone(_ indicator: ChatIndicator) -> UIColor {
        switch indicator {
        case .awaitingInput: StatusTone.input
        case .working: StatusTone.working
        case .errored: Palette.danger
        default: Palette.secondary
        }
    }

    // MARK: Navigation

    func collectionView(_ collectionView: UICollectionView, shouldSelectItemAt indexPath: IndexPath) -> Bool {
        switch dataSource.itemIdentifier(for: indexPath) {
        case .project, .session: true
        default: false
        }
    }

    func collectionView(_ collectionView: UICollectionView, didSelectItemAt indexPath: IndexPath) {
        collectionView.deselectItem(at: indexPath, animated: true)
        // Inside the devices sheet: put the sheet away, then open in the app.
        if let sheet = navigationController?.presentingViewController,
           let router = view.window?.rootViewController as? AppRouter {
            let item = dataSource.itemIdentifier(for: indexPath)
            sheet.dismiss(animated: true) { [app] in
                switch item {
                case let .session(id): router.openSession(id)
                case let .project(id):
                    app.lastDraft.projectId = id
                    app.lastDraft.hostId = nil
                    app.lastDraft.branch = nil
                    router.presentNewSession(prompt: nil)
                default: break
                }
            }
            return
        }
        switch dataSource.itemIdentifier(for: indexPath) {
        case let .session(id):
            if let split = splitViewController as? SplitRootController, !split.isCollapsed {
                split.openSession(id)
            } else if let session = SessionViewController(app: app, chatId: id) {
                navigationController?.pushViewController(session, animated: true)
            } else {
                (tabBarController as? MainTabController)?.showSessionOpenError()
            }
        case let .project(id):
            // A project has no page of its own on the phone: start there.
            app.lastDraft.projectId = id
            app.lastDraft.hostId = nil
            app.lastDraft.branch = nil
            (view.window?.rootViewController as? AppRouter)?.presentNewSession(prompt: nil)
        default:
            break
        }
    }

    private func openScreen() {
        guard page?.online == true else { return }
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        ScreenShareCenter.shared.open(deviceId: deviceId, model: app)
    }
}

// MARK: - Views

private struct MachineIdentity: View {
    let name: String
    let meta: String
    let symbol: String
    let online: Bool
    let sessions: String?
    let version: String?

    var body: some View {
        HStack(spacing: 12) {
            ZStack(alignment: .bottomTrailing) {
                Image(systemName: symbol)
                    .font(.system(size: 17, weight: .medium))
                    .foregroundStyle(Color(Palette.secondary))
                    .frame(width: 40, height: 40)
                    .background(Color(Palette.controlFill), in: RoundedRectangle(cornerRadius: 11))
                Circle()
                    .fill(online ? Color(Palette.success) : Color(Palette.tertiary))
                    .frame(width: 10, height: 10)
                    .overlay(Circle().stroke(Color(Palette.background), lineWidth: 2))
                    .offset(x: 2, y: 2)
            }
            VStack(alignment: .leading, spacing: 2) {
                Text(name).font(Font(Fonts.ui(.sansSemibold, 17))).foregroundStyle(Color(Palette.text)).lineLimit(1)
                Text(meta).font(Font(Fonts.ui(.sans, 12.5))).foregroundStyle(Color(Palette.secondary)).lineLimit(1)
                if let line = [sessions, version.map { "Zeron \($0)" }].compactMap({ $0 }).joined(separator: " · ").nonEmpty {
                    Text(line).font(Font(Fonts.ui(.sans, 12.5))).foregroundStyle(Color(Palette.tertiary)).lineLimit(1)
                }
            }
            Spacer(minLength: 0)
        }
        .accessibilityElement(children: .combine)
    }
}

/// The Mac's screen as a still, tapped to open the live viewer.
struct ScreenStill: View {
    enum State: Equatable {
        case idle
        case offline
        case image(UIImage)
        case failed(title: String?, detail: String)
    }

    let state: State
    let open: () -> Void

    /// One capture, decoded off the main thread.
    static func fetch(_ signalling: ScreenSignalling) async -> State {
        do {
            let still = try await signalling.captureFrame()
            let image = try await Task.detached(priority: .utility) { try H264VideoRenderer.decodeStill(still) }.value
            return .image(UIImage(cgImage: image))
        } catch let RelayError.rpc(message) {
            let failure = ScreenShareFailure(message: message)
            return .failed(title: failure.title, detail: failure.detail)
        } catch {
            return .failed(title: nil, detail: error.localizedDescription)
        }
    }

    var body: some View {
        Button(action: open) {
            ZStack {
                RoundedRectangle(cornerRadius: 12).fill(Color(Palette.controlFill))
                switch state {
                case let .image(image):
                    Image(uiImage: image).resizable().interpolation(.high).aspectRatio(contentMode: .fill)
                case .idle:
                    ProgressView()
                case .offline:
                    caption(nil, "Offline")
                case let .failed(title, detail):
                    caption(title, detail)
                }
            }
            .frame(maxWidth: .infinity)
            .aspectRatio(aspect, contentMode: .fit)
            .clipShape(RoundedRectangle(cornerRadius: 12))
            .overlay(alignment: .bottomTrailing) {
                if case .image = state {
                    Image(systemName: "arrow.up.left.and.arrow.down.right")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(.white)
                        .frame(width: 26, height: 26)
                        .background(.black.opacity(0.45), in: Circle())
                        .padding(8)
                }
            }
        }
        .buttonStyle(.plain)
        .disabled(state == .offline)
        .accessibilityLabel("Open screen")
        .accessibilityIdentifier("machine-screen")
    }

    private var aspect: CGFloat {
        if case let .image(image) = state, image.size.height > 0 { return image.size.width / image.size.height }
        return 16 / 10
    }

    private func caption(_ title: String?, _ detail: String) -> some View {
        VStack(spacing: 4) {
            if let title {
                Text(title).font(Font(Fonts.ui(.sansMedium, 14))).foregroundStyle(Color(Palette.text))
            }
            Text(detail).font(Font(Fonts.ui(.sans, 12))).foregroundStyle(Color(Palette.secondary))
        }
        .multilineTextAlignment(.center)
        .padding(16)
    }
}

/// The reading tiles, two across; a chartable tile picks the chart.
private struct VitalGrid: View {
    let tiles: [VitalView]
    let selected: String
    let pick: (String) -> Void

    var body: some View {
        LazyVGrid(columns: [GridItem(.flexible(), spacing: 8), GridItem(.flexible(), spacing: 8)], spacing: 8) {
            ForEach(tiles, id: \.id) { tile in
                Button { pick(tile.id) } label: { card(tile) }.buttonStyle(.plain)
            }
        }
    }

    private func card(_ tile: VitalView) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(tile.label).font(Font(Fonts.ui(.sansMedium, 11.5))).foregroundStyle(Color(Palette.secondary))
            Text(tile.value).font(Font(Fonts.ui(.sansSemibold, 17))).foregroundStyle(Color(Palette.text)).lineLimit(1).minimumScaleFactor(0.7)
            if let ratio = tile.ratio {
                GeometryReader { geo in
                    ZStack(alignment: .leading) {
                        Capsule().fill(Color(Palette.controlFill))
                        Capsule().fill(Color(Palette.accent)).frame(width: max(3, geo.size.width * CGFloat(ratio)))
                    }
                }
                .frame(height: 4)
            }
            if let detail = tile.detail {
                Text(detail).font(Font(Fonts.ui(.sans, 11.5))).foregroundStyle(Color(Palette.tertiary)).lineLimit(1)
            }
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color(Palette.controlFill).opacity(tile.id == selected ? 1.6 : 0.6), in: RoundedRectangle(cornerRadius: 12))
        .overlay(RoundedRectangle(cornerRadius: 12).stroke(tile.id == selected ? Color(Palette.accent).opacity(0.5) : .clear, lineWidth: 1))
        .accessibilityElement(children: .combine)
    }
}

/// One metric over the window, gaps left open, with the range picker.
private struct MetricChart: View {
    let series: MetricSeriesView
    let range: String
    let ranges: [String]
    let setRange: (String) -> Void

    private struct Point: Identifiable {
        let id: Int
        let date: Date
        let value: Double
        let run: Int
    }

    /// Consecutive answered points share a run; a gap starts a new one.
    private var points: [Point] {
        var out: [Point] = []
        var run = 0
        for (i, p) in series.points.enumerated() {
            guard let v = p.value else { run += 1; continue }
            out.append(Point(id: i, date: Date(timeIntervalSince1970: Double(p.tMs) / 1000), value: Double(v), run: run))
        }
        return out
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .firstTextBaseline) {
                Text(series.label).font(Font(Fonts.ui(.sansMedium, 13))).foregroundStyle(Color(Palette.text))
                if let latest = series.latest {
                    Text(latest).font(Font(Fonts.ui(.sans, 13))).foregroundStyle(Color(Palette.secondary))
                }
                Spacer()
                if !series.isRatio, let peak = series.peak {
                    Text("peak \(peak)").font(Font(Fonts.ui(.sans, 11.5))).foregroundStyle(Color(Palette.tertiary))
                }
            }
            Chart(points) { p in
                AreaMark(x: .value("Time", p.date), y: .value(series.label, p.value), series: .value("run", p.run), stacking: .unstacked)
                    .foregroundStyle(Color(Palette.accent).opacity(0.15))
                LineMark(x: .value("Time", p.date), y: .value(series.label, p.value), series: .value("run", p.run))
                    .foregroundStyle(Color(Palette.accent))
                    .lineStyle(StrokeStyle(lineWidth: 1.5))
            }
            .chartYScale(domain: series.isRatio ? 0...1 : 0...max(points.map(\.value).max() ?? 1, 1))
            .chartYAxis {
                AxisMarks(position: .trailing, values: .automatic(desiredCount: 3)) { value in
                    AxisGridLine().foregroundStyle(Color(Palette.hairline))
                    AxisValueLabel {
                        if series.isRatio, let v = value.as(Double.self) {
                            Text("\(Int((v * 100).rounded()))%")
                        }
                    }
                }
            }
            .chartXAxis {
                AxisMarks(values: .automatic(desiredCount: 4)) { _ in
                    AxisValueLabel(format: range == "24h" ? .dateTime.hour() : .dateTime.hour().minute())
                }
            }
            .frame(height: 140)
            Picker("Range", selection: Binding(get: { range }, set: setRange)) {
                ForEach(ranges, id: \.self) { Text($0).tag($0) }
            }
            .pickerStyle(.segmented)
        }
        .padding(12)
        .background(Color(Palette.controlFill).opacity(0.6), in: RoundedRectangle(cornerRadius: 12))
    }
}

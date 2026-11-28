// One of an Agent's memory files (`ReadAgentMemory` on its host), drawn by
// the transcript's own layout engine so its markdown reads like a reply.

import UIKit

final class AgentMemoryViewController: UIViewController {
    private let app: AppModel
    private let agentId: String
    let path: String
    private lazy var relay = FrameRelay { [weak self] in self?.applyFrame() }
    private lazy var engine = TranscriptView(text: TextEngine.shared, listener: relay)
    private lazy var list = TranscriptListView(engine: engine)
    private let note = UILabel()

    init(app: AppModel, agentId: String, path: String) {
        self.app = app
        self.agentId = agentId
        self.path = path
        super.init(nibName: nil, bundle: nil)
    }

    required init?(coder: NSCoder) { fatalError() }

    deinit {
        engine.close()
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = Palette.background
        title = (path as NSString).lastPathComponent
        navigationItem.largeTitleDisplayMode = .never
        list.frame = view.bounds
        list.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        list.accessibilityIdentifier = "agent-memory-text"
        view.addSubview(list)
        setContentScrollView(list, for: .top)
        note.font = Fonts.ui(.sans, 14)
        note.textColor = Palette.tertiary
        note.numberOfLines = 0
        note.textAlignment = .center
        note.text = "Loading \(path)…"
        note.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(note)
        NSLayoutConstraint.activate([
            note.centerYAnchor.constraint(equalTo: view.safeAreaLayoutGuide.centerYAnchor),
            note.leadingAnchor.constraint(equalTo: view.leadingAnchor, constant: 32),
            note.trailingAnchor.constraint(equalTo: view.trailingAnchor, constant: -32),
        ])
        load()
    }

    private func load() {
        guard let client = app.client else { return }
        let agentId = agentId, path = path
        Task { @MainActor [weak self] in
            do {
                let text = try await client.readAgentMemory(agentId: agentId, path: path)
                self?.show(text)
            } catch {
                self?.note.text = "Couldn't read \(path): \(HostRelay.relayError(error, method: "ReadAgentMemory").localizedDescription)"
            }
        }
    }

    private func show(_ markdown: String) {
        let text = markdown.trimmingCharacters(in: .whitespacesAndNewlines)
        note.text = text.isEmpty ? "\(path) is empty." : nil
        note.isHidden = !text.isEmpty
        engine.setDebugEntries(entries: [DebugEntry(id: "memory", user: false, text: text, streaming: false)], working: false)
    }

    private func applyFrame() {
        list.apply(engine.frame())
    }
}

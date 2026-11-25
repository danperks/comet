// One workspace file from the chat's host: text highlighted by the desktop's
// highlighter, editable when the host says it can take the write back
// (UTF-8, under the edit limit, consistent line endings), saved against the
// hash it was read at so a change on the device is never overwritten; images
// arrive through the host's chunked image read.

import UIKit

@MainActor
final class FilePreviewViewController: UIViewController, UITextViewDelegate, UIScrollViewDelegate {
    private let client: WorkspaceFilesClient
    private(set) var path: String
    private var checkoutId: String?
    private let rootPath: String?
    private var pendingLine: Int?
    var onAddToChat: ((WorkspaceFileRef) -> Void)?

    private var file: WorkspaceFileText?
    /// The text as read (LF-separated), to tell edits apart.
    private var loadedText = ""
    private var textRevision = 0
    private var highlightTask: Task<Void, Never>?
    private var reloadTask: Task<Void, Never>?
    private var saving = false
    private var image: UIImage?
    private var imageMeta = ""
    private var state = State.loading

    private enum State: Equatable {
        case loading
        case text
        case image
        case unavailable(title: String, detail: String?)
    }

    private let textView = UITextView()
    private let imageScroll = UIScrollView()
    private let imageView = UIImageView()
    private let footer = UILabel()
    private let footerBar = UIView()

    private var dirty: Bool { isEditing && textView.text != loadedText }

    init(client: WorkspaceFilesClient, path: String, checkoutId: String?, rootPath: String?, line: Int?) {
        self.client = client
        self.path = path
        self.checkoutId = checkoutId
        self.rootPath = rootPath
        self.pendingLine = line
        super.init(nibName: nil, bundle: nil)
        updateTitle()
    }

    required init?(coder: NSCoder) { fatalError() }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = Palette.background
        navigationItem.largeTitleDisplayMode = .never
        navigationItem.subtitle = WorkspacePath.parent(of: path).flatMap { $0.isEmpty ? nil : $0 }

        textView.translatesAutoresizingMaskIntoConstraints = false
        textView.backgroundColor = .clear
        textView.isEditable = false
        textView.font = Fonts.ui(.mono, 13)
        textView.textColor = Palette.color(.codeText)
        textView.textContainerInset = UIEdgeInsets(top: 12, left: 10, bottom: 24, right: 10)
        textView.autocapitalizationType = .none
        textView.autocorrectionType = .no
        textView.spellCheckingType = .no
        textView.smartQuotesType = .no
        textView.smartDashesType = .no
        textView.smartInsertDeleteType = .no
        textView.dataDetectorTypes = []
        textView.isFindInteractionEnabled = true
        textView.alwaysBounceVertical = true
        textView.keyboardDismissMode = .interactive
        textView.delegate = self
        textView.accessibilityIdentifier = "file-text"
        textView.isHidden = true
        view.addSubview(textView)

        imageScroll.translatesAutoresizingMaskIntoConstraints = false
        imageScroll.delegate = self
        imageScroll.minimumZoomScale = 1
        imageScroll.maximumZoomScale = 8
        imageScroll.showsVerticalScrollIndicator = false
        imageScroll.showsHorizontalScrollIndicator = false
        imageScroll.isHidden = true
        imageView.contentMode = .scaleAspectFit
        imageView.accessibilityIdentifier = "file-image"
        imageScroll.addSubview(imageView)
        let doubleTap = UITapGestureRecognizer(target: self, action: #selector(toggleZoom))
        doubleTap.numberOfTapsRequired = 2
        imageScroll.addGestureRecognizer(doubleTap)
        view.addSubview(imageScroll)

        footerBar.translatesAutoresizingMaskIntoConstraints = false
        footerBar.backgroundColor = Palette.background
        let rule = UIView()
        rule.translatesAutoresizingMaskIntoConstraints = false
        rule.backgroundColor = Palette.hairline
        footer.translatesAutoresizingMaskIntoConstraints = false
        footer.font = Fonts.ui(.sans, 12)
        footer.textColor = Palette.tertiary
        footer.lineBreakMode = .byTruncatingMiddle
        footer.accessibilityIdentifier = "file-meta"
        footerBar.addSubview(rule)
        footerBar.addSubview(footer)
        view.addSubview(footerBar)

        NSLayoutConstraint.activate([
            textView.topAnchor.constraint(equalTo: view.topAnchor),
            textView.leadingAnchor.constraint(equalTo: view.safeAreaLayoutGuide.leadingAnchor),
            textView.trailingAnchor.constraint(equalTo: view.safeAreaLayoutGuide.trailingAnchor),
            textView.bottomAnchor.constraint(equalTo: footerBar.topAnchor),
            imageScroll.topAnchor.constraint(equalTo: view.safeAreaLayoutGuide.topAnchor),
            imageScroll.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            imageScroll.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            imageScroll.bottomAnchor.constraint(equalTo: footerBar.topAnchor),
            footerBar.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            footerBar.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            footerBar.bottomAnchor.constraint(equalTo: view.keyboardLayoutGuide.topAnchor),
            rule.topAnchor.constraint(equalTo: footerBar.topAnchor),
            rule.leadingAnchor.constraint(equalTo: footerBar.leadingAnchor),
            rule.trailingAnchor.constraint(equalTo: footerBar.trailingAnchor),
            rule.heightAnchor.constraint(equalToConstant: 1 / UIScreen.main.scale),
            footer.topAnchor.constraint(equalTo: footerBar.topAnchor, constant: 7),
            footer.bottomAnchor.constraint(equalTo: footerBar.bottomAnchor, constant: -7),
            footer.leadingAnchor.constraint(equalTo: footerBar.safeAreaLayoutGuide.leadingAnchor, constant: 16),
            footer.trailingAnchor.constraint(equalTo: footerBar.safeAreaLayoutGuide.trailingAnchor, constant: -16),
        ])
        view.keyboardLayoutGuide.usesBottomSafeArea = true

        updateChrome()
        load()
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        if state == .image, imageScroll.zoomScale == 1 { layoutImage() }
    }

    // MARK: Loading (ReadWorkspaceFile, ReadWorkspaceImage)

    private func load(keepingOffset: Bool = false) {
        reloadTask?.cancel()
        if !keepingOffset { setState(.loading) }
        let path = path
        let offset = textView.contentOffset
        reloadTask = Task { @MainActor [weak self] in
            guard let self else { return }
            do {
                if workspaceImageExtensions.contains(WorkspacePath.ext(path)) {
                    var checkout = self.checkoutId
                    if checkout == nil { checkout = try await self.client.readFile(path).checkoutId }
                    let (mime, data) = try await self.client.readImage(path, checkoutId: checkout ?? "")
                    guard !Task.isCancelled, path == self.path else { return }
                    guard let image = UIImage(data: data) else {
                        return self.setState(.unavailable(title: "Can\u{2019}t show this image", detail: mime))
                    }
                    self.image = image
                    let kind = mime.split(separator: "/").last.map { $0.uppercased() } ?? "Image"
                    self.imageMeta = "\(kind) · \(Int(image.size.width * image.scale))×\(Int(image.size.height * image.scale)) · \(UInt64(data.count).byteLabel)"
                    self.setState(.image)
                } else {
                    let file = try await self.client.readFile(path)
                    guard !Task.isCancelled, path == self.path else { return }
                    self.show(file)
                    if keepingOffset { self.textView.setContentOffset(offset, animated: false) }
                }
            } catch {
                guard !Task.isCancelled else { return }
                if keepingOffset, self.state == .text { return self.note("Couldn\u{2019}t refresh: \(error.localizedDescription)") }
                self.setState(.unavailable(title: "Couldn\u{2019}t open this file", detail: error.localizedDescription))
            }
        }
    }

    private func show(_ file: WorkspaceFileText) {
        self.file = file
        checkoutId = file.checkoutId
        guard let raw = file.text else {
            let reason = file.readOnlyMessage ?? "No preview"
            return setState(.unavailable(title: reason, detail: file.size.byteLabel))
        }
        let text = raw.replacingOccurrences(of: "\r\n", with: "\n")
        loadedText = text
        textRevision += 1
        textView.attributedText = NSAttributedString(string: text, attributes: baseAttributes)
        setState(.text)
        highlight()
        if let line = pendingLine {
            pendingLine = nil
            DispatchQueue.main.async { [weak self] in self?.go(toLine: line) }
        }
    }

    private var baseAttributes: [NSAttributedString.Key: Any] {
        let paragraph = NSMutableParagraphStyle()
        paragraph.lineHeightMultiple = 1.15
        return [.font: Fonts.ui(.mono, 13), .foregroundColor: Palette.color(.codeText), .paragraphStyle: paragraph]
    }

    private func setState(_ next: State) {
        state = next
        textView.isHidden = next != .text
        imageScroll.isHidden = next != .image
        footerBar.isHidden = next == .loading
        if next == .image, let image {
            imageView.image = image
            imageScroll.zoomScale = 1
            layoutImage()
        }
        setNeedsUpdateContentUnavailableConfiguration()
        updateFooter()
        updateChrome()
    }

    override func updateContentUnavailableConfiguration(using state: UIContentUnavailableConfigurationState) {
        switch self.state {
        case .loading:
            contentUnavailableConfiguration = UIContentUnavailableConfiguration.loading()
        case let .unavailable(title, detail):
            var c = UIContentUnavailableConfiguration.empty()
            c.image = UIImage(systemName: "doc.questionmark")
            c.text = title
            c.secondaryText = detail
            var retry = UIButton.Configuration.bordered()
            retry.title = "Try Again"
            c.button = retry
            c.buttonProperties.primaryAction = UIAction { [weak self] _ in self?.load() }
            contentUnavailableConfiguration = c
        case .text, .image:
            contentUnavailableConfiguration = nil
        }
    }

    // MARK: Highlighting (zeron-syntax, as on desktop)

    private func highlight() {
        highlightTask?.cancel()
        let source = textView.text ?? ""
        let path = path
        let revision = textRevision
        highlightTask = Task { @MainActor [weak self] in
            let spans = await Task.detached(priority: .userInitiated) {
                highlightWorkspaceFile(source: source, path: path)
            }.value
            guard let self, !Task.isCancelled, revision == self.textRevision else { return }
            let storage = self.textView.textStorage
            let full = NSRange(location: 0, length: storage.length)
            storage.beginEditing()
            storage.addAttribute(.foregroundColor, value: Palette.color(.codeText), range: full)
            for span in spans {
                let range = NSRange(location: Int(span.start), length: Int(span.length))
                guard range.upperBound <= storage.length else { continue }
                storage.addAttribute(.foregroundColor, value: Palette.color(span.color), range: range)
            }
            storage.endEditing()
        }
    }

    func textViewDidChange(_ textView: UITextView) {
        textRevision += 1
        updateChrome()
        let revision = textRevision
        highlightTask?.cancel()
        highlightTask = Task { @MainActor [weak self] in
            try? await Task.sleep(for: .milliseconds(350))
            guard let self, !Task.isCancelled, revision == self.textRevision else { return }
            self.highlight()
        }
    }

    // MARK: Chrome

    private func updateTitle() {
        title = WorkspacePath.name(of: path)
    }

    private func updateFooter() {
        switch state {
        case .text:
            guard let file else { return }
            var parts = ["\(lineCount) lines", file.size.byteLabel]
            parts.append(file.encoding == "utf8Bom" ? "UTF-8 BOM" : "UTF-8")
            if let ending = file.lineEnding, ending != "none" { parts.append(ending.uppercased()) }
            if let reason = file.readOnlyMessage { parts.append(reason) }
            footer.text = parts.joined(separator: " · ")
        case .image:
            footer.text = imageMeta
        default:
            footer.text = nil
        }
        footer.textColor = Palette.tertiary
    }

    /// A transient line in the footer (a failed refresh, a change on the device).
    private func note(_ text: String) {
        footer.text = text
        footer.textColor = Palette.warning
    }

    private var lineCount: Int {
        let text = textView.text ?? ""
        guard !text.isEmpty else { return 0 }
        var count = 0
        text.enumerateLines { _, _ in count += 1 }
        return count
    }

    private func updateChrome() {
        guard isViewLoaded else { return }
        if isEditing {
            navigationItem.hidesBackButton = true
            navigationItem.leftBarButtonItem = UIBarButtonItem(systemItem: .cancel, primaryAction: UIAction { [weak self] _ in self?.cancelEditing() })
            let save = UIBarButtonItem(title: "Save", primaryAction: UIAction { [weak self] _ in self?.save() })
            save.style = .prominent
            save.isEnabled = dirty && !saving
            save.accessibilityIdentifier = "file-save"
            navigationItem.rightBarButtonItems = saving ? [UIBarButtonItem(customView: spinner())] : [save]
        } else {
            navigationItem.hidesBackButton = false
            navigationItem.leftBarButtonItem = nil
            let more = UIBarButtonItem(image: UIImage(systemName: "ellipsis"), menu: menu())
            more.accessibilityIdentifier = "file-menu"
            more.accessibilityLabel = "File options"
            var items = [more]
            if state == .text, file?.isEditable == true {
                let edit = UIBarButtonItem(title: "Edit", primaryAction: UIAction { [weak self] _ in self?.setEditing(true, animated: true) })
                edit.accessibilityIdentifier = "file-edit"
                items.append(edit)
            }
            navigationItem.rightBarButtonItems = items
        }
        // An unsaved edit can't be swiped away with the sheet.
        navigationController?.isModalInPresentation = dirty
    }

    private func spinner() -> UIActivityIndicatorView {
        let s = UIActivityIndicatorView(style: .medium)
        s.startAnimating()
        return s
    }

    private func menu() -> UIMenu {
        UIMenu(children: [UIDeferredMenuElement.uncached { [weak self] done in
            guard let self else { return done([]) }
            let ref = WorkspaceFileRef(path: self.path, isDirectory: false)
            var top: [UIMenuElement] = []
            if self.onAddToChat != nil {
                top.append(UIAction(title: "Add to Chat", image: UIImage(systemName: "text.badge.plus")) { [weak self] _ in self?.onAddToChat?(ref) })
            }
            // A host file opened from a transcript link is already absolute.
            if ref.path.hasPrefix("/") {
                top.append(UIAction(title: "Copy Path", image: UIImage(systemName: "doc.on.doc")) { [weak self] _ in
                    self?.copy(ref.path, label: "Copied path")
                })
            } else {
                if let root = self.rootPath {
                    top.append(UIAction(title: "Copy Path", image: UIImage(systemName: "doc.on.doc")) { [weak self] _ in
                        self?.copy(WorkspacePath.join(root, ref.path), label: "Copied path")
                    })
                }
                top.append(UIAction(title: "Copy Relative Path", image: UIImage(systemName: "text.document")) { [weak self] _ in
                    self?.copy(ref.path, label: "Copied path")
                })
            }
            var view: [UIMenuElement] = []
            if self.state == .text {
                view.append(UIAction(title: "Find in File", image: UIImage(systemName: "magnifyingglass")) { [weak self] _ in
                    self?.textView.findInteraction?.presentFindNavigator(showingReplace: false)
                })
                view.append(UIAction(title: "Go to Line…", image: UIImage(systemName: "arrow.down.to.line")) { [weak self] _ in self?.askLine() })
                view.append(UIAction(title: "Copy Contents", image: UIImage(systemName: "doc.on.clipboard")) { [weak self] _ in
                    self?.copy(self?.textView.text ?? "", label: "Copied contents")
                })
            }
            if self.state == .text || self.state == .image {
                view.append(UIAction(title: "Share…", image: UIImage(systemName: "square.and.arrow.up")) { [weak self] _ in self?.share() })
            }
            let reload = UIAction(title: "Reload", image: UIImage(systemName: "arrow.clockwise")) { [weak self] _ in self?.load(keepingOffset: true) }
            done([
                UIMenu(options: .displayInline, children: top),
                UIMenu(options: .displayInline, children: view),
                UIMenu(options: .displayInline, children: [reload]),
            ].filter { !$0.children.isEmpty })
        }])
    }

    // MARK: Editing (WriteWorkspaceFile)

    override func setEditing(_ editing: Bool, animated: Bool) {
        guard editing != isEditing else { return }
        if editing, file?.isEditable != true { return }
        super.setEditing(editing, animated: animated)
        textView.isEditable = editing
        if editing { textView.becomeFirstResponder() } else { textView.resignFirstResponder() }
        updateChrome()
    }

    private func cancelEditing() {
        guard dirty else { return setEditing(false, animated: true) }
        let alert = UIAlertController(title: "Discard changes?", message: "Your edits to \u{201C}\(WorkspacePath.name(of: path))\u{201D} haven\u{2019}t been saved.", preferredStyle: .alert)
        alert.addAction(UIAlertAction(title: "Keep Editing", style: .cancel))
        alert.addAction(UIAlertAction(title: "Discard", style: .destructive) { [weak self] _ in
            guard let self else { return }
            self.textRevision += 1
            self.textView.attributedText = NSAttributedString(string: self.loadedText, attributes: self.baseAttributes)
            self.setEditing(false, animated: true)
            self.highlight()
        })
        present(alert, animated: true)
    }

    private func save() {
        guard let file, dirty, !saving else { return }
        let text = textView.text ?? ""
        saving = true
        updateChrome()
        Task { @MainActor [weak self] in
            guard let self else { return }
            defer {
                self.saving = false
                self.updateChrome()
            }
            do {
                switch try await self.client.writeFile(file, text: text) {
                case let .written(result):
                    var next = file
                    next.contentHash = result.contentHash
                    next.size = result.size
                    next.modifiedAt = result.modifiedAt
                    self.file = next
                    self.loadedText = text
                    self.setEditing(false, animated: true)
                    self.updateFooter()
                    UINotificationFeedbackGenerator().notificationOccurred(.success)
                    Toast.show("Saved", in: self.view.window)
                case let .conflict(reason, _):
                    self.conflict(reason: reason, text: text)
                }
            } catch {
                let alert = UIAlertController(title: "Couldn\u{2019}t Save", message: error.localizedDescription, preferredStyle: .alert)
                alert.addAction(UIAlertAction(title: "OK", style: .default))
                self.present(alert, animated: true)
            }
        }
    }

    /// The file changed on the device since it was read: nothing was written.
    private func conflict(reason: String, text: String) {
        UINotificationFeedbackGenerator().notificationOccurred(.warning)
        let what: String
        switch reason {
        case "deleted": what = "was deleted on the device"
        case "replaced": what = "was replaced on the device"
        case "notRegularFile": what = "is no longer a regular file"
        default: what = "changed on the device"
        }
        let alert = UIAlertController(title: "Not Saved", message: "\u{201C}\(WorkspacePath.name(of: path))\u{201D} \(what) after you opened it, so your edits weren\u{2019}t written.", preferredStyle: .alert)
        alert.addAction(UIAlertAction(title: "Copy My Version", style: .default) { [weak self] _ in self?.copy(text, label: "Copied your version") })
        alert.addAction(UIAlertAction(title: "Discard & Reload", style: .destructive) { [weak self] _ in
            guard let self else { return }
            self.loadedText = self.textView.text
            self.setEditing(false, animated: true)
            self.load()
        })
        alert.addAction(UIAlertAction(title: "Keep Editing", style: .cancel))
        present(alert, animated: true)
    }

    // MARK: Host changes (from the browser's WatchWorkspaceFiles)

    func hostChanged(_ change: WorkspaceFileChange) {
        if change.kind == "renamed", change.oldPath == path {
            return entryMoved(from: path, to: change.path)
        }
        guard change.path == path else { return }
        switch change.kind {
        case "removed":
            note("Deleted on the device")
        default:
            if isEditing {
                if dirty { note("Changed on the device — saving will ask first") }
            } else if state == .text || state == .image {
                load(keepingOffset: true)
            }
        }
    }

    /// The entry (or a folder above it) was renamed or moved.
    func entryMoved(from source: String, to destination: String) {
        guard WorkspacePath.contains(source, path) else { return }
        path = destination + path.dropFirst(source.count)
        updateTitle()
        navigationItem.subtitle = WorkspacePath.parent(of: path).flatMap { $0.isEmpty ? nil : $0 }
        if !isEditing { load(keepingOffset: true) }
    }

    // MARK: Actions

    private func askLine() {
        let alert = UIAlertController(title: "Go to Line", message: "1–\(lineCount)", preferredStyle: .alert)
        alert.addTextField { $0.keyboardType = .numberPad }
        alert.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        alert.addAction(UIAlertAction(title: "Go", style: .default) { [weak self, weak alert] _ in
            guard let text = alert?.textFields?.first?.text, let line = Int(text) else { return }
            self?.go(toLine: line)
        })
        present(alert, animated: true)
    }

    /// Scroll `line` (1-based) into view and flash it, as a content-search
    /// result opens on desktop.
    private func go(toLine line: Int) {
        let ns = (textView.text ?? "") as NSString
        guard ns.length > 0 else { return }
        var range = NSRange(location: 0, length: 0)
        var location = 0
        for _ in 1..<max(1, line) {
            let current = ns.lineRange(for: NSRange(location: location, length: 0))
            guard current.upperBound < ns.length else { break }
            location = current.upperBound
        }
        range = ns.lineRange(for: NSRange(location: location, length: 0))
        textView.layoutIfNeeded()
        textView.scrollRangeToVisible(range)
        if !isEditing {
            let storage = textView.textStorage
            storage.addAttribute(.backgroundColor, value: Palette.accent.withAlphaComponent(0.25), range: range)
            DispatchQueue.main.asyncAfter(deadline: .now() + 2.5) { [weak self] in
                guard let storage = self?.textView.textStorage, range.upperBound <= storage.length else { return }
                storage.removeAttribute(.backgroundColor, range: range)
            }
        }
    }

    private func share() {
        let name = WorkspacePath.name(of: path)
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("shared-files", isDirectory: true).appendingPathComponent(name)
        try? FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try? FileManager.default.removeItem(at: url)
        let item: Any
        if state == .image, let image {
            item = image
        } else if (try? (textView.text ?? "").write(to: url, atomically: true, encoding: .utf8)) != nil {
            item = url
        } else {
            item = textView.text ?? ""
        }
        let sheet = UIActivityViewController(activityItems: [item], applicationActivities: nil)
        sheet.popoverPresentationController?.sourceItem = navigationItem.rightBarButtonItems?.first
        present(sheet, animated: true)
    }

    private func copy(_ text: String, label: String) {
        UIPasteboard.general.string = text
        UINotificationFeedbackGenerator().notificationOccurred(.success)
        Toast.show(label, in: view.window)
    }

    // MARK: Image zoom

    private func layoutImage() {
        guard let image, imageScroll.bounds.width > 0 else { return }
        let bounds = imageScroll.bounds.size
        let scale = min(bounds.width / image.size.width, bounds.height / image.size.height, 4)
        let size = CGSize(width: image.size.width * scale, height: image.size.height * scale)
        imageView.frame = CGRect(origin: .zero, size: size)
        imageScroll.contentSize = size
        centerImage()
    }

    private func centerImage() {
        let bounds = imageScroll.bounds.size
        let content = imageView.frame.size
        imageScroll.contentInset = UIEdgeInsets(top: max(0, (bounds.height - content.height) / 2), left: max(0, (bounds.width - content.width) / 2), bottom: 0, right: 0)
    }

    func viewForZooming(in scrollView: UIScrollView) -> UIView? { scrollView === imageScroll ? imageView : nil }

    func scrollViewDidZoom(_ scrollView: UIScrollView) {
        if scrollView === imageScroll { centerImage() }
    }

    @objc private func toggleZoom(_ g: UITapGestureRecognizer) {
        if imageScroll.zoomScale > 1 {
            imageScroll.setZoomScale(1, animated: true)
        } else {
            let point = g.location(in: imageView)
            let size = CGSize(width: imageScroll.bounds.width / 3, height: imageScroll.bounds.height / 3)
            imageScroll.zoom(to: CGRect(x: point.x - size.width / 2, y: point.y - size.height / 2, width: size.width, height: size.height), animated: true)
        }
    }
}

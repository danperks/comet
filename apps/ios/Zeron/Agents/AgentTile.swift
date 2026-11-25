// An Agent's tile and the picker that sets its icon and colour, like the
// desktop's `shell/agent_look.rs`. The icons are the Solar Linear SVGs in
// `Assets.xcassets/AgentIcons` (template images named `agent-<name>`); the
// list and the colours come from the core (`agentIconNames`,
// `agentTintChoices`), so every client offers the same ones.

import UIKit

/// What a tile draws.
struct AgentLook: Hashable {
    var glyph: AgentGlyph
    /// `0xRRGGBB`; nil draws the neutral tile (or, for an initial, the
    /// Agent's stable tone).
    var tintRgb: UInt32?
    var colorIndex: Int

    init(glyph: AgentGlyph, tintRgb: UInt32?, colorIndex: Int) {
        self.glyph = glyph
        self.tintRgb = tintRgb
        self.colorIndex = colorIndex
    }

    init(_ a: AgentRowView) {
        self.init(glyph: a.glyph, tintRgb: a.tintRgb, colorIndex: AgentLook.colorIndex(a.id))
    }

    /// Stable tone for an Agent without a tint, picked like a project's.
    static func colorIndex(_ agentId: String) -> Int { Int(projectColorIndex(spacePath: "agent:" + agentId)) }

    /// The look a draft shows: `icon`/`tint` as stored, `name` for the initial.
    static func draft(icon: String?, tint: String?, name: String) -> AgentLook {
        let glyph: AgentGlyph = if let icon, agentIconNames().contains(icon) {
            .icon(name: icon)
        } else {
            .initial(letter: ProjectTile.letter(name.isEmpty ? "A" : name))
        }
        let rgb = tint.flatMap { key in agentTintChoices().first { $0.key == key }?.rgb }
        return AgentLook(glyph: glyph, tintRgb: rgb, colorIndex: 0)
    }
}

extension UIColor {
    convenience init(rgb: UInt32, alpha: CGFloat = 1) {
        self.init(red: CGFloat((rgb >> 16) & 0xFF) / 255, green: CGFloat((rgb >> 8) & 0xFF) / 255, blue: CGFloat(rgb & 0xFF) / 255, alpha: alpha)
    }
}

/// A continuous-corner square showing an Agent's look.
final class AgentTileView: UIView {
    private let mark = UIImageView()
    private let label = UILabel()
    private var look: AgentLook?

    override init(frame: CGRect) {
        super.init(frame: frame)
        layer.cornerCurve = .continuous
        clipsToBounds = true
        isUserInteractionEnabled = false
        mark.contentMode = .scaleAspectFit
        label.textAlignment = .center
        addSubview(mark)
        addSubview(label)
        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (view: AgentTileView, _) in
            if let look = view.look { view.configure(look) }
        }
    }

    required init?(coder: NSCoder) { fatalError() }

    func configure(_ look: AgentLook) {
        self.look = look
        let tint = look.tintRgb.map { UIColor(rgb: $0) }
        let tone = Palette.projectDots[look.colorIndex % Palette.projectDots.count]
        switch look.glyph {
        case let .icon(name):
            mark.image = UIImage(named: "agent-\(name)")?.withRenderingMode(.alwaysTemplate)
            mark.tintColor = tint ?? Palette.secondary
            backgroundColor = tint?.withAlphaComponent(0.18) ?? Palette.controlFill
            mark.isHidden = false
            label.isHidden = true
        case let .text(text):
            label.text = text
            label.textColor = Palette.text
            backgroundColor = tint?.withAlphaComponent(0.18) ?? .clear
            mark.isHidden = true
            label.isHidden = false
        case let .initial(letter):
            label.text = letter
            label.textColor = tint ?? tone.withAlphaComponent(0.85)
            backgroundColor = tint?.withAlphaComponent(0.18) ?? tone.withAlphaComponent(0.08)
            mark.isHidden = true
            label.isHidden = false
        }
        setNeedsLayout()
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let side = min(bounds.width, bounds.height)
        layer.cornerRadius = side * 0.2237
        let inset = side * 0.19
        mark.frame = bounds.insetBy(dx: inset, dy: inset)
        label.frame = bounds
        if case .text = look?.glyph {
            label.font = .systemFont(ofSize: side * 0.62)
        } else {
            label.font = Fonts.exact(.monoMedium, side * 0.52)
        }
    }

    /// The tile as an image at `side` points (22 in the session bar, 40 in
    /// the deck). Laid out at that side first: the mark and the letter size
    /// themselves from it. An initial or emoji is a label, which only paints
    /// once the tile is in a window, so the host sits offscreen.
    static func image(_ look: AgentLook, side: CGFloat) -> UIImage {
        let bounds = CGRect(x: 0, y: 0, width: side, height: side)
        let tile = AgentTileView(frame: bounds)
        let style = UITraitCollection.current.userInterfaceStyle
        tile.overrideUserInterfaceStyle = style
        tile.configure(look)
        let scale = UITraitCollection.current.displayScale > 0 ? UITraitCollection.current.displayScale : 3
        let host = UIWindow(frame: CGRect(x: -10_000, y: -10_000, width: side, height: side))
        host.overrideUserInterfaceStyle = style
        host.windowScene = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first
        host.addSubview(tile)
        host.layoutIfNeeded()
        tile.bake(scale: scale)
        let format = UIGraphicsImageRendererFormat()
        format.scale = scale
        format.opaque = false
        let image = UIGraphicsImageRenderer(size: bounds.size, format: format).image { ctx in
            if !tile.drawHierarchy(in: bounds, afterScreenUpdates: true) {
                tile.layer.render(in: ctx.cgContext)
            }
        }.withRenderingMode(.alwaysOriginal)
        host.isHidden = true
        tile.removeFromSuperview()
        return image
    }

    /// Dynamic colours and template icons, baked so `layer.render` keeps them.
    /// A template image renders untinted offscreen.
    private func bake(scale: CGFloat) {
        let traits = traitCollection
        for view in [self, mark, label] as [UIView] {
            view.contentScaleFactor = scale
            view.layer.contentsScale = scale
        }
        if let backgroundColor {
            self.backgroundColor = backgroundColor.resolvedColor(with: traits)
        }
        label.textColor = label.textColor.resolvedColor(with: traits)
        if let image = mark.image {
            let tint = (mark.tintColor ?? Palette.secondary).resolvedColor(with: traits)
            mark.tintColor = tint
            mark.image = image.withTintColor(tint, renderingMode: .alwaysOriginal)
        }
    }
}

/// Colours over a grid of icons. Each tap reports at once (`onPick`); the
/// caller saves or keeps the choice.
final class AgentLookViewController: UICollectionViewController {
    enum Pick { case icon(String?), tint(String?) }

    private enum Item: Hashable {
        case tint(String?)
        case icon(String?)
    }

    private var icon: String?
    private var tint: String?
    private let name: String
    private let onPick: (Pick) -> Void
    private let tints = agentTintChoices()
    private let icons = agentIconNames()

    init(icon: String?, tint: String?, name: String, onPick: @escaping (Pick) -> Void) {
        self.icon = icon
        self.tint = tint
        self.name = name
        self.onPick = onPick
        super.init(collectionViewLayout: Self.layout())
    }

    required init?(coder: NSCoder) { fatalError() }

    private static func layout() -> UICollectionViewLayout {
        UICollectionViewCompositionalLayout { section, _ in
            let side: CGFloat = section == 0 ? 36 : 48
            let item = NSCollectionLayoutItem(layoutSize: .init(widthDimension: .absolute(side), heightDimension: .absolute(side)))
            let group = NSCollectionLayoutGroup.horizontal(layoutSize: .init(widthDimension: .fractionalWidth(1), heightDimension: .absolute(side)), subitems: [item])
            group.interItemSpacing = .flexible(6)
            let s = NSCollectionLayoutSection(group: group)
            s.interGroupSpacing = section == 0 ? 10 : 6
            s.contentInsets = NSDirectionalEdgeInsets(top: 12, leading: 20, bottom: 20, trailing: 20)
            let header = NSCollectionLayoutBoundarySupplementaryItem(layoutSize: .init(widthDimension: .fractionalWidth(1), heightDimension: .absolute(28)), elementKind: UICollectionView.elementKindSectionHeader, alignment: .top)
            header.contentInsets = NSDirectionalEdgeInsets(top: 0, leading: 4, bottom: 0, trailing: 4)
            s.boundarySupplementaryItems = [header]
            return s
        }
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        title = "Icon and Colour"
        collectionView.backgroundColor = Palette.background
        collectionView.accessibilityIdentifier = "agent-look"
        collectionView.register(Cell.self, forCellWithReuseIdentifier: "cell")
        collectionView.register(Header.self, forSupplementaryViewOfKind: UICollectionView.elementKindSectionHeader, withReuseIdentifier: "header")
        if navigationController?.viewControllers.first === self {
            navigationItem.rightBarButtonItem = UIBarButtonItem(systemItem: .done, primaryAction: UIAction { [weak self] _ in
                self?.dismiss(animated: true)
            })
        }
    }

    private func item(_ path: IndexPath) -> Item {
        if path.section == 0 { return .tint(path.item == 0 ? nil : tints[path.item - 1].key) }
        return .icon(path.item == 0 ? nil : icons[path.item - 1])
    }

    override func numberOfSections(in collectionView: UICollectionView) -> Int { 2 }

    override func collectionView(_ collectionView: UICollectionView, numberOfItemsInSection section: Int) -> Int {
        section == 0 ? tints.count + 1 : icons.count + 1
    }

    override func collectionView(_ collectionView: UICollectionView, viewForSupplementaryElementOfKind kind: String, at indexPath: IndexPath) -> UICollectionReusableView {
        let header = collectionView.dequeueReusableSupplementaryView(ofKind: kind, withReuseIdentifier: "header", for: indexPath) as! Header
        header.label.text = indexPath.section == 0 ? "Colour" : "Icon"
        return header
    }

    override func collectionView(_ collectionView: UICollectionView, cellForItemAt indexPath: IndexPath) -> UICollectionViewCell {
        let cell = collectionView.dequeueReusableCell(withReuseIdentifier: "cell", for: indexPath) as! Cell
        let rgb = tint.flatMap { key in tints.first { $0.key == key }?.rgb }
        switch item(indexPath) {
        case let .tint(key):
            let color = key.flatMap { key in tints.first { $0.key == key } }
            cell.swatch(color.map { UIColor(rgb: $0.rgb) }, selected: key == tint)
            cell.accessibilityLabel = color?.label ?? "No colour"
            cell.accessibilityIdentifier = "agent-tint-\(key ?? "none")"
        case let .icon(name):
            let glyph: AgentGlyph = name.map { .icon(name: $0) } ?? .initial(letter: ProjectTile.letter(name ?? (self.name.isEmpty ? "A" : self.name)))
            cell.tile(AgentLook(glyph: glyph, tintRgb: name == icon ? rgb : nil, colorIndex: 0), selected: name == icon)
            cell.accessibilityLabel = name?.replacingOccurrences(of: "-", with: " ") ?? "Initial"
            cell.accessibilityIdentifier = "agent-icon-\(name ?? "none")"
        }
        return cell
    }

    override func collectionView(_ collectionView: UICollectionView, didSelectItemAt indexPath: IndexPath) {
        switch item(indexPath) {
        case let .tint(key):
            tint = key
            onPick(.tint(key))
        case let .icon(name):
            icon = name
            onPick(.icon(name))
        }
        UISelectionFeedbackGenerator().selectionChanged()
        collectionView.reloadData()
    }

    private final class Header: UICollectionReusableView {
        let label = UILabel()
        override init(frame: CGRect) {
            super.init(frame: frame)
            label.font = Fonts.ui(.sansSemibold, 13)
            label.textColor = Palette.secondary
            label.frame = bounds
            label.autoresizingMask = [.flexibleWidth, .flexibleHeight]
            addSubview(label)
        }

        required init?(coder: NSCoder) { fatalError() }
    }

    private final class Cell: UICollectionViewCell {
        private let tileView = AgentTileView()
        private let dot = UIView()
        private let ring = UIView()

        override init(frame: CGRect) {
            super.init(frame: frame)
            ring.layer.cornerCurve = .continuous
            ring.layer.borderWidth = 2
            ring.isUserInteractionEnabled = false
            dot.isUserInteractionEnabled = false
            for v in [tileView, dot, ring] { contentView.addSubview(v) }
            isAccessibilityElement = true
            accessibilityTraits = .button
        }

        required init?(coder: NSCoder) { fatalError() }

        func swatch(_ color: UIColor?, selected: Bool) {
            tileView.isHidden = true
            dot.isHidden = false
            dot.backgroundColor = color ?? Palette.controlFill
            dot.layer.borderWidth = color == nil ? 1.5 : 0
            dot.layer.borderColor = Palette.tertiary.resolvedColor(with: traitCollection).cgColor
            ring.isHidden = !selected
            ring.layer.borderColor = Palette.secondary.cgColor
            accessibilityTraits = selected ? [.button, .selected] : .button
            setNeedsLayout()
        }

        func tile(_ look: AgentLook, selected: Bool) {
            dot.isHidden = true
            tileView.isHidden = false
            tileView.configure(look)
            ring.isHidden = !selected
            ring.layer.borderColor = Palette.secondary.cgColor
            accessibilityTraits = selected ? [.button, .selected] : .button
            setNeedsLayout()
        }

        override func layoutSubviews() {
            super.layoutSubviews()
            let b = contentView.bounds
            ring.frame = b
            if dot.isHidden {
                ring.layer.cornerRadius = b.width * 0.2237 + 3
                tileView.frame = b.insetBy(dx: 5, dy: 5)
            } else {
                ring.layer.cornerRadius = b.width / 2
                dot.frame = b.insetBy(dx: 6, dy: 6)
                dot.layer.cornerRadius = dot.frame.width / 2
            }
        }
    }
}

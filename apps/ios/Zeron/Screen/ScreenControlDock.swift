// A screen share's controls: a handle that lives on an edge of the screen and
// the buttons it slides out. Drag the handle to any edge and it snaps there;
// tap it and the buttons come out away from the edge, in a column on the left
// and right edges and a row on the top and bottom. The handle is always there.

import SwiftUI

enum ScreenDockEdge: String, CaseIterable {
    case left, right, top, bottom

    /// The buttons run along the edge: a column on the sides, a row on the
    /// top and bottom.
    var stacksVertically: Bool { self == .left || self == .right }
}

/// Where the handle sits: an edge, and how far along it.
struct ScreenDockPlacement: Equatable {
    var edge: ScreenDockEdge
    /// `0...1` from the top of a side edge, or the left of the top and bottom.
    var fraction: CGFloat

    /// Under a right thumb, and off the menu bar and the Dock.
    static let initial = ScreenDockPlacement(edge: .right, fraction: 0.5)

    /// The snap: the edge of a `size` area nearest `point`, at the point's
    /// place along it.
    static func nearest(to point: CGPoint, in size: CGSize) -> ScreenDockPlacement {
        guard size.width > 0, size.height > 0 else { return .initial }
        let distances: [(edge: ScreenDockEdge, distance: CGFloat)] = [
            (.left, point.x),
            (.right, size.width - point.x),
            (.top, point.y),
            (.bottom, size.height - point.y),
        ]
        let edge = distances.min { $0.distance < $1.distance }?.edge ?? .right
        let fraction = edge.stacksVertically ? point.y / size.height : point.x / size.width
        return ScreenDockPlacement(edge: edge, fraction: min(max(fraction, 0), 1))
    }
}

/// The dock's geometry inside `container`, the screen's safe area. Everything
/// is laid out from here, so the dock never reaches under a notch, a rounded
/// corner or the home indicator.
struct ScreenDockLayout {
    static let handle: CGFloat = 44
    static let button: CGFloat = 44
    /// Between the dock and the safe area's edge.
    static let margin: CGFloat = 6
    /// Between the handle and its buttons.
    static let gap: CGFloat = 6
    static let padding: CGFloat = 4

    /// How many buttons the dock panel holds: close, keyboard and input mode,
    /// plus the display-mode menu and the monitor switcher when they apply.
    static func buttonCount(hasDisplayModes: Bool, hasMonitorSwitcher: Bool) -> Int {
        3 + (hasDisplayModes ? 1 : 0) + (hasMonitorSwitcher ? 1 : 0)
    }

    var container: CGSize
    var placement: ScreenDockPlacement
    var buttons: Int
    /// A half-folded iPhone Duo's dock lives on the trackpad half, and the
    /// keyboard can leave that less tall than a column of buttons: there a
    /// side edge's buttons come out in a row instead. Off everywhere else.
    var rowWhenShort = false

    /// The buttons are a column: on a side edge, unless `rowWhenShort` and
    /// there is no room for one.
    var stacksVertically: Bool {
        guard placement.edge.stacksVertically else { return false }
        guard rowWhenShort else { return true }
        return panelLength + 2 * Self.margin <= container.height
    }

    private var panelLength: CGFloat { CGFloat(buttons) * Self.button + 2 * Self.padding }

    /// Where the handle's centre may be, snapped or mid-drag.
    func clamp(_ point: CGPoint) -> CGPoint {
        let inset = Self.margin + Self.handle / 2
        return CGPoint(
            x: Self.clamp(point.x, inset, container.width - inset),
            y: Self.clamp(point.y, inset, container.height - inset)
        )
    }

    var handleCenter: CGPoint {
        let inset = Self.margin + Self.handle / 2
        return switch placement.edge {
        case .left: clamp(CGPoint(x: inset, y: placement.fraction * container.height))
        case .right: clamp(CGPoint(x: container.width - inset, y: placement.fraction * container.height))
        case .top: clamp(CGPoint(x: placement.fraction * container.width, y: inset))
        case .bottom: clamp(CGPoint(x: placement.fraction * container.width, y: container.height - inset))
        }
    }

    var panelSize: CGSize {
        let thick = Self.button + 2 * Self.padding
        return stacksVertically
            ? CGSize(width: thick, height: panelLength)
            : CGSize(width: panelLength, height: thick)
    }

    /// The open panel: beside the handle on the side away from the edge,
    /// level with it where there is room and pulled back inside where not.
    var panelCenter: CGPoint {
        let handle = handleCenter
        let size = panelSize
        let away = Self.margin + Self.handle + Self.gap
        let x = Self.clamp(handle.x, Self.margin + size.width / 2, container.width - Self.margin - size.width / 2)
        let y = Self.clamp(handle.y, Self.margin + size.height / 2, container.height - Self.margin - size.height / 2)
        return switch placement.edge {
        case .left: CGPoint(x: away + size.width / 2, y: y)
        case .right: CGPoint(x: container.width - away - size.width / 2, y: y)
        case .top: CGPoint(x: x, y: away + size.height / 2)
        case .bottom: CGPoint(x: x, y: container.height - away - size.height / 2)
        }
    }

    /// `value` held inside `low...high`; the middle when there is no room.
    private static func clamp(_ value: CGFloat, _ low: CGFloat, _ high: CGFloat) -> CGFloat {
        guard low <= high else { return (low + high) / 2 }
        return min(max(value, low), high)
    }
}

/// Where the user left the dock, and whether its buttons were out.
enum ScreenDockPreferences {
    private static let edgeKey = "screenShare.dock.edge"
    private static let fractionKey = "screenShare.dock.fraction"
    private static let expandedKey = "screenShare.dock.expanded"

    static func placement(in defaults: UserDefaults = .standard) -> ScreenDockPlacement {
        guard let edge = defaults.string(forKey: edgeKey).flatMap(ScreenDockEdge.init(rawValue:)),
              let fraction = defaults.object(forKey: fractionKey) as? Double, fraction.isFinite
        else { return .initial }
        return ScreenDockPlacement(edge: edge, fraction: min(max(CGFloat(fraction), 0), 1))
    }

    static func store(_ placement: ScreenDockPlacement, in defaults: UserDefaults = .standard) {
        defaults.set(placement.edge.rawValue, forKey: edgeKey)
        defaults.set(Double(placement.fraction), forKey: fractionKey)
    }

    /// Out until the user tucks them away: a first share shows what there is.
    static func expanded(in defaults: UserDefaults = .standard) -> Bool {
        defaults.object(forKey: expandedKey) as? Bool ?? true
    }

    static func store(expanded: Bool, in defaults: UserDefaults = .standard) {
        defaults.set(expanded, forKey: expandedKey)
    }
}

struct ScreenControlDock: View {
    var keyboardVisible: Bool
    /// Keyboard and input mode only mean something while controlling.
    var controlling: Bool
    var inputMode: ScreenInputMode
    /// The active display mode, when the session has chosen one.
    var displayMode: ScreenDisplayChoice?
    /// Display modes the host supports; the switcher shows when more than one.
    var displayModes: [ScreenDisplayChoice] = []
    /// The mirrored monitor's number and how many the host has, when there is
    /// another to switch to.
    var display: (number: Int, count: Int)?
    /// See `ScreenDockLayout.rowWhenShort`.
    var rowWhenShort = false
    var onClose: () -> Void
    var onToggleKeyboard: () -> Void
    var onToggleInputMode: () -> Void
    var onSelectDisplayMode: (ScreenDisplayChoice) -> Void = { _ in }
    var onNextDisplay: () -> Void

    @State private var placement = ScreenDockPreferences.placement()
    @State private var expanded = ScreenDockPreferences.expanded()
    /// The handle's centre while it is being dragged.
    @State private var dragLocation: CGPoint?
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private static let space = "screen-control-dock"

    private var showsDisplayModeMenu: Bool { displayModes.count > 1 }

    var body: some View {
        GeometryReader { proxy in
            let layout = ScreenDockLayout(
                container: proxy.size,
                placement: placement,
                buttons: ScreenDockLayout.buttonCount(
                    hasDisplayModes: showsDisplayModeMenu,
                    hasMonitorSwitcher: display != nil
                ),
                rowWhenShort: rowWhenShort
            )
            let handleAt = dragLocation.map(layout.clamp) ?? layout.handleCenter
            // Tucked in while it moves: the buttons' side depends on the edge.
            let open = expanded && dragLocation == nil
            ZStack {
                panel(vertical: layout.stacksVertically)
                    .frame(width: layout.panelSize.width, height: layout.panelSize.height)
                    .background(.ultraThinMaterial, in: Capsule())
                    .overlay(Capsule().strokeBorder(.white.opacity(0.12), lineWidth: 0.5))
                    .shadow(color: .black.opacity(0.35), radius: 14, y: 4)
                    .scaleEffect(open ? 1 : 0.5)
                    .opacity(open ? 1 : 0)
                    .position(open ? layout.panelCenter : handleAt)
                    .allowsHitTesting(open)
                    .accessibilityHidden(!open)
                    .animation(spring, value: open)
                handle(layout)
                    .position(handleAt)
            }
            .foregroundStyle(.white)
            .environment(\.colorScheme, .dark)
            .coordinateSpace(name: Self.space)
        }
    }

    private var spring: Animation? { reduceMotion ? nil : .spring(duration: 0.3) }

    @ViewBuilder
    private func panel(vertical: Bool) -> some View {
        let layout = vertical
            ? AnyLayout(VStackLayout(spacing: 0))
            : AnyLayout(HStackLayout(spacing: 0))
        layout {
            Button(action: onClose) {
                icon("xmark")
            }
            .accessibilityLabel("Close Screen Share")
            .accessibilityIdentifier("screen-close")

            Button(action: onToggleKeyboard) {
                icon(keyboardVisible ? "keyboard.chevron.compact.down" : "keyboard")
            }
            .disabled(!controlling)
            .opacity(controlling ? 1 : 0.4)
            .accessibilityLabel(keyboardVisible ? "Hide Remote Keyboard" : "Show Remote Keyboard")
            .accessibilityIdentifier("screen-keyboard")

            Button(action: onToggleInputMode) {
                icon(inputMode == .trackpad ? "cursorarrow" : "hand.tap")
            }
            .disabled(!controlling)
            .opacity(controlling ? 1 : 0.4)
            .accessibilityLabel(inputMode == .trackpad ? "Trackpad Mode" : "Touch Mode")
            .accessibilityHint(
                inputMode == .trackpad
                    ? "Switches to Touch: tap to click where you tap."
                    : "Switches to Trackpad: drag to move the cursor, tap to click."
            )
            .accessibilityIdentifier("screen-input-mode")

            if showsDisplayModeMenu {
                Menu {
                    Picker("Display Mode", selection: Binding(
                        get: { displayMode },
                        set: { if let mode = $0 { onSelectDisplayMode(mode) } }
                    )) {
                        ForEach(displayModes, id: \.self) { mode in
                            Label(mode.title, systemImage: mode.symbolName)
                                .tag(Optional(mode))
                        }
                    }
                } label: {
                    icon("rectangle.on.rectangle")
                        .foregroundStyle(.white)
                }
                .accessibilityLabel("Display Mode")
                .accessibilityIdentifier("screen-display-mode")
            }

            if let display {
                Button(action: onNextDisplay) {
                    HStack(spacing: 2) {
                        Image(systemName: "display.2")
                            .font(.system(size: 14, weight: .medium))
                        Text("\(display.number)")
                            .font(.system(size: 12, weight: .semibold).monospacedDigit())
                    }
                    .frame(width: ScreenDockLayout.button, height: ScreenDockLayout.button)
                    .contentShape(Rectangle())
                }
                .accessibilityLabel("Screen \(display.number) of \(display.count)")
                .accessibilityHint("Shows the next screen on the remote Mac.")
            }
        }
        .padding(ScreenDockLayout.padding)
    }

    private func toggle() {
        withAnimation(spring) { expanded.toggle() }
        ScreenDockPreferences.store(expanded: expanded)
    }

    private func icon(_ name: String) -> some View {
        Image(systemName: name)
            .font(.system(size: 17, weight: .medium))
            .frame(width: ScreenDockLayout.button, height: ScreenDockLayout.button)
            .contentShape(Rectangle())
    }

    /// A chevron that points where the buttons will go: away from the edge to
    /// bring them out, back toward it to tuck them in.
    private func handle(_ layout: ScreenDockLayout) -> some View {
        let outward: Double = switch placement.edge {
        case .left: 0
        case .top: 90
        case .right: 180
        case .bottom: 270
        }
        let open = expanded && dragLocation == nil
        return Image(systemName: "chevron.right")
            .font(.system(size: 14, weight: .bold))
            .rotationEffect(.degrees(outward + (open ? 180 : 0)))
            .frame(width: 36, height: 36)
            .background(.ultraThinMaterial, in: Circle())
            .overlay(Circle().strokeBorder(.white.opacity(0.14), lineWidth: 0.5))
            .shadow(color: .black.opacity(0.35), radius: 8, y: 2)
            .frame(width: ScreenDockLayout.handle, height: ScreenDockLayout.handle)
            .contentShape(Rectangle())
            .onTapGesture(perform: toggle)
            .gesture(
                DragGesture(minimumDistance: 8, coordinateSpace: .named(Self.space))
                    .onChanged { value in
                        dragLocation = value.location
                    }
                    .onEnded { value in
                        // A flick carries it to the edge it was thrown at.
                        let landing = layout.clamp(value.predictedEndLocation)
                        let snapped = ScreenDockPlacement.nearest(to: landing, in: layout.container)
                        withAnimation(spring) {
                            placement = snapped
                            dragLocation = nil
                        }
                        ScreenDockPreferences.store(snapped)
                    }
            )
            .accessibilityElement()
            .accessibilityAddTraits(.isButton)
            .accessibilityLabel("Screen Controls")
            .accessibilityValue(expanded ? "Shown" : "Hidden")
            .accessibilityHint("Shows or hides the controls. Drag to move them to another edge.")
            .accessibilityAction(.default, toggle)
            .accessibilityAction(named: "Move to Next Edge") {
                let edges = ScreenDockEdge.allCases
                let next = edges[((edges.firstIndex(of: placement.edge) ?? 0) + 1) % edges.count]
                placement = ScreenDockPlacement(edge: next, fraction: 0.5)
                ScreenDockPreferences.store(placement)
            }
            .accessibilityIdentifier("screen-dock-handle")
    }
}

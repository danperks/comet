import SwiftUI
import UIKit

enum ScreenKeyboardMode: Equatable {
    case inactive
    case hardware
    case software
}

enum ScreenRemoteKey {
    static let returnKey: UInt16 = 36
    static let tab: UInt16 = 48
    static let space: UInt16 = 49
    static let deleteBackward: UInt16 = 51
    static let escape: UInt16 = 53
    static let deleteForward: UInt16 = 117
    static let left: UInt16 = 123
    static let right: UInt16 = 124
    static let down: UInt16 = 125
    static let up: UInt16 = 126
}

/// One persistent responder handles both hardware and software keyboards.
/// Hardware mode installs a zero-height input view, preserving key commands
/// without putting the system keyboard over the stream.
struct RemoteScreenKeyboard: UIViewRepresentable {
    var mode: ScreenKeyboardMode
    let input: ScreenInputController
    var onDone: () -> Void

    func makeUIView(context: Context) -> RemoteScreenKeyInputView {
        let view = RemoteScreenKeyInputView(input: input)
        view.onDone = onDone
        view.setMode(mode)
        return view
    }

    func updateUIView(_ view: RemoteScreenKeyInputView, context: Context) {
        view.input = input
        view.onDone = onDone
        view.setMode(mode)
    }

    static func dismantleUIView(_ view: RemoteScreenKeyInputView, coordinator: Void) {
        view.setMode(.inactive)
    }
}

/// Bare key sink. There is no text storage, so the system cannot draw
/// spell-check marks, syntax color, or autocorrect over the stream.
/// Software keys arrive as `insertText` / `deleteBackward`. Hardware keys
/// arrive as `UIPress` down/up with a HID usage, sent as real Mac key events.
@MainActor
final class RemoteScreenKeyInputView: UIView, UIKeyInput {
    var input: ScreenInputController
    var onDone: (() -> Void)?

    private var mode: ScreenKeyboardMode = .inactive
    private var modifierRouter = ScreenModifierRouter()
    private var pressDeliveredCharacter = false
    private let hardwareInput = ScreenHardwareInputView()
    private lazy var accessory = makeAccessory()
    /// `UIKeyInput.hasText` only gates whether delete is offered. Nothing is stored.
    var hasText: Bool { true }

    override var canBecomeFirstResponder: Bool { mode != .inactive }

    var autocorrectionType: UITextAutocorrectionType = .no
    var spellCheckingType: UITextSpellCheckingType = .no
    var autocapitalizationType: UITextAutocapitalizationType = .none
    var smartQuotesType: UITextSmartQuotesType = .no
    var smartDashesType: UITextSmartDashesType = .no
    var smartInsertDeleteType: UITextSmartInsertDeleteType = .no
    var keyboardType: UIKeyboardType = .asciiCapable
    var keyboardAppearance: UIKeyboardAppearance = .dark
    var inlinePredictionType: UITextInlinePredictionType {
        get { .no }
        set {}
    }

    init(input: ScreenInputController) {
        self.input = input
        super.init(frame: .zero)
        backgroundColor = .clear
        isOpaque = false
        isAccessibilityElement = false
        accessibilityElementsHidden = true
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("not from a nib") }

    override var editingInteractionConfiguration: UIEditingInteractionConfiguration { .none }

    /// `UIKeyInput` does not make these settable. Hardware mode installs a
    /// zero-height input view so the system keyboard stays down.
    override var inputView: UIView? {
        get { mode == .software ? nil : hardwareInput }
        set {}
    }

    override var inputAccessoryView: UIView? {
        get { mode == .software ? accessory : nil }
        set {}
    }

    /// Hit testing stays enabled so `becomeFirstResponder()` works. The field
    /// is not a touch target.
    override func point(inside point: CGPoint, with event: UIEvent?) -> Bool { false }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        requestFocus()
    }

    func insertText(_ text: String) {
        // A hardware press already sent key down/up for this character.
        guard !pressDeliveredCharacter else {
            pressDeliveredCharacter = false
            return
        }
        let modifiers = modifierRouter.consume()
        send(text, baseModifiers: modifiers)
        accessory.refresh()
    }

    func deleteBackward() {
        input.pressKey(ScreenRemoteKey.deleteBackward, modifiers: modifierRouter.consume())
        accessory.refresh()
    }

    override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        var handled = false
        for press in presses {
            guard let key = press.key, let code = ScreenMacKeyMap.macKeyCode(hid: key.keyCode) else { continue }
            handled = true
            if key.characters.isEmpty == false { pressDeliveredCharacter = true }
            input.key(code, pressed: true, modifiers: key.modifierFlags.screenModifiers)
        }
        if !handled { super.pressesBegan(presses, with: event) }
    }

    override func pressesEnded(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        var handled = false
        for press in presses {
            guard let key = press.key, let code = ScreenMacKeyMap.macKeyCode(hid: key.keyCode) else { continue }
            handled = true
            input.key(code, pressed: false, modifiers: key.modifierFlags.screenModifiers)
        }
        if !handled { super.pressesEnded(presses, with: event) }
    }

    override func pressesCancelled(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        pressesEnded(presses, with: event)
    }

    func setMode(_ mode: ScreenKeyboardMode) {
        guard self.mode != mode else {
            requestFocus()
            return
        }
        self.mode = mode
        switch mode {
        case .inactive:
            modifierRouter.clear()
            if isFirstResponder { resignFirstResponder() }
        case .hardware:
            modifierRouter.clear()
            if isFirstResponder { reloadInputViews() }
            requestFocus()
        case .software:
            if isFirstResponder { reloadInputViews() }
            requestFocus()
        }
        accessory.refresh()
    }

    private func requestFocus() {
        guard mode != .inactive, window != nil, !isFirstResponder else { return }
        DispatchQueue.main.async { [weak self] in
            guard let self, self.mode != .inactive, self.window != nil else { return }
            self.becomeFirstResponder()
        }
    }

    private func send(_ text: String, baseModifiers: ScreenWire.Modifiers) {
        var rejected = false
        for character in text {
            guard let stroke = ScreenMacKeyMap.stroke(for: character) else {
                rejected = true
                continue
            }
            var modifiers = baseModifiers
            if stroke.shift { modifiers.insert(.shift) }
            input.pressKey(stroke.keycode, modifiers: modifiers)
        }
        if rejected {
            UINotificationFeedbackGenerator().notificationOccurred(.warning)
            UIAccessibility.post(notification: .announcement, argument: "Character not sent")
        }
    }

    private func makeAccessory() -> ScreenKeyboardAccessory {
        let view = ScreenKeyboardAccessory()
        view.phase = { [weak self] in self?.modifierRouter.phase($0) ?? .off }
        view.toggle = { [weak self, weak view] modifier in
            self?.modifierRouter.toggle(modifier, now: CACurrentMediaTime())
            view?.refresh()
        }
        view.key = { [weak self, weak view] keycode in
            guard let self else { return }
            self.input.pressKey(keycode, modifiers: self.modifierRouter.consume())
            view?.refresh()
        }
        view.done = { [weak self] in
            self?.onDone?()
        }
        return view
    }
}

@MainActor
private final class ScreenHardwareInputView: UIInputView {
    init() {
        super.init(frame: .zero, inputViewStyle: .keyboard)
        allowsSelfSizing = true
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("not from a nib") }

    override var intrinsicContentSize: CGSize {
        CGSize(width: UIView.noIntrinsicMetric, height: 0)
    }
}

private enum ScreenModifier: CaseIterable {
    case control, option, command, shift
}

private enum ScreenModifierPhase {
    case off, armed, latched
}

private struct ScreenModifierRouter {
    private enum State {
        case armed(TimeInterval), latched
    }

    private var states: [ScreenModifier: State] = [:]
    var isActive: Bool { !states.isEmpty }

    func phase(_ key: ScreenModifier) -> ScreenModifierPhase {
        switch states[key] {
        case nil: .off
        case .armed: .armed
        case .latched: .latched
        }
    }

    mutating func toggle(_ key: ScreenModifier, now: TimeInterval) {
        switch states[key] {
        case nil:
            states[key] = .armed(now)
        case let .armed(since):
            states[key] = now - since <= 0.4 ? .latched : nil
        case .latched:
            states[key] = nil
        }
    }

    mutating func consume() -> ScreenWire.Modifiers {
        var result: ScreenWire.Modifiers = []
        var oneShot: [ScreenModifier] = []
        for (key, state) in states {
            switch key {
            case .control: result.insert(.control)
            case .option: result.insert(.option)
            case .command: result.insert(.command)
            case .shift: result.insert(.shift)
            }
            if case .armed = state { oneShot.append(key) }
        }
        for key in oneShot { states[key] = nil }
        return result
    }

    mutating func clear() {
        states.removeAll()
    }
}

@MainActor
private final class ScreenKeyboardAccessory: UIInputView {
    var phase: ((ScreenModifier) -> ScreenModifierPhase)?
    var toggle: ((ScreenModifier) -> Void)?
    var key: ((UInt16) -> Void)?
    var done: (() -> Void)?

    private let stack = UIStackView()
    private let scroll = UIScrollView()
    private var modifiers: [ScreenModifier: UIButton] = [:]

    init() {
        super.init(frame: CGRect(x: 0, y: 0, width: 0, height: 52), inputViewStyle: .keyboard)
        allowsSelfSizing = true
        backgroundColor = .clear
        let blur = UIVisualEffectView(effect: UIBlurEffect(style: .systemChromeMaterial))
        blur.translatesAutoresizingMaskIntoConstraints = false
        addSubview(blur)
        NSLayoutConstraint.activate([
            blur.leadingAnchor.constraint(equalTo: leadingAnchor),
            blur.trailingAnchor.constraint(equalTo: trailingAnchor),
            blur.topAnchor.constraint(equalTo: topAnchor),
            blur.bottomAnchor.constraint(equalTo: bottomAnchor),
        ])
        setup()
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("not from a nib") }

    override var intrinsicContentSize: CGSize {
        CGSize(width: UIView.noIntrinsicMetric, height: 52)
    }

    func refresh() {
        for (key, button) in modifiers {
            let active = phase?(key) ?? .off
            button.configuration?.baseBackgroundColor = switch active {
            case .off: UIColor.white.withAlphaComponent(0.09)
            case .armed: UIColor.white
            case .latched: UIColor.systemBlue
            }
            button.configuration?.baseForegroundColor = active == .armed ? .black : .white
            button.accessibilityTraits = active == .off ? [] : [.selected]
        }
    }

    private func setup() {
        scroll.translatesAutoresizingMaskIntoConstraints = false
        scroll.showsHorizontalScrollIndicator = false
        addSubview(scroll)
        stack.axis = .horizontal
        stack.spacing = 6
        stack.alignment = .center
        stack.translatesAutoresizingMaskIntoConstraints = false
        scroll.addSubview(stack)
        NSLayoutConstraint.activate([
            scroll.leadingAnchor.constraint(equalTo: safeAreaLayoutGuide.leadingAnchor),
            scroll.trailingAnchor.constraint(equalTo: safeAreaLayoutGuide.trailingAnchor),
            scroll.topAnchor.constraint(equalTo: topAnchor),
            scroll.bottomAnchor.constraint(equalTo: bottomAnchor),
            stack.leadingAnchor.constraint(equalTo: scroll.contentLayoutGuide.leadingAnchor, constant: 8),
            stack.trailingAnchor.constraint(equalTo: scroll.contentLayoutGuide.trailingAnchor, constant: -8),
            stack.topAnchor.constraint(equalTo: scroll.contentLayoutGuide.topAnchor),
            stack.bottomAnchor.constraint(equalTo: scroll.contentLayoutGuide.bottomAnchor),
            stack.heightAnchor.constraint(equalTo: scroll.frameLayoutGuide.heightAnchor),
        ])
        addKey("esc", keycode: ScreenRemoteKey.escape, label: "Escape")
        addKey(nil, image: "arrow.right.to.line", keycode: ScreenRemoteKey.tab, label: "Tab")
        addModifier(.control, image: "control", label: "Control")
        addModifier(.option, image: "option", label: "Option")
        addModifier(.command, image: "command", label: "Command")
        addModifier(.shift, image: "shift", label: "Shift")
        addKey(nil, image: "arrow.left", keycode: ScreenRemoteKey.left, label: "Left arrow")
        addKey(nil, image: "arrow.up", keycode: ScreenRemoteKey.up, label: "Up arrow")
        addKey(nil, image: "arrow.down", keycode: ScreenRemoteKey.down, label: "Down arrow")
        addKey(nil, image: "arrow.right", keycode: ScreenRemoteKey.right, label: "Right arrow")
        let done = button(label: "Hide Keyboard")
        done.configuration?.title = "Done"
        done.configuration?.baseForegroundColor = .systemBlue
        done.addAction(UIAction { [weak self] _ in self?.done?() }, for: .touchUpInside)
        stack.addArrangedSubview(done)
        refresh()
    }

    private func addKey(
        _ title: String?,
        image: String? = nil,
        keycode: UInt16,
        label: String
    ) {
        let button = button(label: label)
        button.configuration?.title = title
        if let image { button.configuration?.image = UIImage(systemName: image) }
        button.addAction(UIAction { [weak self] _ in self?.key?(keycode) }, for: .touchUpInside)
        stack.addArrangedSubview(button)
    }

    private func addModifier(_ modifier: ScreenModifier, image: String, label: String) {
        let button = button(label: label)
        button.configuration?.image = UIImage(systemName: image)
        button.accessibilityHint = "Applies once; tap twice quickly to lock."
        button.addAction(
            UIAction { [weak self] _ in self?.toggle?(modifier) },
            for: .touchUpInside
        )
        stack.addArrangedSubview(button)
        modifiers[modifier] = button
    }

    private func button(label: String) -> UIButton {
        var config = UIButton.Configuration.gray()
        config.cornerStyle = .medium
        config.baseBackgroundColor = UIColor.white.withAlphaComponent(0.09)
        config.baseForegroundColor = .label
        config.contentInsets = NSDirectionalEdgeInsets(top: 8, leading: 10, bottom: 8, trailing: 10)
        let button = UIButton(configuration: config)
        button.accessibilityLabel = label
        button.translatesAutoresizingMaskIntoConstraints = false
        button.widthAnchor.constraint(greaterThanOrEqualToConstant: 44).isActive = true
        button.heightAnchor.constraint(greaterThanOrEqualToConstant: 44).isActive = true
        return button
    }
}

private struct ScreenMacKeyStroke {
    var keycode: UInt16
    var shift: Bool
}

private enum ScreenMacKeyMap {
    static func stroke(for character: Character) -> ScreenMacKeyStroke? {
        if let code = plain[character] {
            return ScreenMacKeyStroke(keycode: code, shift: false)
        }
        if let code = shifted[character] {
            return ScreenMacKeyStroke(keycode: code, shift: true)
        }
        return nil
    }

    /// USB HID usage (what `UIKey.keyCode` reports) to a Mac virtual keycode.
    static func macKeyCode(hid: UIKeyboardHIDUsage) -> UInt16? {
        let raw = Int(hid.rawValue)
        if let letter = hidLetters[raw] { return letter }
        return hidFixed[raw]
    }

    /// HID usage 0x04 is A. Values are Mac virtual keycodes.
    private static let hidLetters: [Int: UInt16] = [
        0x04: 0x00, 0x05: 0x0B, 0x06: 0x08, 0x07: 0x02, 0x08: 0x0E, 0x09: 0x03,
        0x0A: 0x05, 0x0B: 0x04, 0x0C: 0x22, 0x0D: 0x26, 0x0E: 0x28, 0x0F: 0x25,
        0x10: 0x2E, 0x11: 0x2D, 0x12: 0x1F, 0x13: 0x23, 0x14: 0x0C, 0x15: 0x0F,
        0x16: 0x01, 0x17: 0x11, 0x18: 0x20, 0x19: 0x09, 0x1A: 0x0D, 0x1B: 0x07,
        0x1C: 0x10, 0x1D: 0x06,
    ]

    private static let hidFixed: [Int: UInt16] = [
        0x28: ScreenRemoteKey.returnKey, 0x2B: ScreenRemoteKey.tab,
        0x2C: ScreenRemoteKey.space, 0x2A: ScreenRemoteKey.deleteBackward,
        0x29: ScreenRemoteKey.escape, 0x4C: ScreenRemoteKey.deleteForward,
        0x50: ScreenRemoteKey.left, 0x4F: ScreenRemoteKey.right,
        0x51: ScreenRemoteKey.down, 0x52: ScreenRemoteKey.up,
    ]

    private static let plain: [Character: UInt16] = [
        "a": 0x00, "s": 0x01, "d": 0x02, "f": 0x03, "h": 0x04, "g": 0x05,
        "z": 0x06, "x": 0x07, "c": 0x08, "v": 0x09, "b": 0x0B, "q": 0x0C,
        "w": 0x0D, "e": 0x0E, "r": 0x0F, "y": 0x10, "t": 0x11,
        "1": 0x12, "2": 0x13, "3": 0x14, "4": 0x15, "6": 0x16, "5": 0x17,
        "=": 0x18, "9": 0x19, "7": 0x1A, "-": 0x1B, "8": 0x1C, "0": 0x1D,
        "]": 0x1E, "o": 0x1F, "u": 0x20, "[": 0x21, "i": 0x22, "p": 0x23,
        "l": 0x25, "j": 0x26, "'": 0x27, "k": 0x28, ";": 0x29, "\\": 0x2A,
        ",": 0x2B, "/": 0x2C, "n": 0x2D, "m": 0x2E, ".": 0x2F, "`": 0x32,
        " ": ScreenRemoteKey.space, "\n": ScreenRemoteKey.returnKey,
        "\r": ScreenRemoteKey.returnKey, "\t": ScreenRemoteKey.tab,
    ]

    private static let shifted: [Character: UInt16] = {
        let pairs: [(Character, Character)] = [
            ("!", "1"), ("@", "2"), ("#", "3"), ("$", "4"), ("%", "5"),
            ("^", "6"), ("&", "7"), ("*", "8"), ("(", "9"), (")", "0"),
            ("_", "-"), ("+", "="), ("{", "["), ("}", "]"), ("|", "\\"),
            (":", ";"), ("\"", "'"), ("<", ","), (">", "."), ("?", "/"), ("~", "`"),
        ]
        var map: [Character: UInt16] = [:]
        for (shifted, base) in pairs { map[shifted] = plain[base] }
        for letter in "abcdefghijklmnopqrstuvwxyz" {
            map[Character(String(letter).uppercased())] = plain[letter]
        }
        return map
    }()
}

private extension UIKeyModifierFlags {
    var screenModifiers: ScreenWire.Modifiers {
        var result: ScreenWire.Modifiers = []
        if contains(.shift) { result.insert(.shift) }
        if contains(.control) { result.insert(.control) }
        if contains(.alternate) { result.insert(.option) }
        if contains(.command) { result.insert(.command) }
        if contains(.alphaShift) { result.insert(.capsLock) }
        return result
    }
}

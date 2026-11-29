// The prompt a share shows before it starts, when its host could show more
// than one kind of display: a card for each, side by side, with a looping
// picture of what it does. Tap a card, then Continue.
//
// It fills whatever it is given (the screen's safe area, or the near half of
// a half-folded iPhone Duo) and centres itself there. Cards that don't fit
// side by side scroll sideways; a panel too tall for its room scrolls above
// its buttons.

import SwiftUI
import UIKit

struct ScreenDisplayPrompt: View {
    /// The host's name, for the header.
    var deviceName: String?
    /// What the host can do. Shown in the enum's order, whatever this one is.
    var choices: [ScreenDisplayChoice] = ScreenDisplayChoice.allCases
    var onChoose: (ScreenDisplayChoice, _ remember: Bool) -> Void
    /// None of them: close the share.
    var onCancel: () -> Void

    /// The card the user tapped. The first is highlighted until they do.
    @State private var picked: ScreenDisplayChoice?
    @State private var remember = false
    /// The diagrams loop only while there is someone to see them.
    @State private var onScreen = false
    @State private var inForeground = true
    /// Read so the text, sized through `TypeScale`, follows a change.
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize

    var body: some View {
        let offer = ScreenDisplayOffer(choices)
        let selected = offer.selection(picked: picked)
        let _ = dynamicTypeSize
        let typeScale = TypeScale.factor
        GeometryReader { proxy in
            let layout = ScreenDisplayPromptLayout(
                width: proxy.size.width,
                cards: offer.choices.count,
                typeScale: typeScale
            )
            // The whole view's shape, not its safe area's: what a display
            // made for this device would be.
            let insets = proxy.safeAreaInsets
            let viewerAspect = (proxy.size.width + insets.leading + insets.trailing)
                / max(proxy.size.height + insets.top + insets.bottom, 1)
            let content = VStack(alignment: .leading, spacing: 12) {
                header
                cards(offer, selected: selected, layout: layout, viewerAspect: viewerAspect)
                rememberToggle
            }
            ViewThatFits(in: .vertical) {
                panel(layout) {
                    content
                    buttons(selected)
                }
                panel(layout) {
                    ScrollView { content }
                        .scrollBounceBehavior(.basedOnSize)
                    buttons(selected)
                }
            }
            .padding(.vertical, ScreenDisplayPromptLayout.margin)
            .frame(width: proxy.size.width, height: proxy.size.height)
        }
        .sensoryFeedback(.selection, trigger: picked)
        .onAppear { onScreen = true }
        .onDisappear { onScreen = false }
        .onReceive(NotificationCenter.default.publisher(for: UIApplication.didEnterBackgroundNotification)) { _ in
            inForeground = false
        }
        .onReceive(NotificationCenter.default.publisher(for: UIApplication.willEnterForegroundNotification)) { _ in
            inForeground = true
        }
    }

    private func panel(
        _ layout: ScreenDisplayPromptLayout,
        @ViewBuilder content: () -> some View
    ) -> some View {
        VStack(alignment: .leading, spacing: 12, content: content)
            .padding(ScreenDisplayPromptLayout.padding)
            .frame(width: layout.panelWidth)
            .background(Color(Palette.elevated), in: RoundedRectangle(cornerRadius: 20, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: 20, style: .continuous)
                    .strokeBorder(Color(Palette.hairline), lineWidth: 0.5)
            )
    }

    private var header: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text("Choose a display")
                .font(Font(Fonts.ui(.sansMedium, 17)))
                .foregroundStyle(Color(Palette.text))
                .accessibilityAddTraits(.isHeader)
            if let deviceName {
                Text(deviceName)
                    .font(Font(Fonts.ui(.sans, 13)))
                    .foregroundStyle(Color(Palette.secondary))
            }
        }
        .padding(.horizontal, 4)
    }

    @ViewBuilder
    private func cards(
        _ offer: ScreenDisplayOffer,
        selected: ScreenDisplayChoice?,
        layout: ScreenDisplayPromptLayout,
        viewerAspect: CGFloat
    ) -> some View {
        // As tall as the tallest, all of them.
        let row = HStack(alignment: .top, spacing: ScreenDisplayPromptLayout.spacing) {
            ForEach(offer.choices, id: \.self) { choice in
                card(choice, selected: choice == selected, layout: layout, viewerAspect: viewerAspect)
            }
        }
        .fixedSize(horizontal: false, vertical: true)
        if layout.scrolls {
            ScrollView(.horizontal) {
                row.scrollTargetLayout()
            }
            .scrollTargetBehavior(.viewAligned)
            .scrollIndicators(.hidden)
        } else {
            row.frame(maxWidth: .infinity)
        }
    }

    private func card(
        _ choice: ScreenDisplayChoice,
        selected: Bool,
        layout: ScreenDisplayPromptLayout,
        viewerAspect: CGFloat
    ) -> some View {
        let shape = RoundedRectangle(cornerRadius: 14, style: .continuous)
        return Button {
            picked = choice
        } label: {
            VStack(alignment: .leading, spacing: 8) {
                ScreenDisplayDiagram(
                    choice: choice,
                    viewerAspect: viewerAspect,
                    running: onScreen && inForeground
                )
                .frame(width: layout.diagramSize.width, height: layout.diagramSize.height)
                VStack(alignment: .leading, spacing: 2) {
                    Text(choice.title)
                        .font(Font(Fonts.ui(.sansMedium, 14)))
                        .foregroundStyle(Color(Palette.text))
                    Text(choice.detail)
                        .font(Font(Fonts.ui(.sans, 12)))
                        .foregroundStyle(Color(Palette.secondary))
                }
                .multilineTextAlignment(.leading)
                .fixedSize(horizontal: false, vertical: true)
            }
            .padding(ScreenDisplayPromptLayout.cardPadding)
            .frame(width: layout.cardWidth, alignment: .leading)
            .frame(maxHeight: .infinity, alignment: .top)
            .background(Color(selected ? Palette.accentSoft : Palette.background), in: shape)
            .overlay(
                shape.strokeBorder(
                    Color(selected ? Palette.accent : Palette.hairline),
                    lineWidth: selected ? 1.5 : 0.5
                )
            )
            .contentShape(shape)
        }
        .buttonStyle(.plain)
        .accessibilityLabel(choice.spokenName)
        .accessibilityHint(choice.spokenDetail)
        .accessibilityAddTraits(selected ? .isSelected : [])
        .accessibilityIdentifier("screen-display-\(choice.rawValue)")
    }

    private var rememberToggle: some View {
        Toggle(isOn: $remember) {
            Text("Remember for this device")
                .font(Font(Fonts.ui(.sans, 15)))
                .foregroundStyle(Color(Palette.text))
        }
        .tint(Color(Palette.accent))
        .padding(.horizontal, 4)
        .accessibilityIdentifier("screen-display-remember")
    }

    private func buttons(_ selected: ScreenDisplayChoice?) -> some View {
        let shape = RoundedRectangle(cornerRadius: 14, style: .continuous)
        return HStack(spacing: 8) {
            Button(action: onCancel) {
                Text("Cancel")
                    .font(Font(Fonts.ui(.sansMedium, 15)))
                    .foregroundStyle(Color(Palette.text))
                    .frame(maxWidth: .infinity, minHeight: 44)
                    .background(Color(Palette.controlFill), in: shape)
                    .contentShape(shape)
            }
            .accessibilityIdentifier("screen-display-cancel")
            Button {
                if let selected { onChoose(selected, remember) }
            } label: {
                Text("Continue")
                    .font(Font(Fonts.ui(.sansMedium, 15)))
                    .foregroundStyle(.white)
                    .frame(maxWidth: .infinity, minHeight: 44)
                    .background(Color(Palette.accent), in: shape)
                    .contentShape(shape)
            }
            .disabled(selected == nil)
            .opacity(selected == nil ? 0.4 : 1)
            .accessibilityIdentifier("screen-display-continue")
        }
        .buttonStyle(.plain)
    }
}

private extension ScreenDisplayChoice {
    /// "Its" is the host's, named in the header.
    var detail: String {
        switch self {
        case .mirror: "Its screen, as it is."
        case .mirrorFitted: "Its desktop, resized to fit."
        case .newDisplay: "An empty desktop that fits."
        case .appMode: "One app at a time with an iOS-style app dock at the bottom."
        }
    }

    var spokenName: String {
        switch self {
        case .mirror: "Mirror the current display"
        case .mirrorFitted: "Mirror, fitted to this screen"
        case .newDisplay: "New display"
        case .appMode: "App mode"
        }
    }

    /// What the card's picture shows, for someone who can't see it.
    var spokenDetail: String {
        switch self {
        case .mirror:
            "Shows its screen as it is, with bars where the shapes differ."
        case .mirrorFitted:
            "Resizes its desktop, with its windows, menu bar and Dock, to the shape of this screen. "
                + "Its own monitor shows bars while you're connected."
        case .newDisplay:
            "Makes a separate, empty desktop the shape of this screen."
        case .appMode:
            "Shows one Mac app at a time on a display shaped like this screen, "
                + "with an iOS-style app dock at the bottom to switch apps."
        }
    }
}

#Preview("Duo outer screen", traits: .fixedLayout(width: 382, height: 644)) {
    ScreenDisplayPrompt(deviceName: "Studio Mac", onChoose: { _, _ in }, onCancel: {})
        .background(Color(Palette.background))
}

#Preview("Duo inner screen", traits: .fixedLayout(width: 669, height: 951)) {
    ScreenDisplayPrompt(deviceName: "Studio Mac", onChoose: { _, _ in }, onCancel: {})
        .background(Color(Palette.background))
}

#Preview("Duo half folded", traits: .fixedLayout(width: 669, height: 441)) {
    ScreenDisplayPrompt(deviceName: "Studio Mac", onChoose: { _, _ in }, onCancel: {})
        .background(Color(Palette.background))
}

#Preview("Two on offer", traits: .fixedLayout(width: 382, height: 644)) {
    ScreenDisplayPrompt(
        deviceName: "Studio Mac",
        choices: [.newDisplay, .mirror],
        onChoose: { _, _ in },
        onCancel: {}
    )
    .background(Color(Palette.background))
}

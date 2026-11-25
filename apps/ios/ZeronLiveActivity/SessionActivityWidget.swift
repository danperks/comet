// Lock Screen banner + Dynamic Island for running sessions.
//
// The collapsed pill reads left to right like the app does: the Zeron mark on
// the leading edge, then one disc per project with recent activity (its
// monogram in the project's tone) on the trailing edge — so the pill says who
// is running it and what, without spending either side on a number the
// expanded view already gives.
//
// The lock screen banner is that same pill at banner scale: mark, then discs,
// one row tall, and no session titles on a locked screen. Long-pressing the
// island expands to the headline, the machine, and the count.

import ActivityKit
import SwiftUI
import WidgetKit

struct SessionActivityWidget: Widget {
    var body: some WidgetConfiguration {
        ActivityConfiguration(for: SessionActivityAttributes.self) { context in
            LockScreenSessionView(context: context)
                .activityBackgroundTint(Color(uiColor: .secondarySystemBackground))
                .activitySystemActionForegroundColor(.primary)
                .widgetURL(widgetURL(for: context.attributes, state: context.state))
        } dynamicIsland: { context in
            DynamicIsland {
                DynamicIslandExpandedRegion(.leading) {
                    SessionGlyph(state: context.state, glyphSize: 24)
                        .accessibilityLabel(
                            SessionActivityPresentation.statusTitle(for: context.state)
                        )
                }
                DynamicIslandExpandedRegion(.center) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(context.state.displaySessionName)
                            .font(.headline)
                            .lineLimit(1)
                        if !context.state.machineName.isEmpty {
                            Text(context.state.machineName)
                                .font(.caption)
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
                DynamicIslandExpandedRegion(.trailing) {
                    LiveCountBadge(count: context.state.liveCount)
                }
                DynamicIslandExpandedRegion(.bottom) {
                    HStack {
                        Text(SessionActivityPresentation.statusTitle(for: context.state))
                        if let live = SessionActivityPresentation.liveCountLabel(
                            context.state.liveCount
                        ) {
                            Text("·")
                                .foregroundStyle(.tertiary)
                            Text(live)
                                .foregroundStyle(.secondary)
                        }
                        Spacer()
                        Text(SessionActivityPresentation.brand)
                            .foregroundStyle(.secondary)
                    }
                    .font(.caption)
                    .lineLimit(1)
                }
            } compactLeading: {
                ZeronActivityMark(color: .white)
                    .frame(width: 13, height: 15)
                    .accessibilityLabel(SessionActivityPresentation.brand)
            } compactTrailing: {
                // One disc per project with recent activity. Falls back to the
                // session glyph while nothing has a project, so the pill is
                // never left with an empty trailing edge.
                SpaceCluster(
                    state: context.state,
                    diameter: 17,
                    limit: SessionActivityPresentation.maxCompactSpaces
                )
                    .accessibilityLabel(
                        SessionActivityPresentation.collapsedAccessibilityLabel(
                            for: context.state
                        )
                    )
            } minimal: {
                // Minimal is a single disc, so the leading project stands in
                // for the cluster.
                if let space = context.state.activeSpaces.first {
                    SpaceDisc(space: space, diameter: 18)
                        .accessibilityLabel(
                            SessionActivityPresentation.collapsedAccessibilityLabel(
                                for: context.state
                            )
                        )
                } else {
                    SessionGlyph(state: context.state, glyphSize: 18)
                        .accessibilityLabel(
                            SessionActivityPresentation.collapsedAccessibilityLabel(
                                for: context.state
                            )
                        )
                }
            }
            .widgetURL(widgetURL(for: context.attributes, state: context.state))
        }
    }
}

private struct LiveCountBadge: View {
    let count: Int

    var body: some View {
        if let label = SessionActivityPresentation.compactLiveCount(count) {
            HStack(spacing: 4) {
                Image(systemName: "sparkles")
                    .font(.caption2)
                Text(label)
                    .font(.subheadline.weight(.semibold).monospacedDigit())
            }
            .foregroundStyle(.primary)
            .padding(.horizontal, 8)
            .padding(.vertical, 4)
            .background(.quaternary, in: Capsule())
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(SessionActivityPresentation.liveCountLabel(count) ?? "")
        }
    }
}

private struct SessionGlyph: View {
    let state: SessionActivityAttributes.ContentState
    var glyphSize: CGFloat

    var body: some View {
        Image(systemName: glyphName(state))
            .font(.system(size: glyphSize * 0.85, weight: .semibold))
            .foregroundStyle(statusColor(state.status))
    }
}

/// One project with recent activity, drawn as the app's project tile: its
/// initial in the project's tone on a wash of the same tone.
private struct SpaceDisc: View {
    let space: SessionActivitySpace
    var diameter: CGFloat
    /// What the gap between overlapping discs is cut out of — the island's
    /// black, or the banner's tinted background.
    var ringColor: Color = .black
    /// The island is always dark; the banner follows the appearance.
    var onIsland = true

    var body: some View {
        let tone = onIsland
            ? ZeronProjectTone.darkColor(space.colorIndex)
            : ZeronProjectTone.color(space.colorIndex)
        ZStack {
            Circle().fill(onIsland ? Color.black : ringColor)
            Circle().fill(tone.opacity(onIsland ? 0.28 : 0.16))
            Text(space.initial)
                .font(.system(size: diameter * 0.5, weight: .semibold, design: .monospaced))
                .foregroundStyle(tone)
        }
        .frame(width: diameter, height: diameter)
        .clipShape(Circle())
        // The ring reads as the gap between overlapping discs, nothing more:
        // the cluster is a list of projects, and the expanded view is where
        // their states are spelled out.
        .overlay(
            Circle().strokeBorder(ringColor, lineWidth: diameter * 0.09)
        )
    }
}

/// The cluster both surfaces are built from: up to `limit` discs, most urgent
/// first and overlapping so they still fit beside the camera.
private struct SpaceCluster: View {
    let state: SessionActivityAttributes.ContentState
    var diameter: CGFloat
    var limit: Int
    var ringColor: Color = .black
    var onIsland = true

    var body: some View {
        let spaces = Array(state.activeSpaces.prefix(limit))
        if spaces.isEmpty {
            SessionGlyph(state: state, glyphSize: diameter)
        } else {
            HStack(spacing: -diameter * 0.34) {
                ForEach(Array(spaces.enumerated()), id: \.element.id) { index, space in
                    SpaceDisc(space: space, diameter: diameter, ringColor: ringColor, onIsland: onIsland)
                        // Leading disc on top, so the most urgent project is
                        // the one that is never clipped.
                        .zIndex(Double(spaces.count - index))
                }
            }
        }
    }
}

/// The lock screen banner: the Zeron mark, then the projects, on one row.
///
/// This is deliberately the pill's layout at banner scale rather than a second
/// design — the two are the same activity, and the phone shows whichever the
/// hardware gives it. The banner's advantage is width, not vocabulary, so it
/// spends it on more discs and a bigger disc, not on words.
private struct LockScreenSessionView: View {
    let context: ActivityViewContext<SessionActivityAttributes>

    /// Big enough to read a monogram on a locked screen, small enough that
    /// the banner stays a single row of chrome.
    private let diameter: CGFloat = 30

    var body: some View {
        HStack(spacing: 12) {
            ZeronActivityMark()
                .frame(width: 17, height: 19)
            Spacer(minLength: 8)
            trailing
        }
        .padding(.horizontal, 18)
        .padding(.vertical, 14)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(
            SessionActivityPresentation.lockScreenAccessibilityLabel(for: context.state)
        )
    }

    /// The discs, or — before any session has a project — what the discs
    /// would have stood for. The pill falls back to a glyph here; the banner
    /// has room to say it.
    @ViewBuilder private var trailing: some View {
        if context.state.activeSpaces.isEmpty {
            HStack(spacing: 8) {
                Text(SessionActivityPresentation.statusTitle(for: context.state))
                    .font(.subheadline.weight(.medium))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                SessionGlyph(state: context.state, glyphSize: 20)
            }
        } else {
            HStack(spacing: 8) {
                SpaceCluster(
                    state: context.state,
                    diameter: diameter,
                    limit: SessionActivityPresentation.maxLockScreenSpaces,
                    ringColor: Color(uiColor: .secondarySystemBackground),
                    onIsland: false
                )
                if hiddenSpaces > 0 {
                    Text("+\(hiddenSpaces)")
                        .font(.subheadline.weight(.semibold).monospacedDigit())
                        .foregroundStyle(.secondary)
                }
            }
        }
    }

    private var hiddenSpaces: Int {
        SessionActivityPresentation.hiddenSpaceCount(
            shown: min(
                context.state.activeSpaces.count,
                SessionActivityPresentation.maxLockScreenSpaces
            ),
            total: context.state.activeSpaceCount
        )
    }
}

/// A single-session activity opens its chat; anything else opens the app.
private func widgetURL(
    for attributes: SessionActivityAttributes,
    state: SessionActivityAttributes.ContentState
) -> URL? {
    SessionActivityPresentation.tapChatId(for: state, sessionID: attributes.sessionID)
        .flatMap { ZeronDeepLink.url(chatId: $0) }
}

private func glyphName(_ state: SessionActivityAttributes.ContentState) -> String {
    switch state.status {
    case .working, .awaitingInput:
        SessionActivityPresentation.harnessSymbol(state.harnessID)
    case .hostOffline:
        "desktopcomputer.trianglebadge.exclamationmark"
    }
}

private func statusColor(_ status: SessionActivityStatus) -> Color {
    switch status {
    case .working:
        .primary
    case .awaitingInput, .hostOffline:
        .orange
    }
}

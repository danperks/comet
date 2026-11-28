// Home-screen widget: the sessions that want the user, most urgent first.
// Reads the snapshot the app writes into the App Group (SessionsWidgetStore);
// each row opens its chat through `zeron://open/chat/<id>`.

import SwiftUI
import WidgetKit

struct SessionsWidget: Widget {
    var body: some WidgetConfiguration {
        StaticConfiguration(kind: SessionsWidgetSnapshot.widgetKind, provider: SessionsProvider()) { entry in
            SessionsWidgetView(entry: entry)
                .containerBackground(.fill.tertiary, for: .widget)
        }
        .configurationDisplayName("Sessions")
        .description("Sessions that are working or waiting for you.")
        .supportedFamilies([.systemSmall, .systemMedium, .systemLarge])
    }
}

struct SessionsEntry: TimelineEntry {
    var date: Date
    /// Nil until the app has written one (or after sign-out).
    var snapshot: SessionsWidgetSnapshot?

    static let placeholder = SessionsEntry(
        date: .now,
        snapshot: SessionsWidgetSnapshot.make([
            .init(id: "a", title: "Fix the login redirect", initial: "Z", colorIndex: 1, status: .awaiting, updatedAt: .now),
            .init(id: "b", title: "Bump dependencies", initial: "E", colorIndex: 5, status: .working, updatedAt: .now),
            .init(id: "c", title: "Write release notes", initial: "D", colorIndex: 2, status: .done, updatedAt: .now),
        ])
    )
}

struct SessionsProvider: TimelineProvider {
    func placeholder(in context: Context) -> SessionsEntry {
        .placeholder
    }

    func getSnapshot(in context: Context, completion: @escaping (SessionsEntry) -> Void) {
        completion(context.isPreview ? .placeholder : current())
    }

    /// The app reloads the timeline when its sessions change; the periodic
    /// refresh only re-renders the relative times.
    func getTimeline(in context: Context, completion: @escaping (Timeline<SessionsEntry>) -> Void) {
        completion(Timeline(entries: [current()], policy: .after(.now.addingTimeInterval(15 * 60))))
    }

    private func current() -> SessionsEntry {
        SessionsEntry(date: .now, snapshot: SessionsWidgetStore.shared.load())
    }
}

struct SessionsWidgetView: View {
    let entry: SessionsEntry
    @Environment(\.widgetFamily) private var family

    var body: some View {
        if let snapshot = entry.snapshot {
            switch family {
            case .systemSmall: small(snapshot)
            default: list(snapshot, rows: family == .systemLarge ? SessionsWidgetSnapshot.limit : 3)
            }
        } else {
            VStack(alignment: .leading, spacing: 8) {
                ZeronActivityMark()
                    .frame(width: 18, height: 21)
                Spacer(minLength: 0)
                Text("Open Zeron to see your sessions.")
                    .font(.subheadline.weight(.medium))
                    .foregroundStyle(.secondary)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        }
    }

    private func small(_ snapshot: SessionsWidgetSnapshot) -> some View {
        let top = snapshot.sessions.first
        return VStack(alignment: .leading, spacing: 6) {
            Header(snapshot: snapshot)
            Spacer(minLength: 0)
            if let top {
                ProjectMonogram(initial: top.initial, colorIndex: top.colorIndex, side: 22)
                Text(top.title)
                    .font(.subheadline.weight(.semibold))
                    .lineLimit(2)
                    .privacySensitive()
                StatusLine(session: top)
            } else {
                Text("Nothing running")
                    .font(.subheadline.weight(.medium))
                    .foregroundStyle(.secondary)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .widgetURL(top.flatMap { ZeronDeepLink.url(chatId: $0.id) })
    }

    private func list(_ snapshot: SessionsWidgetSnapshot, rows: Int) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Header(snapshot: snapshot)
            if snapshot.sessions.isEmpty {
                Spacer(minLength: 0)
                Text("Nothing running")
                    .font(.subheadline.weight(.medium))
                    .foregroundStyle(.secondary)
            }
            ForEach(snapshot.sessions.prefix(rows)) { session in
                if let url = ZeronDeepLink.url(chatId: session.id) {
                    Link(destination: url) { SessionRow(session: session) }
                } else {
                    SessionRow(session: session)
                }
            }
            Spacer(minLength: 0)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
    }
}

private struct Header: View {
    let snapshot: SessionsWidgetSnapshot

    var body: some View {
        HStack(spacing: 6) {
            ZeronActivityMark()
                .frame(width: 11, height: 13)
            Text(SessionActivityPresentation.brand)
                .font(.caption.weight(.semibold))
            Spacer(minLength: 4)
            if let live = SessionActivityPresentation.liveCountLabel(snapshot.liveCount) {
                Text(live)
                    .font(.caption.weight(.medium).monospacedDigit())
                    .foregroundStyle(snapshot.awaitingCount > 0 ? .orange : .secondary)
            }
        }
    }
}

private struct SessionRow: View {
    let session: SessionsWidgetSnapshot.Session

    var body: some View {
        HStack(spacing: 8) {
            ProjectMonogram(initial: session.initial, colorIndex: session.colorIndex, side: 22)
            VStack(alignment: .leading, spacing: 1) {
                Text(session.title)
                    .font(.subheadline.weight(.medium))
                    .lineLimit(1)
                    .privacySensitive()
                StatusLine(session: session)
            }
            Spacer(minLength: 0)
        }
    }
}

private struct StatusLine: View {
    let session: SessionsWidgetSnapshot.Session

    var body: some View {
        HStack(spacing: 4) {
            if let title = session.status.title {
                Circle()
                    .fill(color)
                    .frame(width: 6, height: 6)
                Text(title)
                Text("·").foregroundStyle(.tertiary)
            }
            Text(session.updatedAt, format: .relative(presentation: .numeric, unitsStyle: .abbreviated))
        }
        .font(.caption2)
        .foregroundStyle(.secondary)
        .lineLimit(1)
    }

    private var color: Color {
        switch session.status {
        case .awaiting, .errored: .orange
        case .working: .green
        case .done, .idle: .secondary
        }
    }
}

/// The app's project tile (`ProjectTile`): the letter in the project's tone
/// on a wash of it.
private struct ProjectMonogram: View {
    let initial: String
    let colorIndex: Int
    var side: CGFloat

    var body: some View {
        let tone = ZeronProjectTone.color(colorIndex)
        Text(initial)
            .font(.system(size: side * 0.55, weight: .medium, design: .monospaced))
            .foregroundStyle(tone.opacity(0.85))
            .frame(width: side, height: side)
            .background(tone.opacity(0.12), in: RoundedRectangle(cornerRadius: side * 3 / 13, style: .continuous))
    }
}

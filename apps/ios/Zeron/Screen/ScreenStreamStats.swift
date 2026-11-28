import SwiftUI

/// How the stream is doing, measured from the frames arriving. The viewer
/// shows it as a coloured dot.
struct ScreenStreamStats: Equatable {
    var megabitsPerSecond: Double
    var framesPerSecond: Double

    var color: Color {
        if framesPerSecond >= 22 { return .green }
        if framesPerSecond >= 12 { return .yellow }
        return .red
    }
}

struct ScreenStreamStatsAccumulator {
    private struct Sample {
        var at: TimeInterval
        var bytes: Int
    }

    private var samples: [Sample] = []

    mutating func record(bytes: Int, at: TimeInterval) -> ScreenStreamStats? {
        guard bytes >= 0, at.isFinite else { return nil }
        samples.append(Sample(at: at, bytes: bytes))
        samples.removeAll { $0.at < at - 2 }
        guard let first = samples.first, let last = samples.last,
              samples.count > 1, last.at - first.at >= 0.25
        else { return nil }
        let span = last.at - first.at
        let bytes = samples.dropFirst().reduce(0) { $0 + $1.bytes }
        return ScreenStreamStats(
            megabitsPerSecond: Double(bytes) * 8 / span / 1_000_000,
            framesPerSecond: Double(samples.count - 1) / span
        )
    }

    mutating func reset() {
        samples.removeAll()
    }
}

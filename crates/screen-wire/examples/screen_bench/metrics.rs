//! What a run records and how it becomes the numbers in the table.

use crate::net::MS;

/// Raw observations from one simulated session.
#[derive(Debug, Clone, Default)]
pub struct Recorder {
    /// Capture time of every frame with new content, in capture order.
    pub captured: Vec<u64>,
    /// `(capture_us, display_us)` for every fresh frame the viewer showed.
    pub displayed: Vec<(u64, u64)>,
    /// From the viewer asking for a keyframe to the next one completing.
    pub keyframe_recoveries: Vec<u64>,
    /// ABR target over time, starting with the initial rate at 0.
    pub abr: Vec<(u64, u32)>,
    pub frames_transmitted: u64,
    /// Fragments of every frame the send task started on.
    pub fragments_built: u64,
    /// Video fragments that actually left the host.
    pub fragments_sent: u64,
    pub frame_payload_bytes: u64,
    pub fragment_header_bytes: u64,
    pub wire_bytes: u64,
    pub delivered_bytes: u64,
    pub keyframes_sent: u64,
    pub keyframe_requests: u64,
    /// Requests the host's keyframe gate answered with nothing new.
    pub keyframe_requests_coalesced: u64,
    pub send_dropped_frames: u64,
    /// Frames the send task held back because the viewer could not decode
    /// them (its reference chain was broken).
    pub chain_skipped: u64,
    /// Frames replaced in the host's latest-wins slot before being sent.
    pub slot_overwritten: u64,
    pub suppressed_deltas: u64,
    pub retransmits: u64,
}

#[derive(Debug, Clone, Default)]
pub struct Summary {
    pub header_overhead_pct: f64,
    pub wire_overhead_pct: f64,
    pub fragments_per_frame: f64,
    pub ttff_ms: Option<f64>,
    pub latency_p50_ms: f64,
    pub latency_p95_ms: f64,
    pub latency_p99_ms: f64,
    pub delivered_fps: f64,
    pub source_fps: f64,
    pub interval_jitter_p95_ms: f64,
    pub stalls_over_100ms: usize,
    pub max_freeze_ms: f64,
    pub delivered_mbps: f64,
    pub abr_mean_mbps: f64,
    pub abr_final_mbps: f64,
    /// Worst time for the ABR target to fall under the link rate after a
    /// start or rate step. `None` means it never got there.
    pub abr_fit_ms: Option<f64>,
    /// After the link rate rises with the target under half of it: time
    /// until the target reaches half (`Some(None)` = never). `None` when no
    /// such step happened.
    pub abr_upshift_ms: Option<Option<f64>>,
    pub keyframe_recovery_count: usize,
    pub keyframe_recovery_avg_ms: f64,
    pub keyframe_recovery_max_ms: f64,
    pub dropped_pct: f64,
}

pub const STALL_THRESHOLD_US: u64 = 100 * MS;
/// Frames captured this close to the end may still be in flight.
const TAIL_GRACE_US: u64 = 500 * MS;

pub fn summarize(rec: &Recorder, duration_us: u64, rate_steps: &[(u64, u64)]) -> Summary {
    let secs = duration_us as f64 / 1e6;
    let mut latencies: Vec<f64> = rec
        .displayed
        .iter()
        .map(|(captured, shown)| (shown - captured) as f64 / 1e3)
        .collect();
    latencies.sort_by(f64::total_cmp);
    let p50 = percentile(&latencies, 50.0);
    let freezes = freezes(
        &rec.captured,
        &rec.displayed,
        duration_us,
        (p50 * 1e3) as u64,
    );
    let mut jitter = interval_jitter(&rec.displayed);
    jitter.sort_by(f64::total_cmp);
    let recoveries: Vec<f64> = rec
        .keyframe_recoveries
        .iter()
        .map(|us| *us as f64 / 1e3)
        .collect();
    let counted_capture = rec
        .captured
        .iter()
        .filter(|c| **c + TAIL_GRACE_US <= duration_us)
        .count();
    let counted_display = rec
        .displayed
        .iter()
        .filter(|(c, _)| *c + TAIL_GRACE_US <= duration_us)
        .count();
    let (fit, upshift) = abr_fit(&rec.abr, rate_steps, duration_us);
    Summary {
        header_overhead_pct: ratio_pct(rec.fragment_header_bytes, rec.frame_payload_bytes),
        wire_overhead_pct: ratio_pct(
            rec.wire_bytes.saturating_sub(rec.frame_payload_bytes),
            rec.frame_payload_bytes,
        ),
        fragments_per_frame: if rec.frames_transmitted == 0 {
            0.0
        } else {
            rec.fragments_built as f64 / rec.frames_transmitted as f64
        },
        ttff_ms: rec.displayed.first().map(|(_, shown)| *shown as f64 / 1e3),
        latency_p50_ms: p50,
        latency_p95_ms: percentile(&latencies, 95.0),
        latency_p99_ms: percentile(&latencies, 99.0),
        delivered_fps: rec.displayed.len() as f64 / secs,
        source_fps: rec.captured.len() as f64 / secs,
        interval_jitter_p95_ms: percentile(&jitter, 95.0),
        stalls_over_100ms: freezes.iter().filter(|f| **f > STALL_THRESHOLD_US).count(),
        max_freeze_ms: freezes.iter().copied().max().unwrap_or(0) as f64 / 1e3,
        delivered_mbps: rec.delivered_bytes as f64 * 8.0 / secs / 1e6,
        abr_mean_mbps: time_weighted_mean(&rec.abr, duration_us) / 1e6,
        abr_final_mbps: rec.abr.last().map_or(0.0, |(_, bps)| f64::from(*bps) / 1e6),
        abr_fit_ms: fit.map(|us| us as f64 / 1e3),
        abr_upshift_ms: upshift.map(|up| up.map(|us| us as f64 / 1e3)),
        keyframe_recovery_count: recoveries.len(),
        keyframe_recovery_avg_ms: if recoveries.is_empty() {
            0.0
        } else {
            recoveries.iter().sum::<f64>() / recoveries.len() as f64
        },
        keyframe_recovery_max_ms: recoveries.iter().copied().fold(0.0, f64::max),
        dropped_pct: if counted_capture == 0 {
            0.0
        } else {
            100.0 * (counted_capture.saturating_sub(counted_display)) as f64
                / counted_capture as f64
        },
    }
}

fn ratio_pct(part: u64, whole: u64) -> f64 {
    if whole == 0 {
        0.0
    } else {
        100.0 * part as f64 / whole as f64
    }
}

/// Nearest-rank percentile of an ascending slice; 0 when empty.
pub fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

/// How long the viewer showed stale content beyond the pipeline's normal
/// latency. Between two shown frames A and B, the screen is stale from the
/// moment the next captured change after A *should* have been on screen
/// (its capture time + `baseline_us`) until B appears. An idle screen
/// therefore does not count as a freeze, and neither does steady latency.
pub fn freezes(
    captured: &[u64],
    displayed: &[(u64, u64)],
    end_us: u64,
    baseline_us: u64,
) -> Vec<u64> {
    let mut out = Vec::new();
    let next_change_after = |capture: u64| {
        let index = captured.partition_point(|c| *c <= capture);
        captured.get(index).copied()
    };
    for pair in displayed.windows(2) {
        let ((captured_a, shown_a), (_, shown_b)) = (pair[0], pair[1]);
        if let Some(next) = next_change_after(captured_a) {
            let due = shown_a.max(next + baseline_us);
            out.push(shown_b.saturating_sub(due));
        }
    }
    // A stream that dies before the end still froze.
    if let Some(&(captured_last, shown_last)) = displayed.last()
        && let Some(next) = next_change_after(captured_last)
        && next + TAIL_GRACE_US <= end_us
    {
        out.push(end_us.saturating_sub(shown_last.max(next + baseline_us)));
    }
    out
}

/// |Δdisplay − Δcapture| between consecutive shown frames, in ms: how much
/// the network bent the cadence the screen was captured at.
pub fn interval_jitter(displayed: &[(u64, u64)]) -> Vec<f64> {
    displayed
        .windows(2)
        .map(|w| {
            let capture_gap = w[1].0 as f64 - w[0].0 as f64;
            let display_gap = w[1].1 as f64 - w[0].1 as f64;
            (display_gap - capture_gap).abs() / 1e3
        })
        .collect()
}

fn time_weighted_mean(timeline: &[(u64, u32)], end_us: u64) -> f64 {
    if timeline.is_empty() || end_us == 0 {
        return 0.0;
    }
    let mut total = 0.0;
    for (i, (at, bps)) in timeline.iter().enumerate() {
        let until = timeline
            .get(i + 1)
            .map_or(end_us, |(next, _)| *next)
            .min(end_us);
        total += f64::from(*bps) * until.saturating_sub(*at) as f64;
    }
    total / end_us as f64
}

fn target_at(timeline: &[(u64, u32)], at: u64) -> u32 {
    timeline
        .iter()
        .rev()
        .find(|(t, _)| *t <= at)
        .or(timeline.first())
        .map_or(0, |(_, bps)| *bps)
}

/// `(downshift, upshift)` convergence. Downshift: for each rate segment
/// that starts with the target above the link rate, time until it is at or
/// below it (the worst segment wins; `None` if one never converges).
/// Upshift: for segments where the link rate rose and the target sat under
/// half of it, time until the target reaches half.
#[allow(clippy::type_complexity)]
pub fn abr_fit(
    timeline: &[(u64, u32)],
    steps: &[(u64, u64)],
    end_us: u64,
) -> (Option<u64>, Option<Option<u64>>) {
    let mut down = Some(0_u64);
    let mut up = None;
    for (i, &(start, rate)) in steps.iter().enumerate() {
        let stop = steps.get(i + 1).map_or(end_us, |(next, _)| *next);
        let first_time = |pred: &dyn Fn(u32) -> bool| {
            if pred(target_at(timeline, start)) {
                return Some(0);
            }
            timeline
                .iter()
                .find(|(t, bps)| *t > start && *t < stop && pred(*bps))
                .map(|(t, _)| t - start)
        };
        if u64::from(target_at(timeline, start)) > rate {
            down = match (down, first_time(&|bps| u64::from(bps) <= rate)) {
                (Some(worst), Some(t)) => Some(worst.max(t)),
                _ => None,
            };
        }
        if i > 0 && rate > steps[i - 1].1 && u64::from(target_at(timeline, start)) * 2 < rate {
            up = Some(first_time(&|bps| u64::from(bps) * 2 >= rate));
        }
    }
    (down, up)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: u64 = 16_667;

    fn steady(frames: u64, latency: u64) -> (Vec<u64>, Vec<(u64, u64)>) {
        let captured: Vec<u64> = (0..frames).map(|i| i * FRAME).collect();
        let displayed = captured.iter().map(|c| (*c, c + latency)).collect();
        (captured, displayed)
    }

    #[test]
    fn percentile_is_nearest_rank() {
        let data: Vec<f64> = (1..=100).map(f64::from).collect();
        assert_eq!(percentile(&data, 50.0), 50.0);
        assert_eq!(percentile(&data, 95.0), 95.0);
        assert_eq!(percentile(&data, 99.0), 99.0);
        assert_eq!(percentile(&data, 100.0), 100.0);
        assert_eq!(percentile(&[], 50.0), 0.0);
        assert_eq!(percentile(&[7.0], 99.0), 7.0);
    }

    #[test]
    fn steady_stream_has_no_stalls_or_jitter() {
        let (captured, displayed) = steady(600, 80 * MS);
        let f = freezes(&captured, &displayed, 10_000_000, 80 * MS);
        assert!(f.iter().all(|us| *us <= FRAME), "{:?}", f.iter().max());
        assert!(interval_jitter(&displayed).iter().all(|j| *j < 0.01));
    }

    #[test]
    fn missing_frames_register_as_one_freeze() {
        let (captured, mut displayed) = steady(600, 50 * MS);
        // Frames 100..=129 (500 ms) never show.
        displayed.retain(|(c, _)| !(100 * FRAME..130 * FRAME).contains(c));
        let f = freezes(&captured, &displayed, 10_000_000, 50 * MS);
        let stalls: Vec<u64> = f
            .into_iter()
            .filter(|us| *us > STALL_THRESHOLD_US)
            .collect();
        assert_eq!(stalls.len(), 1);
        assert!((500 * MS..=520 * MS).contains(&stalls[0]), "{stalls:?}");
    }

    #[test]
    fn idle_screen_is_not_a_freeze() {
        // Two changes 3 s apart, both shown promptly.
        let captured = vec![0, 3_000_000];
        let displayed = vec![(0, 40 * MS), (3_000_000, 3_000_000 + 40 * MS)];
        let f = freezes(&captured, &displayed, 4_000_000, 40 * MS);
        assert_eq!(f, vec![0]);
    }

    #[test]
    fn dead_stream_freezes_until_the_end() {
        let (captured, displayed) = steady(600, 50 * MS);
        let f = freezes(&captured, &displayed[..300], 10_000_000, 50 * MS);
        let max = *f.iter().max().unwrap();
        assert!(max > 4_900 * MS, "{max}");
    }

    #[test]
    fn summary_counts_drops_and_overhead() {
        let (captured, mut displayed) = steady(600, 50 * MS);
        displayed.truncate(540);
        let rec = Recorder {
            captured,
            displayed,
            abr: vec![(0, 4_000_000)],
            frames_transmitted: 100,
            fragments_built: 250,
            frame_payload_bytes: 1_000_000,
            fragment_header_bytes: 20_000,
            wire_bytes: 1_100_000,
            ..Recorder::default()
        };
        let s = summarize(&rec, 10_000_000, &[(0, 10_000_000)]);
        assert!((s.header_overhead_pct - 2.0).abs() < 1e-9);
        assert!((s.wire_overhead_pct - 10.0).abs() < 1e-9);
        assert!((s.fragments_per_frame - 2.5).abs() < 1e-9);
        assert!((s.delivered_fps - 54.0).abs() < 1e-9);
        assert!((s.source_fps - 60.0).abs() < 1e-9);
        // 60 of the 570 frames outside the tail grace never showed.
        assert!(
            (s.dropped_pct - 100.0 * 30.0 / 570.0).abs() < 0.01,
            "{}",
            s.dropped_pct
        );
        assert_eq!(s.latency_p50_ms, 50.0);
        assert_eq!(s.ttff_ms, Some(50.0));
        assert!((s.abr_mean_mbps - 4.0).abs() < 1e-9);
    }

    #[test]
    fn abr_fit_tracks_downshift_and_upshift() {
        let steps = [
            (0, 15_000_000),
            (4_000_000, 1_500_000),
            (8_000_000, 10_000_000),
        ];
        let timeline = [
            (0, 12_000_000),
            (5_000_000, 8_000_000),
            (6_000_000, 1_400_000),
            (9_500_000, 6_000_000),
        ];
        let (down, up) = abr_fit(&timeline, &steps, 12_000_000);
        assert_eq!(down, Some(2_000_000));
        assert_eq!(up, Some(Some(1_500_000)));
        // A floor above the link rate never converges.
        let stuck = [(0, 3_000_000)];
        assert_eq!(abr_fit(&stuck, &[(0, 1_200_000)], 5_000_000).0, None);
    }
}

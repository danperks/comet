//! Adaptive bitrate driven by receiver, renderer, transport, and capture
//! pressure. The controller reacts quickly to congestion and probes upward
//! conservatively after sustained clean intervals.

use std::time::Duration;

use crate::Feedback;

const DECREASE_PERCENT: u32 = 75;
const SEVERE_DECREASE_PERCENT: u32 = 50;
/// Probe step by how many probes in a row have succeeded.
const PROBE_PERCENTS: [u32; 4] = [8, 12, 18, 25];
const MIN_INCREASE_BPS: u32 = 150_000;
const HEALTHY_REPORTS_TO_PROBE: u8 = 3;
const HEALTHY_REPORTS_TO_REPROBE: u8 = 1;
const CONGESTED_REPORTS_TO_DECREASE: u8 = 2;
const DOWNSHIFT_COOLDOWN: Duration = Duration::from_secs(1);
const UPSHIFT_COOLDOWN: Duration = Duration::from_secs(1);
const FEEDBACK_TIMEOUT: Duration = Duration::from_secs(3);
/// Random loss costs whole frames at high fragment counts; only this much is
/// tolerated as "healthy" so probing does not stop on every lossy radio.
const HEALTHY_LOSS_PERCENT: u64 = 5;
/// Queueing delay is RTT above the path's floor. The floor follows drops
/// immediately and creeps up 1/16 of the gap per report, so a long-lived
/// standing queue is still visible for several seconds.
const RTT_FLOOR_RISE_DIVISOR: u32 = 16;
const QUEUE_DELAY_MIN_MICROS: u32 = 60_000;
const SEVERE_QUEUE_DELAY_MIN_MICROS: u32 = 200_000;
const SEVERE_RTT_MICROS: u32 = 600_000;
/// Shares start here, not at the tier's nominal rate, so the first IDR fits
/// a slow link, then double per healthy report until the first sign of
/// congestion (about 3 s from 2 to 12 Mbps on a clean link).
pub const ABR_STARTUP_BPS: u32 = 2_000_000;
const STARTUP_INCREASE_PERCENT: u32 = 100;

/// Low enough that a 1.2 Mbps cellular link still fits video plus its
/// keyframes; realtime encoders stay legible at this rate for screen content.
pub const ABR_FLOOR_BPS: u32 = 350_000;
const ABR_CEILING_BPS: u32 = 30_000_000;

#[derive(Debug, Clone, Copy)]
pub struct AbrSettings {
    pub min_bps: u32,
    pub max_bps: u32,
}

impl AbrSettings {
    /// The range a share whose capture tier nominally runs at `nominal_bps`
    /// may move in: down to the floor, up to twice nominal.
    #[must_use]
    pub fn for_nominal(nominal_bps: u32) -> Self {
        Self {
            min_bps: ABR_FLOOR_BPS,
            max_bps: nominal_bps
                .saturating_mul(2)
                .clamp(nominal_bps, ABR_CEILING_BPS),
        }
    }
}

impl Default for AbrSettings {
    fn default() -> Self {
        Self {
            min_bps: ABR_FLOOR_BPS,
            max_bps: ABR_CEILING_BPS,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BitrateChangeReason {
    ReceiverLoss,
    SendPressure,
    CapturePressure,
    DecodePressure,
    RenderPressure,
    ReceiverStall,
    HighDecodeLatency,
    HighRtt,
    FeedbackTimeout,
    HealthyProbe,
}

impl BitrateChangeReason {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReceiverLoss => "receiver loss",
            Self::SendPressure => "transport send pressure",
            Self::CapturePressure => "capture queue pressure",
            Self::DecodePressure => "viewer decode pressure",
            Self::RenderPressure => "viewer render pressure",
            Self::ReceiverStall => "receiver reassembly stall",
            Self::HighDecodeLatency => "viewer decode latency",
            Self::HighRtt => "elevated RTT",
            Self::FeedbackTimeout => "receiver feedback timeout",
            Self::HealthyProbe => "healthy upward probe",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AbrSignals {
    pub completed_frames: u64,
    pub dropped_frames: u64,
    pub stale_fragments: u64,
    pub inflight_frames: u32,
    pub decode_dropped: u64,
    pub render_dropped: u64,
    pub queue_dropped: u64,
    pub send_dropped_frames: u64,
    pub capture_dropped_frames: u64,
    pub decode_latency_micros: u32,
    pub rtt_micros: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BitrateUpdate {
    pub previous_bps: u32,
    pub bps: u32,
    pub reason: BitrateChangeReason,
    pub signals: AbrSignals,
}

#[derive(Debug)]
pub struct AbrController {
    settings: AbrSettings,
    current_bps: u32,
    last_feedback_at: Duration,
    last_stale_action_at: Option<Duration>,
    cooldown_until: Duration,
    last_report_id: Option<u64>,
    has_feedback: bool,
    healthy_reports: u8,
    congested_reports: u8,
    probe_streak: u8,
    /// The rate startup doubles towards; `None` once it is reached or the
    /// link pushed back.
    startup_target: Option<u32>,
    rtt_floor_micros: Option<u32>,
    sent_non_keyframes: u64,
    send_dropped_frames: u64,
    capture_dropped_frames: u64,
}

impl AbrController {
    /// `target_bps` is where a clean link should end up; the controller
    /// starts at no more than [`ABR_STARTUP_BPS`] and ramps there.
    #[must_use]
    pub fn new(target_bps: u32, settings: AbrSettings) -> Self {
        let target_bps = target_bps.clamp(settings.min_bps, settings.max_bps);
        Self {
            current_bps: target_bps.min(ABR_STARTUP_BPS.max(settings.min_bps)),
            startup_target: Some(target_bps),
            settings,
            last_feedback_at: Duration::ZERO,
            last_stale_action_at: None,
            cooldown_until: Duration::ZERO,
            last_report_id: None,
            has_feedback: false,
            healthy_reports: 0,
            congested_reports: 0,
            probe_streak: 0,
            rtt_floor_micros: None,
            sent_non_keyframes: 0,
            send_dropped_frames: 0,
            capture_dropped_frames: 0,
        }
    }

    /// Picks up at `bps` without the startup ramp: a restarted capture on a
    /// link whose rate is already known.
    #[must_use]
    pub fn resume(bps: u32, settings: AbrSettings) -> Self {
        let mut abr = Self::new(bps, settings);
        abr.current_bps = bps.clamp(settings.min_bps, settings.max_bps);
        abr.startup_target = None;
        abr
    }

    #[must_use]
    pub fn current_bps(&self) -> u32 {
        self.current_bps
    }

    /// Record one attempted frame send. Keyframes are excluded from pressure:
    /// an IDR legitimately bursts into many datagrams.
    pub fn record_frame_send(&mut self, keyframe: bool, dropped_fragments: usize) {
        if keyframe {
            return;
        }
        self.sent_non_keyframes = self.sent_non_keyframes.saturating_add(1);
        if dropped_fragments > 0 {
            self.send_dropped_frames = self.send_dropped_frames.saturating_add(1);
        }
    }

    /// Frames a viewer's send task never got to: the latest-wins slot
    /// replaced them while it was still busy with an earlier frame.
    pub fn record_skipped_frames(&mut self, frames: u64) {
        self.sent_non_keyframes = self.sent_non_keyframes.saturating_add(frames);
        self.send_dropped_frames = self.send_dropped_frames.saturating_add(frames);
    }

    pub fn record_capture_drops(&mut self, dropped_frames: u64) {
        self.capture_dropped_frames = self.capture_dropped_frames.saturating_add(dropped_frames);
    }

    /// Digest one receiver interval. Reports contain interval deltas, while
    /// `report_id` suppresses replay/reordering for upgraded viewers.
    pub fn on_feedback(&mut self, feedback: &Feedback, now: Duration) -> Option<BitrateUpdate> {
        if feedback.report_id != 0 {
            if self
                .last_report_id
                .is_some_and(|previous| feedback.report_id <= previous)
            {
                return None;
            }
            self.last_report_id = Some(feedback.report_id);
        }
        self.has_feedback = true;
        self.last_feedback_at = now;
        self.last_stale_action_at = None;

        let sender = self.take_sender_signals();
        let signals = AbrSignals {
            completed_frames: u64::from(feedback.frames_complete),
            dropped_frames: u64::from(feedback.frames_dropped),
            stale_fragments: u64::from(feedback.stale_fragments),
            inflight_frames: feedback.inflight_frames,
            decode_dropped: u64::from(feedback.decode_dropped),
            render_dropped: u64::from(feedback.render_dropped),
            queue_dropped: u64::from(feedback.queue_dropped),
            send_dropped_frames: sender.send_dropped_frames,
            capture_dropped_frames: sender.capture_dropped_frames,
            decode_latency_micros: feedback.decode_latency_micros,
            rtt_micros: feedback.rtt_micros,
        };

        let total_frames = signals
            .completed_frames
            .saturating_add(signals.dropped_frames);
        let receiver_loss = signals.dropped_frames >= 2
            && percent_at_least(signals.dropped_frames, total_frames, 10);
        let severe_receiver_loss = signals.dropped_frames >= 3
            && percent_at_least(signals.dropped_frames, total_frames, 25);
        let send_pressure = sender.send_dropped_frames >= 2;
        let severe_send_pressure = sender.send_dropped_frames >= 4;
        let capture_pressure = sender.capture_dropped_frames >= 2;
        let severe_capture_pressure = sender.capture_dropped_frames >= 4;
        let decode_drops = signals.decode_dropped.saturating_add(signals.queue_dropped);
        let decode_pressure = decode_drops >= 2;
        let severe_decode_pressure = decode_drops >= 5;
        let render_pressure = signals.render_dropped >= 2;
        let severe_render_pressure = signals.render_dropped >= 5;
        // A static screen can leave one partial frame parked indefinitely.
        // It is a real stall when this interval also observed loss/stale
        // fragments, or when the host kept sending but completed nothing.
        let receiver_stall = signals.inflight_frames > 0
            && signals.completed_frames < 5
            && (signals.dropped_frames > 0
                || signals.stale_fragments > 0
                || (sender.sent_non_keyframes > 0 && signals.completed_frames == 0));
        let severe_receiver_stall = receiver_stall && signals.completed_frames == 0;
        let high_decode_latency = signals.decode_latency_micros >= 100_000;
        let severe_decode_latency = signals.decode_latency_micros >= 250_000;
        let (high_rtt, severe_high_rtt) = self.classify_rtt(signals.rtt_micros);

        let severe_reason = if severe_receiver_loss {
            Some(BitrateChangeReason::ReceiverLoss)
        } else if severe_send_pressure {
            Some(BitrateChangeReason::SendPressure)
        } else if severe_capture_pressure {
            Some(BitrateChangeReason::CapturePressure)
        } else if severe_decode_pressure {
            Some(BitrateChangeReason::DecodePressure)
        } else if severe_render_pressure {
            Some(BitrateChangeReason::RenderPressure)
        } else if severe_receiver_stall {
            Some(BitrateChangeReason::ReceiverStall)
        } else if severe_decode_latency {
            Some(BitrateChangeReason::HighDecodeLatency)
        } else if severe_high_rtt {
            Some(BitrateChangeReason::HighRtt)
        } else {
            None
        };
        let congested = receiver_loss
            || send_pressure
            || capture_pressure
            || decode_pressure
            || render_pressure
            || receiver_stall
            || high_decode_latency
            || high_rtt;

        if congested {
            self.healthy_reports = 0;
            self.probe_streak = 0;
            self.congested_reports = self.congested_reports.saturating_add(1);
            if now >= self.cooldown_until
                && (severe_reason.is_some()
                    || self.congested_reports >= CONGESTED_REPORTS_TO_DECREASE)
            {
                let reason = severe_reason.unwrap_or({
                    if receiver_loss {
                        BitrateChangeReason::ReceiverLoss
                    } else if send_pressure {
                        BitrateChangeReason::SendPressure
                    } else if capture_pressure {
                        BitrateChangeReason::CapturePressure
                    } else if decode_pressure {
                        BitrateChangeReason::DecodePressure
                    } else if render_pressure {
                        BitrateChangeReason::RenderPressure
                    } else if receiver_stall {
                        BitrateChangeReason::ReceiverStall
                    } else if high_decode_latency {
                        BitrateChangeReason::HighDecodeLatency
                    } else {
                        BitrateChangeReason::HighRtt
                    }
                });
                return self.decrease(reason, severe_reason.is_some(), signals, now);
            }
            return None;
        }

        self.congested_reports = 0;
        let healthy = signals.completed_frames >= 10
            && !percent_at_least(
                signals.dropped_frames,
                total_frames,
                HEALTHY_LOSS_PERCENT + 1,
            )
            && signals.decode_dropped == 0
            && signals.render_dropped == 0
            && signals.queue_dropped == 0
            && sender.sent_non_keyframes > 0
            && sender.send_dropped_frames == 0
            && sender.capture_dropped_frames == 0
            && signals.inflight_frames <= 2
            && signals.decode_latency_micros < 50_000;
        if healthy {
            self.healthy_reports = self.healthy_reports.saturating_add(1);
        } else {
            self.healthy_reports = 0;
        }
        let probe_due = self.healthy_reports >= self.healthy_reports_to_probe()
            && (self.startup_target.is_some() || now >= self.cooldown_until);
        if probe_due {
            self.increase(signals, now)
        } else {
            None
        }
    }

    /// Apply sender pressure and stale-feedback safety even when no report was
    /// delivered during this host tick.
    pub fn on_tick(&mut self, now: Duration) -> Option<BitrateUpdate> {
        let severe_send_pressure =
            self.send_dropped_frames >= 4 || self.capture_dropped_frames >= 4;
        if severe_send_pressure && now >= self.cooldown_until {
            let sender = self.take_sender_signals();
            let reason = if sender.send_dropped_frames >= 4 {
                BitrateChangeReason::SendPressure
            } else {
                BitrateChangeReason::CapturePressure
            };
            return self.decrease(
                reason,
                true,
                AbrSignals {
                    send_dropped_frames: sender.send_dropped_frames,
                    capture_dropped_frames: sender.capture_dropped_frames,
                    ..AbrSignals::default()
                },
                now,
            );
        }

        let feedback_is_stale =
            self.has_feedback && now.saturating_sub(self.last_feedback_at) >= FEEDBACK_TIMEOUT;
        let stale_action_is_due = self
            .last_stale_action_at
            .is_none_or(|last| now.saturating_sub(last) >= DOWNSHIFT_COOLDOWN);
        if feedback_is_stale && stale_action_is_due && now >= self.cooldown_until {
            self.last_stale_action_at = Some(now);
            return self.decrease(
                BitrateChangeReason::FeedbackTimeout,
                false,
                AbrSignals::default(),
                now,
            );
        }
        None
    }
}

impl AbrController {
    /// `(queue building, queue badly bloated)`, judged against this path's
    /// own RTT floor so a 150 ms cellular path is not "congested" by
    /// propagation alone and a 20 ms LAN still reacts to a 100 ms queue.
    fn classify_rtt(&mut self, rtt_micros: Option<u32>) -> (bool, bool) {
        let Some(rtt) = rtt_micros else {
            return (false, false);
        };
        let floor = match self.rtt_floor_micros {
            Some(floor) if rtt >= floor => floor + (rtt - floor) / RTT_FLOOR_RISE_DIVISOR,
            _ => rtt,
        };
        self.rtt_floor_micros = Some(floor);
        let queue_delay = rtt - floor;
        let high = queue_delay >= QUEUE_DELAY_MIN_MICROS.max(floor / 2 + floor / 4);
        let severe = rtt >= SEVERE_RTT_MICROS
            || queue_delay >= SEVERE_QUEUE_DELAY_MIN_MICROS.max(floor.saturating_mul(2));
        (high, severe)
    }

    const fn healthy_reports_to_probe(&self) -> u8 {
        if self.startup_target.is_some() || self.probe_streak > 0 {
            HEALTHY_REPORTS_TO_REPROBE
        } else {
            HEALTHY_REPORTS_TO_PROBE
        }
    }

    fn decrease(
        &mut self,
        reason: BitrateChangeReason,
        severe: bool,
        signals: AbrSignals,
        now: Duration,
    ) -> Option<BitrateUpdate> {
        let percent = if severe {
            SEVERE_DECREASE_PERCENT
        } else {
            DECREASE_PERCENT
        };
        let next = scale(self.current_bps, percent).max(self.settings.min_bps);
        self.startup_target = None;
        self.healthy_reports = 0;
        self.congested_reports = 0;
        self.probe_streak = 0;
        self.cooldown_until = now.saturating_add(DOWNSHIFT_COOLDOWN);
        if next == self.current_bps {
            return None;
        }
        let previous_bps = self.current_bps;
        self.current_bps = next;
        Some(BitrateUpdate {
            previous_bps,
            bps: next,
            reason,
            signals,
        })
    }

    fn increase(&mut self, signals: AbrSignals, now: Duration) -> Option<BitrateUpdate> {
        let (percent, ceiling) = match self.startup_target {
            Some(target) => (STARTUP_INCREASE_PERCENT, target),
            None => {
                let step = usize::from(self.probe_streak).min(PROBE_PERCENTS.len() - 1);
                (PROBE_PERCENTS[step], self.settings.max_bps)
            }
        };
        let additive = scale(self.current_bps, percent).max(MIN_INCREASE_BPS);
        let next = self.current_bps.saturating_add(additive).min(ceiling);
        self.healthy_reports = 0;
        self.cooldown_until = now.saturating_add(UPSHIFT_COOLDOWN);
        if self.startup_target.is_some_and(|target| next >= target) {
            self.startup_target = None;
        }
        if next == self.current_bps {
            return None;
        }
        if self.startup_target.is_none() {
            self.probe_streak = self.probe_streak.saturating_add(1);
        }
        let previous_bps = self.current_bps;
        self.current_bps = next;
        Some(BitrateUpdate {
            previous_bps,
            bps: next,
            reason: BitrateChangeReason::HealthyProbe,
            signals,
        })
    }

    fn take_sender_signals(&mut self) -> SenderSignals {
        let signals = SenderSignals {
            sent_non_keyframes: self.sent_non_keyframes,
            send_dropped_frames: self.send_dropped_frames,
            capture_dropped_frames: self.capture_dropped_frames,
        };
        self.sent_non_keyframes = 0;
        self.send_dropped_frames = 0;
        self.capture_dropped_frames = 0;
        signals
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct SenderSignals {
    sent_non_keyframes: u64,
    send_dropped_frames: u64,
    capture_dropped_frames: u64,
}

fn scale(bps: u32, percent: u32) -> u32 {
    u32::try_from(u64::from(bps) * u64::from(percent) / 100).unwrap_or(u32::MAX)
}

fn percent_at_least(part: u64, total: u64, percent: u64) -> bool {
    total > 0 && part.saturating_mul(100) >= total.saturating_mul(percent)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feedback(report_id: u64, complete: u32, dropped: u32) -> Feedback {
        Feedback {
            interval_millis: 1000,
            frames_complete: complete,
            frames_dropped: dropped,
            stale_fragments: 0,
            keyframes_seen: 1,
            report_id,
            rtt_micros: Some(40_000),
            ..Feedback::default()
        }
    }

    fn settled(bps: u32) -> AbrController {
        AbrController::resume(bps, AbrSettings::default())
    }

    #[test]
    fn severe_loss_cuts_the_rate_immediately() {
        let mut abr = settled(10_000_000);
        let next = abr
            .on_feedback(&feedback(1, 45, 15), Duration::from_secs(1))
            .expect("rate drops");
        assert_eq!(next.reason, BitrateChangeReason::ReceiverLoss);
        assert_eq!(next.bps, 5_000_000);
        assert_eq!(abr.current_bps(), 5_000_000);
    }

    #[test]
    fn sustained_health_probes_up() {
        let mut abr = settled(6_000_000);
        for report in 1..3 {
            abr.record_frame_send(false, 0);
            assert!(
                abr.on_feedback(&feedback(report, 30, 0), Duration::from_secs(report))
                    .is_none()
            );
        }
        abr.record_frame_send(false, 0);
        let update = abr
            .on_feedback(&feedback(3, 30, 0), Duration::from_secs(3))
            .expect("healthy probe");
        assert_eq!(update.reason, BitrateChangeReason::HealthyProbe);
        assert_eq!(update.bps, 6_480_000);
        // Each further clean report probes again, in growing steps.
        abr.record_frame_send(false, 0);
        let update = abr
            .on_feedback(&feedback(4, 30, 0), Duration::from_secs(4))
            .expect("second probe");
        assert_eq!(update.bps, 7_257_600);
    }

    #[test]
    fn a_new_share_starts_lean_and_doubles_to_its_target() {
        let mut abr = AbrController::new(10_000_000, AbrSettings::default());
        assert_eq!(abr.current_bps(), ABR_STARTUP_BPS);
        let mut rates = Vec::new();
        for report in 1..=4 {
            abr.record_frame_send(false, 0);
            if let Some(update) =
                abr.on_feedback(&feedback(report, 30, 0), Duration::from_millis(report * 900))
            {
                rates.push(update.bps);
            }
        }
        assert_eq!(rates, [4_000_000, 8_000_000, 10_000_000]);
    }

    #[test]
    fn congestion_during_startup_ends_it() {
        let mut abr = AbrController::new(10_000_000, AbrSettings::default());
        abr.record_frame_send(false, 0);
        abr.on_feedback(&feedback(1, 30, 0), Duration::from_secs(1));
        abr.on_feedback(&feedback(2, 20, 20), Duration::from_secs(2));
        assert_eq!(abr.current_bps(), 2_000_000);
        abr.record_frame_send(false, 0);
        assert!(
            abr.on_feedback(&feedback(3, 30, 0), Duration::from_secs(3))
                .is_none(),
            "back to cautious probing"
        );
    }

    #[test]
    fn rtt_is_judged_against_the_paths_own_floor() {
        let mut abr = settled(4_000_000);
        // A 150 ms cellular path with jitter is not a queue.
        for (report, rtt) in [(1, 150_000), (2, 210_000), (3, 160_000), (4, 220_000)] {
            let mut report = feedback(report, 30, 0);
            report.rtt_micros = Some(rtt);
            abr.on_feedback(&report, Duration::from_secs(report.report_id));
        }
        assert!(abr.current_bps() >= 4_000_000);
        // A standing queue of a third of a second on top of it is.
        let mut report = feedback(5, 30, 0);
        report.rtt_micros = Some(500_000);
        assert!(abr.on_feedback(&report, Duration::from_secs(5)).is_none());
        report.report_id = 6;
        let update = abr
            .on_feedback(&report, Duration::from_secs(6))
            .expect("queueing delay");
        assert_eq!(update.reason, BitrateChangeReason::HighRtt);
        assert_eq!(update.bps, 3_000_000);
    }

    #[test]
    fn renderer_pressure_downshifts_without_network_loss() {
        let mut abr = settled(10_000_000);
        let mut report = feedback(1, 30, 0);
        report.render_dropped = 6;
        let update = abr
            .on_feedback(&report, Duration::from_secs(1))
            .expect("render pressure");
        assert_eq!(update.reason, BitrateChangeReason::RenderPressure);
        assert_eq!(update.bps, 5_000_000);
    }

    #[test]
    fn parked_partial_frame_is_not_congestion_without_new_loss() {
        let mut abr = settled(10_000_000);
        for report_id in 1..=5 {
            let mut report = feedback(report_id, 0, 0);
            report.inflight_frames = 1;
            assert!(
                abr.on_feedback(&report, Duration::from_secs(report_id))
                    .is_none()
            );
        }
        assert_eq!(abr.current_bps(), 10_000_000);
    }

    #[test]
    fn parked_partial_with_fresh_sends_is_a_receiver_stall() {
        let mut abr = settled(10_000_000);
        let mut report = feedback(1, 0, 0);
        report.inflight_frames = 1;
        abr.record_frame_send(false, 0);
        let update = abr
            .on_feedback(&report, Duration::from_secs(1))
            .expect("receiver stall");
        assert_eq!(update.reason, BitrateChangeReason::ReceiverStall);
    }

    #[test]
    fn capture_pressure_works_without_feedback() {
        let mut abr = settled(10_000_000);
        abr.record_capture_drops(5);
        let update = abr
            .on_tick(Duration::from_secs(1))
            .expect("capture pressure");
        assert_eq!(update.reason, BitrateChangeReason::CapturePressure);
    }

    #[test]
    fn stale_feedback_downshifts_after_first_report() {
        let mut abr = settled(10_000_000);
        abr.record_frame_send(false, 0);
        assert!(
            abr.on_feedback(&feedback(1, 30, 0), Duration::ZERO)
                .is_none()
        );
        let update = abr.on_tick(FEEDBACK_TIMEOUT).expect("feedback timeout");
        assert_eq!(update.reason, BitrateChangeReason::FeedbackTimeout);
    }

    #[test]
    fn report_ids_suppress_reordered_feedback() {
        let mut abr = settled(10_000_000);
        let mut loss = feedback(2, 10, 5);
        assert!(abr.on_feedback(&loss, Duration::from_secs(1)).is_some());
        loss.report_id = 1;
        assert!(abr.on_feedback(&loss, Duration::from_secs(5)).is_none());
    }

    #[test]
    fn keyframe_burst_is_not_send_pressure() {
        let mut abr = settled(10_000_000);
        abr.record_frame_send(true, 500);
        assert!(abr.on_tick(Duration::from_secs(1)).is_none());
        for _ in 0..4 {
            abr.record_frame_send(false, 1);
        }
        let update = abr.on_tick(Duration::from_secs(1)).expect("send pressure");
        assert_eq!(update.reason, BitrateChangeReason::SendPressure);
    }
}

//! Adaptive bitrate driven by receiver, renderer, transport, and capture
//! pressure. The controller reacts quickly to congestion and probes upward
//! conservatively after sustained clean intervals.

use std::time::Duration;

use crate::Feedback;

const DECREASE_PERCENT: u32 = 70;
const INCREASE_PERCENT: u32 = 5;
const SUSTAINED_INCREASE_PERCENT: u32 = 12;
const SUSTAINED_PROBE_STREAK: u8 = 2;
const MIN_INCREASE_BPS: u32 = 250_000;
const HEALTHY_REPORTS_TO_PROBE: u8 = 5;
const HEALTHY_REPORTS_TO_REPROBE: u8 = 3;
const CONGESTED_REPORTS_TO_DECREASE: u8 = 2;
const DOWNSHIFT_COOLDOWN: Duration = Duration::from_secs(3);
const UPSHIFT_COOLDOWN: Duration = Duration::from_secs(2);
const FEEDBACK_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy)]
pub struct AbrSettings {
    pub min_bps: u32,
    pub max_bps: u32,
}

impl Default for AbrSettings {
    fn default() -> Self {
        Self {
            min_bps: 2_000_000,
            max_bps: 30_000_000,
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
    sent_non_keyframes: u64,
    send_dropped_frames: u64,
    capture_dropped_frames: u64,
}

impl AbrController {
    #[must_use]
    pub fn new(initial_bps: u32, settings: AbrSettings) -> Self {
        Self {
            current_bps: initial_bps.clamp(settings.min_bps, settings.max_bps),
            settings,
            last_feedback_at: Duration::ZERO,
            last_stale_action_at: None,
            cooldown_until: Duration::ZERO,
            last_report_id: None,
            has_feedback: false,
            healthy_reports: 0,
            congested_reports: 0,
            probe_streak: 0,
            sent_non_keyframes: 0,
            send_dropped_frames: 0,
            capture_dropped_frames: 0,
        }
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
            && percent_at_least(signals.dropped_frames, total_frames, 8);
        let severe_receiver_loss = signals.dropped_frames >= 3
            && percent_at_least(signals.dropped_frames, total_frames, 20);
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
        let (high_rtt, severe_high_rtt) = classify_rtt(signals.rtt_micros);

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
                return self.decrease(reason, signals, now);
            }
            return None;
        }

        self.congested_reports = 0;
        let healthy = signals.completed_frames >= 10
            && signals.dropped_frames == 0
            && signals.stale_fragments == 0
            && signals.decode_dropped == 0
            && signals.render_dropped == 0
            && signals.queue_dropped == 0
            && sender.sent_non_keyframes > 0
            && sender.send_dropped_frames == 0
            && sender.capture_dropped_frames == 0
            && signals.inflight_frames <= 1
            && signals.decode_latency_micros < 50_000;
        if healthy {
            self.healthy_reports = self.healthy_reports.saturating_add(1);
        } else {
            self.healthy_reports = 0;
        }
        if self.healthy_reports >= self.healthy_reports_to_probe() && now >= self.cooldown_until {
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
                AbrSignals::default(),
                now,
            );
        }
        None
    }
}

fn classify_rtt(rtt_micros: Option<u32>) -> (bool, bool) {
    let Some(rtt) = rtt_micros else {
        return (false, false);
    };
    (rtt >= 250_000, rtt >= 500_000)
}

impl AbrController {
    const fn healthy_reports_to_probe(&self) -> u8 {
        if self.probe_streak == 0 {
            HEALTHY_REPORTS_TO_PROBE
        } else {
            HEALTHY_REPORTS_TO_REPROBE
        }
    }

    fn decrease(
        &mut self,
        reason: BitrateChangeReason,
        signals: AbrSignals,
        now: Duration,
    ) -> Option<BitrateUpdate> {
        let next = self
            .current_bps
            .saturating_mul(DECREASE_PERCENT)
            .checked_div(100)
            .unwrap_or(self.settings.min_bps)
            .max(self.settings.min_bps);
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
        let percent = if self.probe_streak >= SUSTAINED_PROBE_STREAK {
            SUSTAINED_INCREASE_PERCENT
        } else {
            INCREASE_PERCENT
        };
        let additive = self
            .current_bps
            .saturating_mul(percent)
            .checked_div(100)
            .unwrap_or(0)
            .max(MIN_INCREASE_BPS);
        let next = self
            .current_bps
            .saturating_add(additive)
            .min(self.settings.max_bps);
        self.healthy_reports = 0;
        self.cooldown_until = now.saturating_add(UPSHIFT_COOLDOWN);
        if next == self.current_bps {
            return None;
        }
        self.probe_streak = self.probe_streak.saturating_add(1);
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

    #[test]
    fn severe_loss_cuts_the_rate_immediately() {
        let mut abr = AbrController::new(10_000_000, AbrSettings::default());
        let next = abr
            .on_feedback(&feedback(1, 45, 15), Duration::from_secs(1))
            .expect("rate drops");
        assert_eq!(next.reason, BitrateChangeReason::ReceiverLoss);
        assert_eq!(next.bps, 7_000_000);
        assert_eq!(abr.current_bps(), 7_000_000);
    }

    #[test]
    fn sustained_health_probes_up() {
        let mut abr = AbrController::new(6_000_000, AbrSettings::default());
        for report in 1..5 {
            abr.record_frame_send(false, 0);
            assert!(
                abr.on_feedback(&feedback(report, 30, 0), Duration::from_secs(report))
                    .is_none()
            );
        }
        abr.record_frame_send(false, 0);
        let update = abr
            .on_feedback(&feedback(5, 30, 0), Duration::from_secs(5))
            .expect("healthy probe");
        assert_eq!(update.reason, BitrateChangeReason::HealthyProbe);
        assert_eq!(update.bps, 6_300_000);
    }

    #[test]
    fn renderer_pressure_downshifts_without_network_loss() {
        let mut abr = AbrController::new(10_000_000, AbrSettings::default());
        let mut report = feedback(1, 30, 0);
        report.render_dropped = 6;
        let update = abr
            .on_feedback(&report, Duration::from_secs(1))
            .expect("render pressure");
        assert_eq!(update.reason, BitrateChangeReason::RenderPressure);
        assert_eq!(update.bps, 7_000_000);
    }

    #[test]
    fn parked_partial_frame_is_not_congestion_without_new_loss() {
        let mut abr = AbrController::new(10_000_000, AbrSettings::default());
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
        let mut abr = AbrController::new(10_000_000, AbrSettings::default());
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
        let mut abr = AbrController::new(10_000_000, AbrSettings::default());
        abr.record_capture_drops(5);
        let update = abr
            .on_tick(Duration::from_secs(1))
            .expect("capture pressure");
        assert_eq!(update.reason, BitrateChangeReason::CapturePressure);
    }

    #[test]
    fn stale_feedback_downshifts_after_first_report() {
        let mut abr = AbrController::new(10_000_000, AbrSettings::default());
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
        let mut abr = AbrController::new(10_000_000, AbrSettings::default());
        let mut loss = feedback(2, 10, 5);
        assert!(abr.on_feedback(&loss, Duration::from_secs(1)).is_some());
        loss.report_id = 1;
        assert!(abr.on_feedback(&loss, Duration::from_secs(5)).is_none());
    }

    #[test]
    fn keyframe_burst_is_not_send_pressure() {
        let mut abr = AbrController::new(10_000_000, AbrSettings::default());
        abr.record_frame_send(true, 500);
        assert!(abr.on_tick(Duration::from_secs(1)).is_none());
        for _ in 0..4 {
            abr.record_frame_send(false, 1);
        }
        let update = abr.on_tick(Duration::from_secs(1)).expect("send pressure");
        assert_eq!(update.reason, BitrateChangeReason::SendPressure);
    }
}

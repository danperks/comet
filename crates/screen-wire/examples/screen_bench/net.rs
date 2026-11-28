//! Network impairment model: one bottleneck link per direction with a
//! token-bucket shaper, tail-drop queue, base delay, correlated log-normal
//! jitter, Gilbert–Elliott burst loss and occasional reordering, plus a
//! loss-based congestion controller standing in for quinn's / TCP's.
//!
//! All times are microseconds since the start of the run.

use crate::rng::Rng;

pub const MS: u64 = 1_000;
pub const SEC: u64 = 1_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// QUIC datagrams: unreliable, latest-wins, no head-of-line blocking.
    Datagram,
    /// WSS relay over TCP: reliable, in order, head-of-line blocking.
    Stream,
}

impl Mode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Datagram => "datagram",
            Self::Stream => "stream",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Profile {
    pub name: &'static str,
    pub mode: Mode,
    /// `(fraction of run, bps)` steps; the first must start at 0.
    pub rate_steps: Vec<(f64, u64)>,
    /// Minimum (propagation) RTT; jitter only ever adds to it.
    pub rtt_ms: f64,
    /// Mean extra one-way delay on the downlink (uplink gets half).
    pub jitter_ms: f64,
    pub loss: f64,
    /// Mean Gilbert–Elliott bad-state run length, in packets.
    pub burst_len: f64,
    pub reorder: f64,
    /// Bottleneck buffer before tail drop.
    pub queue_bytes: usize,
}

impl Profile {
    /// Absolute `(from_us, bps)` steps for a run of `duration_us`.
    pub fn rate_schedule(&self, duration_us: u64) -> Vec<(u64, u64)> {
        self.rate_steps
            .iter()
            .map(|&(fraction, bps)| ((duration_us as f64 * fraction) as u64, bps))
            .collect()
    }
}

pub fn profiles() -> Vec<Profile> {
    let p = |name, mode, rate_steps, rtt_ms, jitter_ms, loss, burst_len, reorder, queue_bytes| {
        Profile {
            name,
            mode,
            rate_steps,
            rtt_ms,
            jitter_ms,
            loss,
            burst_len,
            reorder,
            queue_bytes,
        }
    };
    vec![
        p(
            "lan",
            Mode::Datagram,
            vec![(0.0, 100_000_000)],
            2.0,
            0.5,
            0.0,
            1.0,
            0.0,
            256 * 1024,
        ),
        p(
            "5g-good",
            Mode::Datagram,
            vec![(0.0, 25_000_000)],
            28.0,
            8.0,
            0.003,
            1.5,
            0.002,
            384 * 1024,
        ),
        p(
            "4g-rough",
            Mode::Datagram,
            vec![(0.0, 4_000_000)],
            65.0,
            25.0,
            0.025,
            3.0,
            0.005,
            100 * 1024,
        ),
        p(
            "cellular-constrained",
            Mode::Datagram,
            vec![(0.0, 1_200_000)],
            120.0,
            45.0,
            0.05,
            3.5,
            0.01,
            45 * 1024,
        ),
        p(
            "cellular-relay",
            Mode::Stream,
            vec![(0.0, 1_500_000)],
            110.0,
            40.0,
            0.03,
            3.0,
            0.005,
            56 * 1024,
        ),
        p(
            "bandwidth-cliff",
            Mode::Datagram,
            vec![(0.0, 15_000_000), (0.35, 1_500_000), (0.65, 10_000_000)],
            40.0,
            10.0,
            0.005,
            2.0,
            0.001,
            192 * 1024,
        ),
    ]
}

/// Two-state burst loss: the bad state drops every packet. Stationary loss
/// is `loss`; bad runs average `burst_len` packets.
#[derive(Debug, Clone)]
pub struct GilbertElliott {
    p_good_to_bad: f64,
    p_bad_to_good: f64,
    bad: bool,
}

impl GilbertElliott {
    pub fn new(loss: f64, burst_len: f64) -> Self {
        let p_bad_to_good = 1.0 / burst_len.max(1.0);
        let loss = loss.clamp(0.0, 0.99);
        Self {
            p_good_to_bad: loss * p_bad_to_good / (1.0 - loss),
            p_bad_to_good,
            bad: false,
        }
    }

    pub fn lose(&mut self, rng: &mut Rng) -> bool {
        self.bad = if self.bad {
            !rng.chance(self.p_bad_to_good)
        } else {
            rng.chance(self.p_good_to_bad)
        };
        self.bad
    }
}

/// Extra one-way delay: log-normal with mean `mean_us`, driven by an AR(1)
/// process so consecutive packets see similar delay (cellular scheduling
/// jitter drifts; it is not white noise).
#[derive(Debug, Clone)]
pub struct Jitter {
    mean_us: f64,
    state: f64,
}

const JITTER_CORRELATION: f64 = 0.95;
const JITTER_SIGMA: f64 = 0.6;

impl Jitter {
    pub fn new(mean_us: f64) -> Self {
        Self {
            mean_us,
            state: 0.0,
        }
    }

    pub fn sample(&mut self, rng: &mut Rng) -> f64 {
        if self.mean_us <= 0.0 {
            return 0.0;
        }
        let rho = JITTER_CORRELATION;
        self.state = rho * self.state + (1.0 - rho * rho).sqrt() * rng.normal();
        let multiplier = (JITTER_SIGMA * self.state - JITTER_SIGMA * JITTER_SIGMA / 2.0).exp();
        (self.mean_us * multiplier).min(self.mean_us * 6.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Fate {
    Arrive(u64),
    QueueDrop,
    Lost,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct LinkStats {
    pub packets: u64,
    pub queue_drops: u64,
    pub losses: u64,
    pub reordered: u64,
    pub max_queue_bytes: usize,
}

/// One direction of the path.
#[derive(Debug, Clone)]
pub struct Link {
    steps: Vec<(u64, u64)>,
    owd_us: f64,
    queue_limit: usize,
    free_at: f64,
    last_fifo_arrival: f64,
    loss: GilbertElliott,
    jitter: Jitter,
    reorder: f64,
    rng: Rng,
    pub stats: LinkStats,
}

impl Link {
    pub fn new(
        steps: Vec<(u64, u64)>,
        owd_us: f64,
        jitter_us: f64,
        loss: GilbertElliott,
        reorder: f64,
        queue_limit: usize,
        rng: Rng,
    ) -> Self {
        assert!(
            !steps.is_empty() && steps[0].0 == 0,
            "rate schedule starts at 0"
        );
        Self {
            steps,
            owd_us,
            queue_limit,
            free_at: 0.0,
            last_fifo_arrival: 0.0,
            loss,
            jitter: Jitter::new(jitter_us),
            reorder,
            rng,
            stats: LinkStats::default(),
        }
    }

    pub fn downlink(profile: &Profile, duration_us: u64, rng: Rng) -> Self {
        Self::new(
            profile.rate_schedule(duration_us),
            profile.rtt_ms * MS as f64 / 2.0,
            profile.jitter_ms * MS as f64,
            GilbertElliott::new(profile.loss, profile.burst_len),
            profile.reorder,
            profile.queue_bytes,
            rng,
        )
    }

    /// Feedback, acks and control: small and never the bottleneck.
    pub fn uplink(profile: &Profile, rng: Rng) -> Self {
        Self::new(
            vec![(0, 50_000_000)],
            profile.rtt_ms * MS as f64 / 2.0,
            profile.jitter_ms * MS as f64 / 2.0,
            GilbertElliott::new(profile.loss, profile.burst_len),
            profile.reorder,
            usize::MAX / 2,
            rng,
        )
    }

    pub fn rate_at(&self, now: u64) -> u64 {
        self.steps
            .iter()
            .rev()
            .find(|(from, _)| *from <= now)
            .map_or(self.steps[0].1, |(_, bps)| *bps)
    }

    pub fn backlog_bytes(&self, now: u64) -> usize {
        let pending_us = (self.free_at - now as f64).max(0.0);
        (pending_us * self.rate_at(now) as f64 / 8.0 / SEC as f64) as usize
    }

    pub fn base_owd_us(&self) -> f64 {
        self.owd_us
    }

    pub fn send(&mut self, now: u64, bytes: usize) -> Fate {
        self.stats.packets += 1;
        let backlog = self.backlog_bytes(now);
        if backlog + bytes > self.queue_limit {
            self.stats.queue_drops += 1;
            return Fate::QueueDrop;
        }
        self.stats.max_queue_bytes = self.stats.max_queue_bytes.max(backlog + bytes);
        let serialize_us = bytes as f64 * 8.0 * SEC as f64 / self.rate_at(now) as f64;
        self.free_at = self.free_at.max(now as f64) + serialize_us;
        // Radio loss happens after the bottleneck: the packet still spent
        // its airtime.
        if self.loss.lose(&mut self.rng) {
            self.stats.losses += 1;
            return Fate::Lost;
        }
        let mut arrival = self.free_at + self.owd_us + self.jitter.sample(&mut self.rng);
        if self.rng.chance(self.reorder) {
            self.stats.reordered += 1;
            arrival += self.rng.range(1.0, 3.0) * (self.jitter.mean_us + MS as f64);
        } else {
            arrival = arrival.max(self.last_fifo_arrival);
            self.last_fifo_arrival = arrival;
        }
        Fate::Arrive(arrival.ceil() as u64)
    }
}

/// Loss-based AIMD with Cubic's β = 0.7 and quinn-style pacing
/// (1.25 × cwnd / srtt). Good enough to reproduce the two things that
/// matter here: random radio loss caps throughput below the link rate, and
/// the sender fills the bottleneck queue until it drops.
#[derive(Debug, Clone)]
pub struct CongestionControl {
    pub cwnd: f64,
    ssthresh: f64,
    pub inflight: usize,
    pub srtt_us: f64,
    recovery_start: u64,
    pub next_send_at: f64,
    mss: f64,
}

const INITIAL_WINDOW: f64 = 14_720.0;
const LOSS_BETA: f64 = 0.7;
const PACING_GAIN: f64 = 1.25;

impl CongestionControl {
    pub fn new(initial_rtt_us: f64, mss: usize) -> Self {
        Self {
            cwnd: INITIAL_WINDOW,
            ssthresh: f64::INFINITY,
            inflight: 0,
            srtt_us: initial_rtt_us.max(1.0),
            recovery_start: 0,
            next_send_at: 0.0,
            mss: mss as f64,
        }
    }

    pub fn window_allows(&self, bytes: usize) -> bool {
        self.inflight == 0 || (self.inflight + bytes) as f64 <= self.cwnd
    }

    pub fn on_send(&mut self, now: u64, bytes: usize) {
        self.inflight += bytes;
        let rate = PACING_GAIN * self.cwnd / self.srtt_us;
        self.next_send_at = self.next_send_at.max(now as f64) + bytes as f64 / rate;
    }

    pub fn loss_detection_delay(&self) -> u64 {
        (self.srtt_us * 1.125) as u64 + MS
    }

    pub fn on_ack(&mut self, now: u64, sent_at: u64, bytes: usize) {
        let app_limited = ((self.inflight) as f64) < self.cwnd / 2.0;
        self.inflight = self.inflight.saturating_sub(bytes);
        let sample = (now - sent_at) as f64;
        self.srtt_us = 0.875 * self.srtt_us + 0.125 * sample;
        if app_limited {
            return;
        }
        if self.cwnd < self.ssthresh {
            self.cwnd += bytes as f64;
        } else {
            self.cwnd += self.mss * bytes as f64 / self.cwnd;
        }
    }

    pub fn on_loss(&mut self, now: u64, sent_at: u64, bytes: usize) {
        self.inflight = self.inflight.saturating_sub(bytes);
        if sent_at >= self.recovery_start {
            self.recovery_start = now;
            self.cwnd = (self.cwnd * LOSS_BETA).max(2.0 * self.mss);
            self.ssthresh = self.cwnd;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean_link(bps: u64, owd_ms: f64, queue: usize) -> Link {
        Link::new(
            vec![(0, bps)],
            owd_ms * MS as f64,
            0.0,
            GilbertElliott::new(0.0, 1.0),
            0.0,
            queue,
            Rng::new(1),
        )
    }

    #[test]
    fn gilbert_elliott_matches_loss_rate_and_burst_length() {
        let mut ge = GilbertElliott::new(0.025, 3.0);
        let mut rng = Rng::new(42);
        let n = 400_000;
        let (mut lost, mut bursts, mut run) = (0_u32, 0_u32, 0_u32);
        for _ in 0..n {
            if ge.lose(&mut rng) {
                lost += 1;
                run += 1;
            } else if run > 0 {
                bursts += 1;
                run = 0;
            }
        }
        let rate = f64::from(lost) / f64::from(n);
        let mean_burst = f64::from(lost) / f64::from(bursts);
        assert!((rate - 0.025).abs() < 0.003, "loss {rate}");
        assert!((mean_burst - 3.0).abs() < 0.3, "burst {mean_burst}");
    }

    #[test]
    fn zero_loss_never_drops() {
        let mut ge = GilbertElliott::new(0.0, 3.0);
        let mut rng = Rng::new(1);
        assert!((0..10_000).all(|_| !ge.lose(&mut rng)));
    }

    #[test]
    fn shaper_serializes_at_link_rate() {
        // 100 × 1250 B at 1 Mbps = 1 s of airtime, plus 10 ms propagation.
        let mut link = clean_link(1_000_000, 10.0, usize::MAX / 2);
        let mut last = 0;
        for _ in 0..100 {
            match link.send(0, 1250) {
                Fate::Arrive(at) => last = at,
                other => panic!("{other:?}"),
            }
        }
        assert!((1_009_000..=1_011_000).contains(&last), "{last}");
    }

    #[test]
    fn queue_tail_drops_when_full() {
        let mut link = clean_link(1_000_000, 0.0, 10_000);
        let fates: Vec<Fate> = (0..20).map(|_| link.send(0, 1000)).collect();
        let dropped = fates.iter().filter(|f| **f == Fate::QueueDrop).count();
        assert_eq!(dropped, 10);
        // Draining for 50 ms frees ~6 KB.
        assert!(matches!(link.send(50 * MS, 1000), Fate::Arrive(_)));
    }

    #[test]
    fn rate_schedule_switches_mid_run() {
        let profile = profiles()
            .into_iter()
            .find(|p| p.name == "bandwidth-cliff")
            .unwrap();
        let link = Link::downlink(&profile, 20 * SEC, Rng::new(1));
        assert_eq!(link.rate_at(0), 15_000_000);
        assert_eq!(link.rate_at(8 * SEC), 1_500_000);
        assert_eq!(link.rate_at(19 * SEC), 10_000_000);
    }

    #[test]
    fn jitter_is_nonnegative_correlated_and_mean_preserving() {
        let mut jitter = Jitter::new(25_000.0);
        let mut rng = Rng::new(3);
        let samples: Vec<f64> = (0..200_000).map(|_| jitter.sample(&mut rng)).collect();
        assert!(samples.iter().all(|s| *s >= 0.0 && *s <= 150_000.0));
        let mean = samples.iter().sum::<f64>() / samples.len() as f64;
        assert!((mean - 25_000.0).abs() < 2_500.0, "{mean}");
        let step: f64 =
            samples.windows(2).map(|w| (w[1] - w[0]).abs()).sum::<f64>() / samples.len() as f64;
        assert!(step < mean / 3.0, "jitter should drift, step {step}");
    }

    #[test]
    fn link_is_deterministic_and_reorders_rarely() {
        let profile = profiles()
            .into_iter()
            .find(|p| p.name == "4g-rough")
            .unwrap();
        let run = || {
            let mut link = Link::downlink(&profile, 10 * SEC, Rng::stream(9, "down"));
            let fates: Vec<Fate> = (0..5_000).map(|i| link.send(i * 3 * MS, 1200)).collect();
            (fates, link.stats)
        };
        let (a, stats) = run();
        let (b, _) = run();
        assert_eq!(a, b);
        assert!(stats.losses > 60 && stats.losses < 200, "{stats:?}");
        assert!(stats.reordered > 5 && stats.reordered < 60, "{stats:?}");
        let arrivals: Vec<u64> = a
            .iter()
            .filter_map(|f| {
                if let Fate::Arrive(at) = f {
                    Some(*at)
                } else {
                    None
                }
            })
            .collect();
        assert!(
            arrivals.iter().all(|at| *at >= 32_500),
            "base OWD is a floor"
        );
    }

    #[test]
    fn congestion_window_backs_off_once_per_round_trip() {
        let mut cc = CongestionControl::new(50_000.0, 1200);
        cc.on_send(0, 1200);
        cc.on_send(0, 1200);
        cc.on_loss(60_000, 0, 1200);
        let after_first = cc.cwnd;
        assert!((after_first - INITIAL_WINDOW * LOSS_BETA).abs() < 1.0);
        // Second loss from the same flight does not cut again.
        cc.on_loss(61_000, 0, 1200);
        assert_eq!(cc.cwnd, after_first);
        assert_eq!(cc.inflight, 0);
    }
}

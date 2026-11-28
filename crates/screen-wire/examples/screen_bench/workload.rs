//! Synthetic desktop content and a rate-controlled encoder model.
//!
//! The source decides *when* the screen changes and how many bytes a
//! high-quality encode of that change would need (`demand_bytes`). The
//! encoder turns that into an access unit under the ABR's current target,
//! the way VideoToolbox's realtime rate control does: busy content is
//! budget-limited, a static screen with a blinking cursor is not.

use crate::net::{MS, SEC};
use crate::rng::Rng;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Workload {
    /// Mostly static editor: keystrokes, a blinking caret, periodic
    /// scroll bursts. ScreenCaptureKit only emits frames on change.
    Coding,
    /// Continuous 60 fps window drag / terminal scroll.
    Scrolling,
    /// Full-motion video with scene cuts that force IDRs.
    Video,
}

impl Workload {
    pub const ALL: [Self; 3] = [Self::Coding, Self::Scrolling, Self::Video];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Coding => "coding",
            Self::Scrolling => "scrolling",
            Self::Video => "video",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|w| w.as_str() == name)
    }

    /// Bytes a high-quality 1080p IDR of this content needs.
    pub const fn idr_demand_bytes(self) -> f64 {
        match self {
            Self::Coding => 140_000.0,
            Self::Scrolling => 180_000.0,
            Self::Video => 220_000.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContentFrame {
    pub demand_bytes: f64,
    pub scene_cut: bool,
}

#[derive(Debug, Clone)]
pub struct Source {
    workload: Workload,
    rng: Rng,
    next_scroll_at: u64,
    scroll_until: u64,
    next_caret_at: u64,
    next_cut_at: u64,
}

impl Source {
    pub fn new(workload: Workload, rng: Rng) -> Self {
        let mut source = Self {
            workload,
            rng,
            next_scroll_at: 0,
            scroll_until: 0,
            next_caret_at: 500 * MS,
            next_cut_at: 0,
        };
        source.next_scroll_at = source.jittered(6 * SEC, 10 * SEC);
        source.next_cut_at = source.jittered(3 * SEC, 6 * SEC);
        source
    }

    fn jittered(&mut self, lo: u64, hi: u64) -> u64 {
        self.rng.range(lo as f64, hi as f64) as u64
    }

    /// Called at every 60 Hz capture tick; `None` means the screen did not
    /// change, so the capturer emits nothing.
    pub fn tick(&mut self, now: u64) -> Option<ContentFrame> {
        if now == 0 {
            return Some(self.busy(20_000.0, 0.0));
        }
        match self.workload {
            Workload::Coding => self.coding(now),
            Workload::Scrolling => Some(self.busy(90_000.0, 0.2)),
            Workload::Video => {
                if now >= self.next_cut_at {
                    self.next_cut_at = now + self.jittered(3 * SEC, 6 * SEC);
                    return Some(ContentFrame {
                        demand_bytes: 70_000.0,
                        scene_cut: true,
                    });
                }
                Some(self.busy(70_000.0, 0.35))
            }
        }
    }

    fn busy(&mut self, demand: f64, sigma: f64) -> ContentFrame {
        ContentFrame {
            demand_bytes: demand * self.rng.lognormal_unit(sigma),
            scene_cut: false,
        }
    }

    fn coding(&mut self, now: u64) -> Option<ContentFrame> {
        if now >= self.next_scroll_at {
            self.scroll_until = now + self.jittered(600 * MS, 1_200 * MS);
            self.next_scroll_at = now + self.jittered(6 * SEC, 10 * SEC);
        }
        if now < self.scroll_until {
            return Some(self.busy(60_000.0, 0.25));
        }
        // ~8 keystrokes/s while typing.
        if self.rng.chance(8.0 / 60.0) {
            return Some(ContentFrame {
                demand_bytes: self.rng.range(700.0, 2_600.0),
                scene_cut: false,
            });
        }
        if now >= self.next_caret_at {
            self.next_caret_at = now + 500 * MS;
            return Some(ContentFrame {
                demand_bytes: self.rng.range(200.0, 400.0),
                scene_cut: false,
            });
        }
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncodedFrame {
    pub keyframe: bool,
    pub bytes: usize,
}

/// IDR every `gop` encoded frames (the capture config uses `fps * 2`),
/// on scene cuts, and on demand.
#[derive(Debug, Clone)]
pub struct Encoder {
    fps: u32,
    gop: u32,
    idr_demand: f64,
    since_idr: u32,
    force_idr: bool,
    rng: Rng,
}

/// Realtime IDRs land around this many average-frame budgets.
const IDR_BUDGET_FRAMES: f64 = 12.0;
const MIN_IDR_BYTES: f64 = 20_000.0;
const MIN_FRAME_BYTES: f64 = 120.0;

impl Encoder {
    pub fn new(fps: u32, idr_demand: f64, rng: Rng) -> Self {
        Self {
            fps,
            gop: fps * 2,
            idr_demand: idr_demand.max(MIN_IDR_BYTES),
            since_idr: 0,
            force_idr: true,
            rng,
        }
    }

    pub fn force_keyframe(&mut self) {
        self.force_idr = true;
    }

    pub fn encode(&mut self, content: ContentFrame, target_bps: u32) -> EncodedFrame {
        let frame_budget = f64::from(target_bps) / 8.0 / f64::from(self.fps);
        let keyframe = self.force_idr || content.scene_cut || self.since_idr + 1 >= self.gop;
        let bytes = if keyframe {
            self.force_idr = false;
            self.since_idr = 0;
            (frame_budget * IDR_BUDGET_FRAMES).clamp(MIN_IDR_BYTES, self.idr_demand)
        } else {
            self.since_idr += 1;
            // Deltas give back the share of the GOP the IDR spent.
            let idr_share = (IDR_BUDGET_FRAMES - 1.0) / f64::from(self.gop);
            let budget = frame_budget * (1.0 - idr_share).max(0.3);
            let noise = self.rng.lognormal_unit(0.15);
            (content.demand_bytes.min(budget) * noise).max(MIN_FRAME_BYTES)
        };
        EncodedFrame {
            keyframe,
            bytes: bytes as usize,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TICK: u64 = SEC / 60;

    fn frames(workload: Workload, seconds: u64, seed: u64) -> Vec<Option<ContentFrame>> {
        let mut source = Source::new(workload, Rng::new(seed));
        (0..seconds * 60).map(|i| source.tick(i * TICK)).collect()
    }

    #[test]
    fn sources_are_deterministic() {
        for workload in Workload::ALL {
            assert_eq!(frames(workload, 10, 5), frames(workload, 10, 5));
        }
    }

    #[test]
    fn coding_is_mostly_idle_but_bursts_on_scroll() {
        let out = frames(Workload::Coding, 30, 1);
        let emitted = out.iter().flatten().count();
        assert!(
            emitted > 30 * 8 && emitted < 30 * 30,
            "{emitted} frames in 30 s"
        );
        let heavy = out
            .iter()
            .flatten()
            .filter(|f| f.demand_bytes > 20_000.0)
            .count();
        assert!(heavy >= 2 * 36, "scroll bursts: {heavy}");
        let scrolling = frames(Workload::Scrolling, 5, 1);
        assert!(scrolling.iter().all(Option::is_some));
    }

    #[test]
    fn video_has_scene_cuts() {
        let cuts = frames(Workload::Video, 30, 2)
            .iter()
            .flatten()
            .filter(|f| f.scene_cut)
            .count();
        assert!((5..=10).contains(&cuts), "{cuts}");
    }

    #[test]
    fn encoder_tracks_target_bitrate_on_busy_content() {
        for target in [1_500_000_u32, 6_000_000, 12_000_000] {
            let mut source = Source::new(Workload::Scrolling, Rng::new(3));
            let mut encoder = Encoder::new(60, Workload::Scrolling.idr_demand_bytes(), Rng::new(4));
            let bytes: usize = (0..60 * 20)
                .map(|i| encoder.encode(source.tick(i * TICK).unwrap(), target).bytes)
                .sum();
            let bps = bytes as f64 * 8.0 / 20.0;
            let error = (bps - f64::from(target)).abs() / f64::from(target);
            assert!(error < 0.12, "target {target} got {bps}");
        }
    }

    #[test]
    fn encoder_honors_gop_and_forced_keyframes() {
        let mut encoder = Encoder::new(60, 140_000.0, Rng::new(1));
        let busy = ContentFrame {
            demand_bytes: 50_000.0,
            scene_cut: false,
        };
        let keyframes: Vec<bool> = (0..200)
            .map(|_| encoder.encode(busy, 6_000_000).keyframe)
            .collect();
        assert!(keyframes[0] && keyframes[120]);
        assert_eq!(keyframes.iter().filter(|k| **k).count(), 2);
        encoder.force_keyframe();
        let idr = encoder.encode(busy, 6_000_000);
        assert!(idr.keyframe && idr.bytes > 50_000, "{idr:?}");
    }

    #[test]
    fn static_content_is_not_budget_limited() {
        let mut encoder = Encoder::new(60, 140_000.0, Rng::new(1));
        let _ = encoder.encode(
            ContentFrame {
                demand_bytes: 1.0,
                scene_cut: false,
            },
            6_000_000,
        );
        let caret = encoder.encode(
            ContentFrame {
                demand_bytes: 300.0,
                scene_cut: false,
            },
            20_000_000,
        );
        assert!(!caret.keyframe && caret.bytes < 600, "{caret:?}");
    }
}

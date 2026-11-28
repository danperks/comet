//! Host-side keyframe policy: coalescing viewer keyframe requests into as
//! few IDRs as possible, and never sending a viewer a delta it cannot decode.

use std::time::Duration;

/// Requests this soon after a keyframe went out were most likely sent before
/// the viewer saw it. Scaled by RTT when one is known.
pub const KEYFRAME_COALESCE_WINDOW: Duration = Duration::from_millis(250);
const MIN_COALESCE_WINDOW: Duration = Duration::from_millis(120);
const MAX_COALESCE_WINDOW: Duration = Duration::from_millis(500);
/// A forced IDR that has not appeared by then is asked for again. On a static
/// screen the encoder only emits it with the next change, so this mostly
/// bounds a lost force across an encoder restart.
const FORCED_KEYFRAME_PATIENCE: Duration = Duration::from_secs(1);
/// Forced IDRs on one share are at least this far apart. On a link that
/// cannot carry the stream every IDR overruns the next frame, and answering
/// each break at once turns that into a loop of IDRs.
const MIN_KEYFRAME_SPACING: Duration = Duration::from_millis(400);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyframeAction {
    /// Already answered: a forced IDR is on its way or one just went out.
    Ignore,
    /// Ask the encoder for a fresh IDR.
    Force,
    /// The screen is static, so the encoder would not produce the forced IDR
    /// until it changes: resend the cached one now (deltas held back) and
    /// force a fresh one for the next change.
    Replay,
}

/// One per share. Every source of keyframe requests (viewer control
/// messages, relay Hellos, host-side send drops) goes through it.
#[derive(Debug, Clone, Default)]
pub struct KeyframeGate {
    forced_at: Option<Duration>,
    last_keyframe_at: Option<Duration>,
}

impl KeyframeGate {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// `now` is any monotonic clock; `rtt` the worst viewer's latest sample;
    /// `can_replay` whether a cached keyframe could answer instead (one
    /// viewer, static screen).
    pub fn on_request(
        &mut self,
        now: Duration,
        rtt: Option<Duration>,
        can_replay: bool,
    ) -> KeyframeAction {
        let window = rtt.map_or(KEYFRAME_COALESCE_WINDOW, |rtt| {
            rtt.saturating_mul(2)
                .clamp(MIN_COALESCE_WINDOW, MAX_COALESCE_WINDOW)
        });
        let just_sent = self
            .last_keyframe_at
            .is_some_and(|at| now.saturating_sub(at) < window);
        if just_sent {
            return KeyframeAction::Ignore;
        }
        self.on_chain_break(now, can_replay)
    }

    /// The host itself broke a viewer's chain (a frame it could not send
    /// whole, or deltas its backlog lost). That happened after whatever
    /// keyframe went out last, so only a force already on its way answers it.
    /// Rate-limited to one keyframe per [`MIN_KEYFRAME_SPACING`]: when the
    /// link cannot carry the stream, back-to-back IDRs only make it worse.
    /// A deferred break is not remembered; call again while the chain is
    /// still broken (each held frame, each host tick).
    pub fn on_chain_break(&mut self, now: Duration, can_replay: bool) -> KeyframeAction {
        let force_pending = self
            .forced_at
            .is_some_and(|at| now.saturating_sub(at) < FORCED_KEYFRAME_PATIENCE);
        let too_soon = self
            .last_keyframe_at
            .is_some_and(|at| now.saturating_sub(at) < MIN_KEYFRAME_SPACING);
        if force_pending || too_soon {
            return KeyframeAction::Ignore;
        }
        self.forced_at = Some(now);
        if can_replay {
            self.last_keyframe_at = Some(now);
            KeyframeAction::Replay
        } else {
            KeyframeAction::Force
        }
    }

    /// The encoder emitted a keyframe (forced or scheduled).
    pub fn on_keyframe(&mut self, now: Duration) {
        self.forced_at = None;
        self.last_keyframe_at = Some(now);
    }

    /// A new capture pipeline: nothing forced on the old one carries over.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// What a viewer's send task should do with the next frame from the
/// latest-wins slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChainStep {
    /// Send it: a keyframe, or the delta right after the last frame sent.
    Send,
    /// Hold it back, the viewer could not decode it. `broke` is set on the
    /// frame that found the chain broken, with how many frames were skipped
    /// since the last one sent; ask for a keyframe then.
    Skip { broke: Option<u64> },
}

/// Per viewer: the reference chain the viewer's decoder holds. Frames the
/// latest-wins slot overwrote (or a delta that only partly made it into the
/// send buffer) break it, and every delta after the break is useless until
/// the next keyframe, so it is better not sent at all.
#[derive(Debug, Clone, Default)]
pub struct DeltaChain {
    last_sent: Option<u64>,
}

impl DeltaChain {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn admit(&mut self, frame_id: u64, keyframe: bool) -> ChainStep {
        if keyframe {
            self.last_sent = Some(frame_id);
            return ChainStep::Send;
        }
        if let Some(last) = self.last_sent {
            if last.checked_add(1) == Some(frame_id) {
                self.last_sent = Some(frame_id);
                return ChainStep::Send;
            }
            self.last_sent = None;
            return ChainStep::Skip {
                broke: Some(frame_id.saturating_sub(last).saturating_sub(1)),
            };
        }
        ChainStep::Skip { broke: None }
    }

    /// A delta that was admitted did not make it out whole.
    pub fn mark_broken(&mut self) {
        self.last_sent = None;
    }

    /// Whether the viewer is waiting for a keyframe.
    #[must_use]
    pub const fn is_broken(&self) -> bool {
        self.last_sent.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    #[test]
    fn a_burst_of_requests_forces_one_keyframe() {
        let mut gate = KeyframeGate::new();
        assert_eq!(gate.on_request(ms(0), None, false), KeyframeAction::Force);
        // Every delta after the loss used to ask again.
        for at in 1..40 {
            assert_eq!(gate.on_request(ms(at), None, false), KeyframeAction::Ignore);
        }
        gate.on_keyframe(ms(50));
        assert_eq!(
            gate.on_request(ms(200), None, false),
            KeyframeAction::Ignore
        );
        assert_eq!(gate.on_request(ms(460), None, false), KeyframeAction::Force);
    }

    #[test]
    fn the_coalescing_window_follows_rtt() {
        let mut gate = KeyframeGate::new();
        gate.on_keyframe(ms(0));
        assert_eq!(
            gate.on_request(ms(450), Some(ms(30)), false),
            KeyframeAction::Force
        );
        let mut slow = KeyframeGate::new();
        slow.on_keyframe(ms(0));
        assert_eq!(
            slow.on_request(ms(450), Some(ms(250)), false),
            KeyframeAction::Ignore
        );
    }

    #[test]
    fn host_side_breaks_ignore_the_window_but_not_the_spacing() {
        let mut gate = KeyframeGate::new();
        gate.on_keyframe(ms(0));
        // A viewer asking this soon most likely has not seen it yet...
        assert_eq!(
            gate.on_request(ms(420), Some(ms(250)), false),
            KeyframeAction::Ignore
        );
        // ...but deltas lost after it went out make it useless.
        assert_eq!(gate.on_chain_break(ms(420), false), KeyframeAction::Force);
        assert_eq!(gate.on_chain_break(ms(430), false), KeyframeAction::Ignore);
        gate.on_keyframe(ms(450));
        // Back-to-back IDRs on a link that cannot carry them only bloat it.
        assert_eq!(gate.on_chain_break(ms(600), false), KeyframeAction::Ignore);
        assert_eq!(gate.on_chain_break(ms(850), false), KeyframeAction::Force);
    }

    #[test]
    fn a_static_screen_replays_once_and_waits_for_the_forced_keyframe() {
        let mut gate = KeyframeGate::new();
        assert_eq!(gate.on_request(ms(0), None, true), KeyframeAction::Replay);
        assert_eq!(gate.on_request(ms(400), None, true), KeyframeAction::Ignore);
        // A lost force is retried eventually.
        assert_eq!(
            gate.on_request(ms(1_100), None, true),
            KeyframeAction::Replay
        );
        gate.reset();
        assert_eq!(
            gate.on_request(ms(1_150), None, false),
            KeyframeAction::Force
        );
    }

    #[test]
    fn a_skipped_delta_holds_the_rest_until_a_keyframe() {
        let mut chain = DeltaChain::new();
        assert_eq!(chain.admit(4, false), ChainStep::Skip { broke: None });
        assert_eq!(chain.admit(5, true), ChainStep::Send);
        assert_eq!(chain.admit(6, false), ChainStep::Send);
        // The slot overwrote 7 and 8.
        assert_eq!(chain.admit(9, false), ChainStep::Skip { broke: Some(2) });
        assert!(chain.is_broken());
        assert_eq!(chain.admit(10, false), ChainStep::Skip { broke: None });
        assert_eq!(chain.admit(11, true), ChainStep::Send);
        assert_eq!(chain.admit(12, false), ChainStep::Send);
        chain.mark_broken();
        assert_eq!(chain.admit(13, false), ChainStep::Skip { broke: None });
    }
}

//! Viewer-side input coalescing.
//!
//! Raw UI events arrive far faster than they are worth sending: a trackpad
//! reports moves at 120 Hz+ and every sub-pixel scroll tick is its own event.
//! The pump absorbs them between flushes (the viewers flush at 60 Hz) so one
//! datagram carries at most one pointer position and one accumulated scroll,
//! while presses, releases, and keys — the events whose *count* matters —
//! always pass through untouched.

use crate::{InputBatch, InputEvent};

/// Longest batch one datagram can describe (`u8` count on the wire).
const MAX_EVENTS: usize = u8::MAX as usize;

#[derive(Debug, Default)]
pub struct InputPump {
    sequence: u64,
    pending: Vec<InputEvent>,
}

impl InputPump {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Queues one event, merging it into the tail where that loses nothing:
    /// consecutive moves collapse to the newest position, consecutive scrolls
    /// sum their deltas at the newest position.
    pub fn push(&mut self, event: InputEvent) {
        match (self.pending.last_mut(), event) {
            (Some(InputEvent::PointerMove { x, y }), InputEvent::PointerMove { x: nx, y: ny }) => {
                *x = nx;
                *y = ny;
            }
            (
                Some(InputEvent::Scroll { dx, dy, x, y }),
                InputEvent::Scroll {
                    dx: ndx,
                    dy: ndy,
                    x: nx,
                    y: ny,
                },
            ) => {
                *dx += ndx;
                *dy += ndy;
                *x = nx;
                *y = ny;
            }
            _ => self.pending.push(event),
        }
    }

    /// Takes everything queued since the last flush as one numbered batch, or
    /// `None` when there is nothing to send (skip the datagram entirely).
    pub fn flush(&mut self) -> Option<InputBatch> {
        if self.pending.is_empty() {
            return None;
        }
        let events: Vec<InputEvent> = if self.pending.len() > MAX_EVENTS {
            self.pending.drain(..MAX_EVENTS).collect()
        } else {
            std::mem::take(&mut self.pending)
        };
        self.sequence += 1;
        Some(InputBatch {
            sequence: self.sequence,
            events,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PointerButton;

    #[test]
    fn moves_collapse_to_the_newest_position() {
        let mut pump = InputPump::new();
        pump.push(InputEvent::PointerMove { x: 0.1, y: 0.1 });
        pump.push(InputEvent::PointerMove { x: 0.2, y: 0.3 });
        pump.push(InputEvent::PointerMove { x: 0.5, y: 0.6 });
        let batch = pump.flush().expect("queued");
        assert_eq!(
            batch.events,
            vec![InputEvent::PointerMove { x: 0.5, y: 0.6 }]
        );
    }

    #[test]
    fn scrolls_sum_between_flushes() {
        let mut pump = InputPump::new();
        pump.push(InputEvent::Scroll {
            dx: 0.5,
            dy: -1.0,
            x: 0.4,
            y: 0.4,
        });
        pump.push(InputEvent::Scroll {
            dx: 0.5,
            dy: -0.5,
            x: 0.5,
            y: 0.5,
        });
        let batch = pump.flush().expect("queued");
        assert_eq!(
            batch.events,
            vec![InputEvent::Scroll {
                dx: 1.0,
                dy: -1.5,
                x: 0.5,
                y: 0.5,
            }]
        );
    }

    #[test]
    fn presses_are_never_merged_and_order_is_kept() {
        let mut pump = InputPump::new();
        pump.push(InputEvent::PointerMove { x: 0.1, y: 0.1 });
        pump.push(InputEvent::PointerButton {
            button: PointerButton::Left,
            pressed: true,
            x: 0.1,
            y: 0.1,
        });
        pump.push(InputEvent::PointerButton {
            button: PointerButton::Left,
            pressed: false,
            x: 0.1,
            y: 0.1,
        });
        // A move after the click must not merge backwards past it.
        pump.push(InputEvent::PointerMove { x: 0.9, y: 0.9 });
        let batch = pump.flush().expect("queued");
        assert_eq!(batch.events.len(), 4);
        assert_eq!(batch.events[3], InputEvent::PointerMove { x: 0.9, y: 0.9 });
    }

    #[test]
    fn sequence_advances_per_batch_and_empty_flush_is_none() {
        let mut pump = InputPump::new();
        assert!(pump.flush().is_none());
        pump.push(InputEvent::PointerMove { x: 0.0, y: 0.0 });
        assert_eq!(pump.flush().expect("queued").sequence, 1);
        assert!(pump.flush().is_none(), "flush drains");
        pump.push(InputEvent::PointerMove { x: 0.0, y: 0.0 });
        assert_eq!(pump.flush().expect("queued").sequence, 2);
    }

    #[test]
    fn oversized_backlog_splits_at_the_wire_limit() {
        let mut pump = InputPump::new();
        for _ in 0..300 {
            pump.push(InputEvent::Key {
                keycode: 0,
                pressed: true,
                modifiers: 0,
            });
        }
        let first = pump.flush().expect("queued");
        assert_eq!(first.events.len(), 255);
        let rest = pump.flush().expect("remainder");
        assert_eq!(rest.events.len(), 45);
        assert_eq!(rest.sequence, first.sequence + 1);
    }
}

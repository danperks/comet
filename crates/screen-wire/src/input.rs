//! Viewer → host input events, batched per datagram.
//!
//! Coordinates are normalized to the shared frame: `0.0..=1.0` on both axes,
//! origin top-left. The host maps them onto the captured display's Quartz
//! coordinates, so viewers never need to know the real pixel size.

use crate::{Reader, TAG_INPUT_BATCH, WireError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerButton {
    Left,
    Right,
    Middle,
}

impl PointerButton {
    fn to_wire(self) -> u8 {
        match self {
            Self::Left => 1,
            Self::Right => 2,
            Self::Middle => 3,
        }
    }

    fn from_wire(value: u8) -> Result<Self, WireError> {
        match value {
            1 => Ok(Self::Left),
            2 => Ok(Self::Right),
            3 => Ok(Self::Middle),
            _ => Err(WireError::Invalid("unknown pointer button")),
        }
    }
}

const KIND_POINTER_MOVE: u8 = 1;
const KIND_POINTER_BUTTON: u8 = 2;
const KIND_SCROLL: u8 = 3;
const KIND_KEY: u8 = 4;

/// Modifier bits, mirroring the macOS event flags the host will set.
pub mod modifiers {
    pub const SHIFT: u16 = 1 << 0;
    pub const CONTROL: u16 = 1 << 1;
    pub const OPTION: u16 = 1 << 2;
    pub const COMMAND: u16 = 1 << 3;
    pub const CAPS_LOCK: u16 = 1 << 4;
    pub const FUNCTION: u16 = 1 << 5;
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InputEvent {
    PointerMove {
        x: f32,
        y: f32,
    },
    PointerButton {
        button: PointerButton,
        pressed: bool,
        x: f32,
        y: f32,
    },
    /// Deltas are in lines (matching `CGEventCreateScrollWheelEvent` line
    /// units); positive `dy` scrolls content up.
    Scroll {
        dx: f32,
        dy: f32,
        x: f32,
        y: f32,
    },
    /// `keycode` is a macOS virtual keycode (kVK_*), the shared vocabulary
    /// for both viewers.
    Key {
        keycode: u16,
        pressed: bool,
        modifiers: u16,
    },
}

impl InputEvent {
    fn encode_into(&self, out: &mut Vec<u8>) {
        match *self {
            Self::PointerMove { x, y } => {
                out.push(KIND_POINTER_MOVE);
                out.extend_from_slice(&x.to_be_bytes());
                out.extend_from_slice(&y.to_be_bytes());
            }
            Self::PointerButton {
                button,
                pressed,
                x,
                y,
            } => {
                out.push(KIND_POINTER_BUTTON);
                out.push(button.to_wire());
                out.push(u8::from(pressed));
                out.extend_from_slice(&x.to_be_bytes());
                out.extend_from_slice(&y.to_be_bytes());
            }
            Self::Scroll { dx, dy, x, y } => {
                out.push(KIND_SCROLL);
                out.extend_from_slice(&dx.to_be_bytes());
                out.extend_from_slice(&dy.to_be_bytes());
                out.extend_from_slice(&x.to_be_bytes());
                out.extend_from_slice(&y.to_be_bytes());
            }
            Self::Key {
                keycode,
                pressed,
                modifiers,
            } => {
                out.push(KIND_KEY);
                out.extend_from_slice(&keycode.to_be_bytes());
                out.push(u8::from(pressed));
                out.extend_from_slice(&modifiers.to_be_bytes());
            }
        }
    }

    fn decode_from(r: &mut Reader<'_>) -> Result<Self, WireError> {
        match r.u8()? {
            KIND_POINTER_MOVE => Ok(Self::PointerMove {
                x: r.f32()?,
                y: r.f32()?,
            }),
            KIND_POINTER_BUTTON => Ok(Self::PointerButton {
                button: PointerButton::from_wire(r.u8()?)?,
                pressed: r.u8()? != 0,
                x: r.f32()?,
                y: r.f32()?,
            }),
            KIND_SCROLL => Ok(Self::Scroll {
                dx: r.f32()?,
                dy: r.f32()?,
                x: r.f32()?,
                y: r.f32()?,
            }),
            KIND_KEY => Ok(Self::Key {
                keycode: r.u16()?,
                pressed: r.u8()? != 0,
                modifiers: r.u16()?,
            }),
            _ => Err(WireError::Invalid("unknown input event kind")),
        }
    }
}

/// A coalesced burst of input. Layout after the tag byte:
///
/// ```text
/// u64 sequence | u8 count | count × event
/// ```
///
/// `sequence` numbers the batch monotonically; the host drops batches at or
/// below the last applied sequence so duplicated or reordered datagrams
/// cannot replay input.
#[derive(Debug, Clone, PartialEq)]
pub struct InputBatch {
    pub sequence: u64,
    pub events: Vec<InputEvent>,
}

impl InputBatch {
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(10 + self.events.len() * 17);
        out.push(TAG_INPUT_BATCH);
        out.extend_from_slice(&self.sequence.to_be_bytes());
        out.push(self.events.len().min(usize::from(u8::MAX)) as u8);
        for event in self.events.iter().take(usize::from(u8::MAX)) {
            event.encode_into(&mut out);
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        let mut r = Reader::new(bytes);
        if r.u8()? != TAG_INPUT_BATCH {
            return Err(WireError::Invalid("not an input batch"));
        }
        let sequence = r.u64()?;
        let count = r.u8()?;
        let mut events = Vec::with_capacity(usize::from(count));
        for _ in 0..count {
            events.push(InputEvent::decode_from(&mut r)?);
        }
        if !r.is_empty() {
            return Err(WireError::Invalid("trailing bytes after input batch"));
        }
        Ok(Self { sequence, events })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Datagram;

    #[test]
    fn batch_round_trips_every_event_kind() {
        let batch = InputBatch {
            sequence: 41,
            events: vec![
                InputEvent::PointerMove { x: 0.25, y: 0.75 },
                InputEvent::PointerButton {
                    button: PointerButton::Right,
                    pressed: true,
                    x: 0.5,
                    y: 0.5,
                },
                InputEvent::Scroll {
                    dx: -1.5,
                    dy: 3.0,
                    x: 0.1,
                    y: 0.9,
                },
                InputEvent::Key {
                    keycode: 0x00, // kVK_ANSI_A
                    pressed: true,
                    modifiers: modifiers::COMMAND | modifiers::SHIFT,
                },
            ],
        };
        match Datagram::decode(&batch.encode()).unwrap() {
            Datagram::Input(got) => assert_eq!(got, batch),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn trailing_garbage_is_rejected() {
        let mut bytes = InputBatch {
            sequence: 1,
            events: vec![InputEvent::PointerMove { x: 0.0, y: 0.0 }],
        }
        .encode();
        bytes.push(0xFF);
        assert!(InputBatch::decode(&bytes).is_err());
    }

    #[test]
    fn empty_batch_is_valid() {
        let batch = InputBatch {
            sequence: 9,
            events: vec![],
        };
        assert_eq!(InputBatch::decode(&batch.encode()).unwrap(), batch);
    }
}

//! Remote-control input for a live screen: the interface's pointer, wheel
//! and key events as the engine's `SendScreenInput` events (the old
//! desktop's shell/screen_input.rs, on zgx's events instead of gpui's).
//!
//! Everything here is math and tables. Positions sent to the host are
//! normalized `0..=1` against the picture itself: the aspect-fit area inside
//! the stage, not the stage, so a click on a letterbox bar never lands on
//! the host's desktop.

use zeron_proto::screen::{ScreenInput, ScreenPointerButton, input_modifiers as wire};

/// A box in points: the stage as the interface laid it out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// The modifier keys held, as the interface reports them (`ui.modifiers`).
/// zgx tells neither Fn nor Caps Lock, so neither is ever sent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
    pub command: bool,
}

/// Where the aspect-fit picture sits inside the stage. `None` until a frame
/// has arrived (no size to fit).
pub fn content_rect(stage: Rect, frame: (u32, u32)) -> Option<Rect> {
    let (fw, fh) = frame;
    if fw == 0 || fh == 0 || stage.w <= 0.0 || stage.h <= 0.0 {
        return None;
    }
    let scale = (stage.w / fw as f32).min(stage.h / fh as f32);
    let w = fw as f32 * scale;
    let h = fh as f32 * scale;
    Some(Rect { x: stage.x + (stage.w - w) / 2.0, y: stage.y + (stage.h - h) / 2.0, w, h })
}

/// A position → normalized frame coordinates, `None` outside the picture
/// (the letterbox bars and everything beyond the stage).
pub fn normalize(position: (f32, f32), stage: Rect, frame: (u32, u32)) -> Option<(f32, f32)> {
    let rect = content_rect(stage, frame)?;
    let x = (position.0 - rect.x) / rect.w;
    let y = (position.1 - rect.y) / rect.h;
    ((0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y)).then_some((x, y))
}

/// Like [`normalize`], but a position past the picture's edge lands on the
/// nearest edge instead of nowhere: a drag or a release must never be lost.
pub fn normalize_clamped(position: (f32, f32), stage: Rect, frame: (u32, u32)) -> Option<(f32, f32)> {
    let rect = content_rect(stage, frame)?;
    let x = (position.0 - rect.x) / rect.w;
    let y = (position.1 - rect.y) / rect.h;
    Some((x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)))
}

/// Key events for the modifier keys that went down or up between `prev` and
/// `next`, carrying `next`'s modifier bits.
pub fn modifier_transitions(prev: &Modifiers, next: &Modifiers) -> Vec<ScreenInput> {
    let bits = wire_modifier_bits(next);
    // macOS virtual keycodes of the modifier keys.
    [(prev.shift, next.shift, 0x38_u16), (prev.control, next.control, 0x3B), (prev.alt, next.alt, 0x3A), (prev.command, next.command, 0x37)]
        .into_iter()
        .filter(|(was, is, _)| was != is)
        .map(|(_, is, keycode)| ScreenInput::Key { keycode, pressed: is, modifiers: bits })
        .collect()
}

/// A button by the interface's name for it.
pub fn wire_button(button: &str) -> Option<ScreenPointerButton> {
    match button {
        "left" => Some(ScreenPointerButton::Left),
        "right" => Some(ScreenPointerButton::Right),
        "middle" => Some(ScreenPointerButton::Middle),
        _ => None,
    }
}

pub fn wire_modifier_bits(modifiers: &Modifiers) -> u16 {
    let mut bits = 0;
    if modifiers.shift {
        bits |= wire::SHIFT;
    }
    if modifiers.control {
        bits |= wire::CONTROL;
    }
    if modifiers.alt {
        bits |= wire::OPTION;
    }
    if modifiers.command {
        bits |= wire::COMMAND;
    }
    bits
}

/// A wheel's points as lines, the wire's unit. zgx's `on_wheel` gives how
/// far the content under it moves (a scroll view's offset grows by it), so
/// its sign is the opposite of the wire's "positive `dy` scrolls content
/// up", and turns here.
pub fn scroll_lines(dx: f32, dy: f32) -> (f32, f32) {
    /// The points a line is worth, as the old desktop converted them.
    const LINE: f32 = 24.0;
    (-dx / LINE, -dy / LINE)
}

/// The key an `on_key` event names: its physical key (`code`) where the
/// platform said which, else the key its name is on a US layout (a letter, a
/// digit, the space bar, a key named as its code: Enter, ArrowLeft, F5).
pub fn keycode_of(code: Option<&str>, name: &str) -> Option<u16> {
    if let Some(code) = code.filter(|code| !code.is_empty()) {
        return keycode_for(code);
    }
    let mut letters = name.chars();
    match (letters.next(), letters.next()) {
        (Some(c), None) if c.is_ascii_alphabetic() => keycode_for(&format!("Key{}", c.to_ascii_uppercase())),
        (Some(c), None) if c.is_ascii_digit() => keycode_for(&format!("Digit{c}")),
        (Some(' '), None) => keycode_for("Space"),
        _ => keycode_for(name),
    }
}

/// A physical key (`on_key`'s `code`, the DOM's `KeyboardEvent.code`) →
/// macOS virtual keycode (`kVK_*`), the wire's key vocabulary. `None` for
/// keys macOS has no code for, and for the modifier keys (those go as
/// [`modifier_transitions`]).
pub fn keycode_for(code: &str) -> Option<u16> {
    Some(match code {
        "KeyA" => 0x00,
        "KeyS" => 0x01,
        "KeyD" => 0x02,
        "KeyF" => 0x03,
        "KeyH" => 0x04,
        "KeyG" => 0x05,
        "KeyZ" => 0x06,
        "KeyX" => 0x07,
        "KeyC" => 0x08,
        "KeyV" => 0x09,
        "IntlBackslash" => 0x0A,
        "KeyB" => 0x0B,
        "KeyQ" => 0x0C,
        "KeyW" => 0x0D,
        "KeyE" => 0x0E,
        "KeyR" => 0x0F,
        "KeyY" => 0x10,
        "KeyT" => 0x11,
        "Digit1" => 0x12,
        "Digit2" => 0x13,
        "Digit3" => 0x14,
        "Digit4" => 0x15,
        "Digit6" => 0x16,
        "Digit5" => 0x17,
        "Equal" => 0x18,
        "Digit9" => 0x19,
        "Digit7" => 0x1A,
        "Minus" => 0x1B,
        "Digit8" => 0x1C,
        "Digit0" => 0x1D,
        "BracketRight" => 0x1E,
        "KeyO" => 0x1F,
        "KeyU" => 0x20,
        "BracketLeft" => 0x21,
        "KeyI" => 0x22,
        "KeyP" => 0x23,
        "Enter" => 0x24,
        "KeyL" => 0x25,
        "KeyJ" => 0x26,
        "Quote" => 0x27,
        "KeyK" => 0x28,
        "Semicolon" => 0x29,
        "Backslash" => 0x2A,
        "Comma" => 0x2B,
        "Slash" => 0x2C,
        "KeyN" => 0x2D,
        "KeyM" => 0x2E,
        "Period" => 0x2F,
        "Tab" => 0x30,
        "Space" => 0x31,
        "Backquote" => 0x32,
        "Backspace" => 0x33,
        "Escape" => 0x35,
        "NumpadDecimal" => 0x41,
        "NumpadMultiply" => 0x43,
        "NumpadAdd" => 0x45,
        "NumLock" => 0x47,
        "NumpadDivide" => 0x4B,
        "NumpadEnter" => 0x4C,
        "NumpadSubtract" => 0x4E,
        "NumpadEqual" => 0x51,
        "Numpad0" => 0x52,
        "Numpad1" => 0x53,
        "Numpad2" => 0x54,
        "Numpad3" => 0x55,
        "Numpad4" => 0x56,
        "Numpad5" => 0x57,
        "Numpad6" => 0x58,
        "Numpad7" => 0x59,
        "Numpad8" => 0x5B,
        "Numpad9" => 0x5C,
        "F5" => 0x60,
        "F6" => 0x61,
        "F7" => 0x62,
        "F3" => 0x63,
        "F8" => 0x64,
        "F9" => 0x65,
        "F11" => 0x67,
        "F10" => 0x6D,
        "F12" => 0x6F,
        "Home" => 0x73,
        "PageUp" => 0x74,
        "Delete" => 0x75,
        "F4" => 0x76,
        "End" => 0x77,
        "F2" => 0x78,
        "PageDown" => 0x79,
        "F1" => 0x7A,
        "ArrowLeft" => 0x7B,
        "ArrowRight" => 0x7C,
        "ArrowDown" => 0x7D,
        "ArrowUp" => 0x7E,
        _ => return None,
    })
}

/// The keys held down on the host, by the name each went down under.
///
/// zgx's `on_key_up` says a key's name and not its `code`, so a release is
/// matched to its press by name: a letter whatever its case (Shift let go
/// first turns "A" into "a"), else the one key held, else nothing. What a
/// release can't be matched to stays held until [`Held::release_all`]: the
/// stage losing the keyboard, or the view ending.
#[derive(Debug, Default)]
pub struct Held {
    keys: Vec<(String, u16)>,
}

impl Held {
    /// A key went down: remembered under `name` unless it is held already
    /// (a repeat).
    pub fn press(&mut self, name: &str, keycode: u16) {
        if !self.keys.iter().any(|(_, code)| *code == keycode) {
            self.keys.push((name.to_string(), keycode));
        }
    }

    /// The key that went up, by its name: its keycode, no longer held.
    pub fn release(&mut self, name: &str) -> Option<u16> {
        let at = self
            .keys
            .iter()
            .position(|(held, _)| held == name)
            .or_else(|| self.keys.iter().position(|(held, _)| held.to_lowercase() == name.to_lowercase()))
            .or_else(|| (self.keys.len() == 1).then_some(0))?;
        Some(self.keys.remove(at).1)
    }

    /// Every key still held, let go.
    pub fn release_all(&mut self) -> Vec<u16> {
        self.keys.drain(..).map(|(_, code)| code).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stage() -> Rect {
        Rect { x: 100.0, y: 50.0, w: 800.0, h: 400.0 }
    }

    #[test]
    fn wide_frame_letterboxes_top_and_bottom() {
        // 1600x400 frame in an 800x400 stage: scale 0.5, content 800x200,
        // vertical bars of 100px each.
        let rect = content_rect(stage(), (1600, 400)).expect("fit");
        assert_eq!(rect.x, 100.0);
        assert_eq!(rect.y, 150.0);
        assert_eq!(rect.h, 200.0);
    }

    #[test]
    fn normalize_maps_corners_and_rejects_letterbox() {
        let frame = (1600, 400);
        // Top-left of the picture.
        let (x, y) = normalize((100.0, 150.0), stage(), frame).expect("corner");
        assert!(x.abs() < 1e-6 && y.abs() < 1e-6);
        // Bottom-right of the picture.
        let (x, y) = normalize((900.0, 350.0), stage(), frame).expect("corner");
        assert!((x - 1.0).abs() < 1e-6 && (y - 1.0).abs() < 1e-6);
        // Center.
        let (x, y) = normalize((500.0, 250.0), stage(), frame).expect("center");
        assert!((x - 0.5).abs() < 1e-6 && (y - 0.5).abs() < 1e-6);
        // In the stage but inside the letterbox bar: not the desktop.
        assert!(normalize((500.0, 60.0), stage(), frame).is_none());
        // Outside the stage entirely.
        assert!(normalize((10.0, 10.0), stage(), frame).is_none());
    }

    #[test]
    fn screen_drags_past_the_edge_clamp_onto_the_picture() {
        let frame = (1600, 400);
        // Inside: same as `normalize`.
        assert_eq!(normalize_clamped((500.0, 250.0), stage(), frame), normalize((500.0, 250.0), stage(), frame));
        // In the letterbox above the picture, and far off to the right.
        let (x, y) = normalize_clamped((500.0, 60.0), stage(), frame).unwrap();
        assert!((x - 0.5).abs() < 1e-6 && y == 0.0);
        let (x, y) = normalize_clamped((5000.0, 5000.0), stage(), frame).unwrap();
        assert_eq!((x, y), (1.0, 1.0));
        assert!(normalize_clamped((1.0, 1.0), stage(), (0, 0)).is_none());
    }

    #[test]
    fn screen_modifier_chords_press_and_release_their_own_keys() {
        let none = Modifiers::default();
        let cmd_shift = Modifiers { command: true, shift: true, ..Default::default() };
        let down = modifier_transitions(&none, &cmd_shift);
        assert_eq!(
            down,
            vec![
                ScreenInput::Key { keycode: 0x38, pressed: true, modifiers: wire::SHIFT | wire::COMMAND },
                ScreenInput::Key { keycode: 0x37, pressed: true, modifiers: wire::SHIFT | wire::COMMAND },
            ]
        );
        // Letting go of everything (the window lost the keyboard mid-chord).
        let up = modifier_transitions(&cmd_shift, &none);
        assert_eq!(up.len(), 2);
        assert!(up.iter().all(|event| matches!(event, ScreenInput::Key { pressed: false, modifiers: 0, .. })));
        assert!(modifier_transitions(&cmd_shift, &cmd_shift).is_empty());
    }

    #[test]
    fn degenerate_sizes_never_map() {
        assert!(content_rect(stage(), (0, 1080)).is_none());
        let empty = Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 };
        assert!(content_rect(empty, (1920, 1080)).is_none());
    }

    #[test]
    fn keycodes_cover_the_working_set() {
        assert_eq!(keycode_for("KeyA"), Some(0x00));
        assert_eq!(keycode_for("Enter"), Some(0x24));
        assert_eq!(keycode_for("Space"), Some(0x31));
        assert_eq!(keycode_for("Backspace"), Some(0x33));
        assert_eq!(keycode_for("ArrowLeft"), Some(0x7B));
        assert_eq!(keycode_for("ArrowUp"), Some(0x7E));
        assert_eq!(keycode_for("F12"), Some(0x6F));
        // No macOS keycode: swallowed, never a bogus injection.
        assert_eq!(keycode_for("ContextMenu"), None);
        // The modifier keys go as transitions, never from here.
        assert_eq!(keycode_for("ShiftLeft"), None);
        assert_eq!(keycode_for("MetaLeft"), None);
    }

    #[test]
    fn modifier_bits_match_the_wire_layout() {
        let mods = Modifiers { shift: true, command: true, ..Default::default() };
        assert_eq!(wire_modifier_bits(&mods), wire::SHIFT | wire::COMMAND);
        assert_eq!(wire_modifier_bits(&Modifiers::default()), 0);
        let all = Modifiers { shift: true, control: true, alt: true, command: true };
        assert_eq!(wire_modifier_bits(&all), wire::SHIFT | wire::CONTROL | wire::OPTION | wire::COMMAND);
    }

    #[test]
    fn scroll_points_convert_to_lines_the_wires_way_up() {
        // The content under the wheel moving down 48 points (zgx's sign) is
        // two lines the other way on the wire.
        assert_eq!(scroll_lines(0.0, 48.0), (0.0, -2.0));
        assert_eq!(scroll_lines(-24.0, -72.0), (1.0, 3.0));
    }

    #[test]
    fn buttons_go_by_their_names() {
        assert_eq!(wire_button("left"), Some(ScreenPointerButton::Left));
        assert_eq!(wire_button("right"), Some(ScreenPointerButton::Right));
        assert_eq!(wire_button("middle"), Some(ScreenPointerButton::Middle));
        assert_eq!(wire_button("4"), None);
    }

    /// A release is matched to its press by name (zgx's key-up carries no
    /// code): exactly, then whatever a letter's case, then as the only key
    /// held; and what's left can always be let go at once.
    #[test]
    fn a_key_with_no_physical_key_named_goes_by_its_name() {
        assert_eq!(keycode_of(Some("KeyQ"), "a"), Some(0x0C), "the physical key wins");
        assert_eq!(keycode_of(None, "a"), Some(0x00));
        assert_eq!(keycode_of(Some(""), "A"), Some(0x00));
        assert_eq!(keycode_of(None, "7"), Some(0x1A));
        assert_eq!(keycode_of(None, " "), Some(0x31));
        assert_eq!(keycode_of(None, "Enter"), Some(0x24));
        assert_eq!(keycode_of(None, "é"), None);
        assert_eq!(keycode_of(None, ""), None);
    }

    #[test]
    fn a_key_let_go_is_the_one_that_went_down() {
        let mut held = Held::default();
        held.press("a", 0x00);
        held.press("a", 0x00); // (a repeat)
        held.press("ArrowLeft", 0x7B);
        assert_eq!(held.release("ArrowLeft"), Some(0x7B));
        assert_eq!(held.release("ArrowLeft"), Some(0x00), "the only key held");
        assert_eq!(held.release("a"), None, "nothing is held");

        // Shift let go before the letter: "A" went down, "a" comes up.
        held.press("A", 0x00);
        held.press("b", 0x0B);
        assert_eq!(held.release("a"), Some(0x00));
        assert_eq!(held.release_all(), vec![0x0B]);
        assert!(held.release_all().is_empty());

        // Two held and a name neither went down under: nothing is guessed.
        held.press("1", 0x12);
        held.press("2", 0x13);
        assert_eq!(held.release("!"), None);
        assert_eq!(held.release_all(), vec![0x12, 0x13]);
    }
}

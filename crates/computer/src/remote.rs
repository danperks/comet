//! Raw, stateful input injection for live remote control.
//!
//! The crate-root helpers ([`crate::click`], [`crate::drag`]) are built for an
//! agent driving the desktop: they sleep between the halves of a gesture so
//! apps read them as human. A remote-control viewer is the opposite case — the
//! gesture timing already happened on the viewer's side, and every sleep here
//! adds glass-to-glass latency. Nothing in this module sleeps.
//!
//! State matters because raw events arrive as independent moves, presses, and
//! releases: a move while a button is held must post as a drag, a second press
//! close to the first must carry click-state 2 so macOS sees a double click,
//! and fractional scroll deltas must accumulate instead of being dropped.
//!
//! Coordinates are global Quartz points, like everything else in this crate.

use crate::{MouseButton, Result};

/// Modifier keys currently held on the viewer's keyboard, applied to every
/// injected event so chords like cmd-click and cmd+C work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RemoteModifiers {
    pub shift: bool,
    pub control: bool,
    pub option: bool,
    pub command: bool,
    pub caps_lock: bool,
    pub function: bool,
}

/// Two presses this close together (and this near each other) are one
/// multi-click. Matches the macOS default double-click time.
const MULTI_CLICK_WINDOW: std::time::Duration = std::time::Duration::from_millis(500);
const MULTI_CLICK_RADIUS: f64 = 5.0;

/// One wheel "line" expressed in pixel-unit scroll distance. Pixel-unit
/// events let fractional trackpad deltas from the viewer scroll smoothly
/// instead of snapping line by line.
const PIXELS_PER_LINE: f64 = 10.0;

pub struct RemoteInput {
    /// Button currently held, so moves post as drags. macOS only carries one
    /// button per drag event; the most recent press wins.
    held: Option<MouseButton>,
    /// Modifier flags from the viewer's last key event, applied to mouse
    /// events too (cmd-click, shift-drag).
    modifiers: RemoteModifiers,
    /// Multi-click detection: ordinal of the last press and where/when it was.
    click_state: i64,
    last_press_at: Option<std::time::Instant>,
    last_press_pos: (f64, f64),
    last_press_button: MouseButton,
    /// Fractional scroll remainders, in pixels, kept so sub-line deltas
    /// accumulate instead of vanishing in integer rounding.
    scroll_rem_x: f64,
    scroll_rem_y: f64,
    /// Where the pointer last was, so teardown can release a held button in
    /// place when the viewer vanishes mid-drag.
    last_pos: (f64, f64),
}

impl RemoteInput {
    #[must_use]
    pub fn new() -> Self {
        Self {
            held: None,
            modifiers: RemoteModifiers::default(),
            click_state: 1,
            last_press_at: None,
            last_press_pos: (0.0, 0.0),
            last_press_button: MouseButton::Left,
            scroll_rem_x: 0.0,
            scroll_rem_y: 0.0,
            last_pos: (0.0, 0.0),
        }
    }

    /// Moves the pointer; posts a drag when a button is held.
    ///
    /// # Errors
    ///
    /// Returns an error when accessibility permission is missing or the event
    /// cannot be posted.
    pub fn pointer_move(&mut self, x: f64, y: f64) -> Result<()> {
        self.last_pos = (x, y);
        platform::pointer_move(x, y, self.held, self.modifiers)
    }

    /// Presses or releases a button at a point, tracking multi-click state.
    ///
    /// # Errors
    ///
    /// Returns an error when accessibility permission is missing or the event
    /// cannot be posted.
    pub fn pointer_button(
        &mut self,
        button: MouseButton,
        pressed: bool,
        x: f64,
        y: f64,
    ) -> Result<()> {
        self.last_pos = (x, y);
        if pressed {
            self.advance_click_state(button, x, y, std::time::Instant::now());
            self.held = Some(button);
        } else if self.held == Some(button) {
            self.held = None;
        }
        platform::pointer_button(button, pressed, x, y, self.click_state, self.modifiers)
    }

    /// Updates the multi-click ordinal for a press at `now`. Separated from
    /// posting so the window logic is testable with controlled clocks.
    fn advance_click_state(
        &mut self,
        button: MouseButton,
        x: f64,
        y: f64,
        now: std::time::Instant,
    ) {
        let near = (x - self.last_press_pos.0).abs() <= MULTI_CLICK_RADIUS
            && (y - self.last_press_pos.1).abs() <= MULTI_CLICK_RADIUS;
        let quick = self
            .last_press_at
            .is_some_and(|at| now.duration_since(at) <= MULTI_CLICK_WINDOW);
        self.click_state = if quick && near && button == self.last_press_button {
            (self.click_state % 3) + 1
        } else {
            1
        };
        self.last_press_at = Some(now);
        self.last_press_pos = (x, y);
        self.last_press_button = button;
    }

    /// Scrolls at a point. Deltas are in lines; positive `dy` scrolls content
    /// up. Fractional remainders carry over to the next call.
    ///
    /// # Errors
    ///
    /// Returns an error when accessibility permission is missing or the event
    /// cannot be posted.
    pub fn scroll(&mut self, dx_lines: f64, dy_lines: f64, x: f64, y: f64) -> Result<()> {
        let total_x = dx_lines.mul_add(PIXELS_PER_LINE, self.scroll_rem_x);
        let total_y = dy_lines.mul_add(PIXELS_PER_LINE, self.scroll_rem_y);
        let emit_x = total_x.trunc();
        let emit_y = total_y.trunc();
        self.scroll_rem_x = total_x - emit_x;
        self.scroll_rem_y = total_y - emit_y;
        #[allow(clippy::cast_possible_truncation)]
        let (emit_x, emit_y) = (emit_x as i32, emit_y as i32);
        if emit_x == 0 && emit_y == 0 {
            return Ok(());
        }
        platform::scroll_pixels(x, y, emit_x, emit_y, self.modifiers)
    }

    /// Presses or releases one key. `keycode` is a macOS virtual keycode; the
    /// modifiers are remembered and applied to subsequent mouse events.
    ///
    /// # Errors
    ///
    /// Returns an error when accessibility permission is missing or the event
    /// cannot be posted.
    pub fn key(&mut self, keycode: u16, pressed: bool, modifiers: RemoteModifiers) -> Result<()> {
        self.modifiers = modifiers;
        platform::key(keycode, pressed, modifiers)
    }
}

impl Drop for RemoteInput {
    /// A viewer that vanishes mid-drag (connection drop, app kill) must not
    /// leave the host's mouse button stuck down.
    fn drop(&mut self) {
        if let Some(button) = self.held.take() {
            let (x, y) = self.last_pos;
            let _ = platform::pointer_button(button, false, x, y, 1, self.modifiers);
        }
    }
}

impl Default for RemoteInput {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use core_graphics::event::{
        CGEvent, CGEventFlags, CGEventTapLocation, CGEventType, CGMouseButton, EventField,
        ScrollEventUnit,
    };
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    use core_graphics::geometry::CGPoint;

    use super::RemoteModifiers;
    use crate::{ComputerError, MouseButton, Result};

    fn ensure_accessibility() -> Result<()> {
        if crate::accessibility_permission().is_granted() {
            Ok(())
        } else {
            Err(ComputerError::AccessibilityDenied)
        }
    }

    fn source() -> Result<CGEventSource> {
        CGEventSource::new(CGEventSourceStateID::HIDSystemState)
            .map_err(|()| ComputerError::Os("could not create a CGEventSource".into()))
    }

    fn flags(modifiers: RemoteModifiers) -> CGEventFlags {
        let mut out = CGEventFlags::CGEventFlagNull;
        if modifiers.shift {
            out |= CGEventFlags::CGEventFlagShift;
        }
        if modifiers.control {
            out |= CGEventFlags::CGEventFlagControl;
        }
        if modifiers.option {
            out |= CGEventFlags::CGEventFlagAlternate;
        }
        if modifiers.command {
            out |= CGEventFlags::CGEventFlagCommand;
        }
        if modifiers.caps_lock {
            out |= CGEventFlags::CGEventFlagAlphaShift;
        }
        if modifiers.function {
            out |= CGEventFlags::CGEventFlagSecondaryFn;
        }
        out
    }

    const fn cg_button(button: MouseButton) -> CGMouseButton {
        match button {
            MouseButton::Left => CGMouseButton::Left,
            MouseButton::Right => CGMouseButton::Right,
            MouseButton::Middle => CGMouseButton::Center,
        }
    }

    pub(super) fn pointer_move(
        x: f64,
        y: f64,
        held: Option<MouseButton>,
        modifiers: RemoteModifiers,
    ) -> Result<()> {
        ensure_accessibility()?;
        let (event_type, button) = match held {
            None => (CGEventType::MouseMoved, CGMouseButton::Left),
            Some(MouseButton::Left) => (CGEventType::LeftMouseDragged, CGMouseButton::Left),
            Some(MouseButton::Right) => (CGEventType::RightMouseDragged, CGMouseButton::Right),
            Some(MouseButton::Middle) => (CGEventType::OtherMouseDragged, CGMouseButton::Center),
        };
        let event = CGEvent::new_mouse_event(source()?, event_type, CGPoint::new(x, y), button)
            .map_err(|()| ComputerError::Os("could not create a mouse event".into()))?;
        event.set_flags(flags(modifiers));
        event.post(CGEventTapLocation::HID);
        Ok(())
    }

    pub(super) fn pointer_button(
        button: MouseButton,
        pressed: bool,
        x: f64,
        y: f64,
        click_state: i64,
        modifiers: RemoteModifiers,
    ) -> Result<()> {
        ensure_accessibility()?;
        let event_type = match (button, pressed) {
            (MouseButton::Left, true) => CGEventType::LeftMouseDown,
            (MouseButton::Left, false) => CGEventType::LeftMouseUp,
            (MouseButton::Right, true) => CGEventType::RightMouseDown,
            (MouseButton::Right, false) => CGEventType::RightMouseUp,
            (MouseButton::Middle, true) => CGEventType::OtherMouseDown,
            (MouseButton::Middle, false) => CGEventType::OtherMouseUp,
        };
        let event =
            CGEvent::new_mouse_event(source()?, event_type, CGPoint::new(x, y), cg_button(button))
                .map_err(|()| ComputerError::Os("could not create a mouse event".into()))?;
        event.set_flags(flags(modifiers));
        event.set_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE, click_state);
        event.post(CGEventTapLocation::HID);
        Ok(())
    }

    pub(super) fn scroll_pixels(
        x: f64,
        y: f64,
        dx: i32,
        dy: i32,
        modifiers: RemoteModifiers,
    ) -> Result<()> {
        ensure_accessibility()?;
        // Scroll events land under the cursor, so put it where the viewer is
        // pointing first.
        pointer_move(x, y, None, modifiers)?;
        let event = CGEvent::new_scroll_event(source()?, ScrollEventUnit::PIXEL, 2, dy, dx, 0)
            .map_err(|()| ComputerError::Os("could not create a scroll event".into()))?;
        event.set_flags(flags(modifiers));
        event.post(CGEventTapLocation::HID);
        Ok(())
    }

    pub(super) fn key(keycode: u16, pressed: bool, modifiers: RemoteModifiers) -> Result<()> {
        ensure_accessibility()?;
        let event = CGEvent::new_keyboard_event(source()?, keycode, pressed)
            .map_err(|()| ComputerError::Os("could not create a keyboard event".into()))?;
        event.set_flags(flags(modifiers));
        event.post(CGEventTapLocation::HID);
        Ok(())
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use super::RemoteModifiers;
    use crate::{ComputerError, MouseButton, Result};

    pub(super) const fn pointer_move(
        _x: f64,
        _y: f64,
        _held: Option<MouseButton>,
        _modifiers: RemoteModifiers,
    ) -> Result<()> {
        Err(ComputerError::Unsupported)
    }

    pub(super) const fn pointer_button(
        _button: MouseButton,
        _pressed: bool,
        _x: f64,
        _y: f64,
        _click_state: i64,
        _modifiers: RemoteModifiers,
    ) -> Result<()> {
        Err(ComputerError::Unsupported)
    }

    pub(super) const fn scroll_pixels(
        _x: f64,
        _y: f64,
        _dx: i32,
        _dy: i32,
        _modifiers: RemoteModifiers,
    ) -> Result<()> {
        Err(ComputerError::Unsupported)
    }

    pub(super) const fn key(
        _keycode: u16,
        _pressed: bool,
        _modifiers: RemoteModifiers,
    ) -> Result<()> {
        Err(ComputerError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scroll_accumulates_fractional_lines() {
        let mut input = RemoteInput::new();
        // 0.04 lines = 0.4px: below one pixel, nothing to emit, no error even
        // without accessibility permission because the emit short-circuits.
        input.scroll(0.0, 0.04, 100.0, 100.0).expect("sub-pixel");
        assert!((input.scroll_rem_y - 0.4).abs() < 1e-9);
        assert_eq!(input.scroll_rem_x, 0.0);
    }

    #[test]
    fn multi_click_ordinal_advances_and_resets() {
        // Drive the ordinal state machine with a controlled clock; wall-time
        // gaps on a loaded machine must not expire the double-click window.
        let mut input = RemoteInput::new();
        let start = std::time::Instant::now();
        let tick = std::time::Duration::from_millis(100);

        input.advance_click_state(MouseButton::Left, 10.0, 10.0, start);
        assert_eq!(input.click_state, 1);
        input.advance_click_state(MouseButton::Left, 11.0, 10.0, start + tick);
        assert_eq!(input.click_state, 2, "nearby quick press is a double");
        input.advance_click_state(MouseButton::Left, 11.0, 10.0, start + tick * 2);
        assert_eq!(input.click_state, 3, "third press is a triple");
        input.advance_click_state(MouseButton::Left, 11.0, 10.0, start + tick * 3);
        assert_eq!(input.click_state, 1, "ordinal wraps after a triple");
        input.advance_click_state(MouseButton::Left, 500.0, 10.0, start + tick * 4);
        assert_eq!(input.click_state, 1, "far press starts over");
        input.advance_click_state(MouseButton::Right, 500.0, 10.0, start + tick * 5);
        assert_eq!(input.click_state, 1, "other button starts over");
        input.advance_click_state(
            MouseButton::Right,
            500.0,
            10.0,
            start + tick * 5 + std::time::Duration::from_secs(2),
        );
        assert_eq!(input.click_state, 1, "slow press starts over");
    }

    #[test]
    fn release_clears_the_held_button_only_for_that_button() {
        let mut input = RemoteInput::new();
        let _ = input.pointer_button(MouseButton::Left, true, 0.0, 0.0);
        assert_eq!(input.held, Some(MouseButton::Left));
        let _ = input.pointer_button(MouseButton::Right, false, 0.0, 0.0);
        assert_eq!(input.held, Some(MouseButton::Left), "wrong-button release");
        let _ = input.pointer_button(MouseButton::Left, false, 0.0, 0.0);
        assert_eq!(input.held, None);
    }
}

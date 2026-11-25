//! macOS input synthesis via `CGEvent`, and window inspection via the window
//! server's own list.
//!
//! Posting input requires Accessibility permission. macOS does not fail the
//! call when it is missing — it silently drops the event — so every entry
//! point checks first and returns a typed error instead of appearing to work.

use std::{ffi::c_void, process::Command, thread::sleep, time::Duration};

use core_foundation::{
    base::{CFType, TCFType},
    boolean::CFBoolean,
    dictionary::{CFDictionary, CFDictionaryRef},
    number::CFNumber,
    string::{CFString, CFStringRef},
};
use core_graphics::{
    event::{
        CGEvent, CGEventFlags, CGEventTapLocation, CGEventType, CGMouseButton, EventField,
        ScrollEventUnit,
    },
    event_source::{CGEventSource, CGEventSourceStateID},
    geometry::CGPoint,
    window::{
        copy_window_info, kCGNullWindowID, kCGWindowBounds, kCGWindowLayer,
        kCGWindowListExcludeDesktopElements, kCGWindowListOptionOnScreenOnly, kCGWindowName,
        kCGWindowOwnerName, kCGWindowOwnerPID,
    },
};

use crate::{ComputerError, KeyChord, Modifier, MouseButton, PermissionState, Result, WindowInfo};

/// Breathing room between the halves of a press so the target app sees them as
/// a gesture rather than a single confusing instant.
const PRESS_GAP: Duration = Duration::from_millis(14);
/// After moving, before pressing: hover states and tooltips need a moment, and
/// some controls only accept a click once they have seen the cursor arrive.
const MOVE_SETTLE: Duration = Duration::from_millis(24);
/// A drag is sampled into this many moves so gesture recognisers see motion.
const DRAG_STEPS: u32 = 24;
const DRAG_STEP_GAP: Duration = Duration::from_millis(9);
/// Unicode is delivered in chunks; long strings in one event confuse some apps.
const TYPE_CHUNK: usize = 16;
const TYPE_GAP: Duration = Duration::from_millis(8);

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> bool;
    static kAXTrustedCheckOptionPrompt: CFStringRef;
}

pub(crate) fn accessibility_permission() -> PermissionState {
    if unsafe { AXIsProcessTrusted() } {
        PermissionState::Granted
    } else {
        PermissionState::Denied
    }
}

pub(crate) fn request_accessibility_permission() -> PermissionState {
    let key = unsafe { CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt) };
    let options =
        CFDictionary::from_CFType_pairs(&[(key.as_CFType(), CFBoolean::true_value().as_CFType())]);
    if unsafe { AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef()) } {
        PermissionState::Granted
    } else {
        PermissionState::Denied
    }
}

fn ensure_accessibility() -> Result<()> {
    if accessibility_permission().is_granted() {
        Ok(())
    } else {
        Err(ComputerError::AccessibilityDenied)
    }
}

fn source() -> Result<CGEventSource> {
    CGEventSource::new(CGEventSourceStateID::HIDSystemState)
        .map_err(|()| ComputerError::Os("could not create a CGEventSource".into()))
}

fn flags_for(modifiers: &[Modifier]) -> CGEventFlags {
    modifiers
        .iter()
        .fold(CGEventFlags::CGEventFlagNull, |flags, modifier| {
            flags
                | match modifier {
                    Modifier::Command => CGEventFlags::CGEventFlagCommand,
                    Modifier::Shift => CGEventFlags::CGEventFlagShift,
                    Modifier::Option => CGEventFlags::CGEventFlagAlternate,
                    Modifier::Control => CGEventFlags::CGEventFlagControl,
                    Modifier::Function => CGEventFlags::CGEventFlagSecondaryFn,
                }
        })
}

const fn button_events(
    button: MouseButton,
) -> (CGEventType, CGEventType, CGEventType, CGMouseButton) {
    match button {
        MouseButton::Left => (
            CGEventType::LeftMouseDown,
            CGEventType::LeftMouseUp,
            CGEventType::LeftMouseDragged,
            CGMouseButton::Left,
        ),
        MouseButton::Right => (
            CGEventType::RightMouseDown,
            CGEventType::RightMouseUp,
            CGEventType::RightMouseDragged,
            CGMouseButton::Right,
        ),
        MouseButton::Middle => (
            CGEventType::OtherMouseDown,
            CGEventType::OtherMouseUp,
            CGEventType::OtherMouseDragged,
            CGMouseButton::Center,
        ),
    }
}

fn post_mouse(
    event_type: CGEventType,
    point: CGPoint,
    button: CGMouseButton,
    flags: CGEventFlags,
    click_state: Option<i64>,
) -> Result<()> {
    let event = CGEvent::new_mouse_event(source()?, event_type, point, button)
        .map_err(|()| ComputerError::Os("could not create a mouse event".into()))?;
    event.set_flags(flags);
    if let Some(state) = click_state {
        event.set_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE, state);
    }
    event.post(CGEventTapLocation::HID);
    Ok(())
}

pub(crate) fn cursor_position() -> Result<(f64, f64)> {
    let event = CGEvent::new(source()?)
        .map_err(|()| ComputerError::Os("could not read the cursor location".into()))?;
    let point = event.location();
    Ok((point.x, point.y))
}

pub(crate) fn move_cursor(x: f64, y: f64) -> Result<()> {
    ensure_accessibility()?;
    post_mouse(
        CGEventType::MouseMoved,
        CGPoint::new(x, y),
        CGMouseButton::Left,
        CGEventFlags::CGEventFlagNull,
        None,
    )
}

pub(crate) fn click(
    x: f64,
    y: f64,
    button: MouseButton,
    count: u8,
    modifiers: &[Modifier],
) -> Result<()> {
    ensure_accessibility()?;
    let point = CGPoint::new(x, y);
    let flags = flags_for(modifiers);
    let (down, up, _, cg_button) = button_events(button);

    post_mouse(
        CGEventType::MouseMoved,
        point,
        cg_button,
        CGEventFlags::CGEventFlagNull,
        None,
    )?;
    sleep(MOVE_SETTLE);

    // Each press carries its ordinal, which is how macOS distinguishes a
    // double click from two clicks that happen to be close together.
    for click_state in 1..=i64::from(count) {
        post_mouse(down, point, cg_button, flags, Some(click_state))?;
        sleep(PRESS_GAP);
        post_mouse(up, point, cg_button, flags, Some(click_state))?;
        if click_state < i64::from(count) {
            sleep(PRESS_GAP);
        }
    }
    Ok(())
}

pub(crate) fn drag(
    from: (f64, f64),
    to: (f64, f64),
    button: MouseButton,
    modifiers: &[Modifier],
) -> Result<()> {
    ensure_accessibility()?;
    let flags = flags_for(modifiers);
    let (down, up, dragged, cg_button) = button_events(button);
    let start = CGPoint::new(from.0, from.1);

    post_mouse(
        CGEventType::MouseMoved,
        start,
        cg_button,
        CGEventFlags::CGEventFlagNull,
        None,
    )?;
    sleep(MOVE_SETTLE);
    post_mouse(down, start, cg_button, flags, Some(1))?;
    sleep(PRESS_GAP);

    for step in 1..=DRAG_STEPS {
        let progress = f64::from(step) / f64::from(DRAG_STEPS);
        let point = CGPoint::new(
            from.0 + (to.0 - from.0) * progress,
            from.1 + (to.1 - from.1) * progress,
        );
        post_mouse(dragged, point, cg_button, flags, Some(1))?;
        sleep(DRAG_STEP_GAP);
    }

    let end = CGPoint::new(to.0, to.1);
    post_mouse(up, end, cg_button, flags, Some(1))?;
    Ok(())
}

pub(crate) fn scroll(x: f64, y: f64, dx: i32, dy: i32) -> Result<()> {
    ensure_accessibility()?;
    post_mouse(
        CGEventType::MouseMoved,
        CGPoint::new(x, y),
        CGMouseButton::Left,
        CGEventFlags::CGEventFlagNull,
        None,
    )?;
    sleep(MOVE_SETTLE);

    let event = CGEvent::new_scroll_event(source()?, ScrollEventUnit::PIXEL, 2, dy, dx, 0)
        .map_err(|()| ComputerError::Os("could not create a scroll event".into()))?;
    event.post(CGEventTapLocation::HID);
    Ok(())
}

pub(crate) fn type_text(text: &str) -> Result<()> {
    ensure_accessibility()?;
    // A newline inside a unicode payload is frequently swallowed, so lines are
    // typed as text and the breaks between them as real Return presses.
    let mut lines = text.split('\n').peekable();
    while let Some(line) = lines.next() {
        for chunk in chunks(line, TYPE_CHUNK) {
            post_unicode(&chunk)?;
            sleep(TYPE_GAP);
        }
        if lines.peek().is_some() {
            press_key_code(0x24, CGEventFlags::CGEventFlagNull)?;
        }
    }
    Ok(())
}

fn chunks(input: &str, size: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    for character in input.chars() {
        current.push(character);
        if current.chars().count() >= size {
            out.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

fn post_unicode(text: &str) -> Result<()> {
    for down in [true, false] {
        let event = CGEvent::new_keyboard_event(source()?, 0, down)
            .map_err(|()| ComputerError::Os("could not create a keyboard event".into()))?;
        event.set_string(text);
        event.post(CGEventTapLocation::HID);
    }
    Ok(())
}

fn press_key_code(key_code: u16, flags: CGEventFlags) -> Result<()> {
    for down in [true, false] {
        let event = CGEvent::new_keyboard_event(source()?, key_code, down)
            .map_err(|()| ComputerError::Os("could not create a keyboard event".into()))?;
        event.set_flags(flags);
        event.post(CGEventTapLocation::HID);
        if down {
            sleep(PRESS_GAP);
        }
    }
    Ok(())
}

pub(crate) fn press_chord(chord: &KeyChord, count: u8) -> Result<()> {
    ensure_accessibility()?;
    let flags = flags_for(&chord.modifiers);
    for index in 0..count {
        press_key_code(chord.key_code, flags)?;
        if index + 1 < count {
            sleep(PRESS_GAP);
        }
    }
    Ok(())
}

pub(crate) fn windows() -> Result<Vec<WindowInfo>> {
    let options = kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements;
    let array = copy_window_info(options, kCGNullWindowID)
        .ok_or_else(|| ComputerError::Os("the window server returned no window list".into()))?;

    let mut windows = Vec::new();
    for item in array.iter() {
        let dictionary: CFDictionary<CFString, CFType> =
            unsafe { CFDictionary::wrap_under_get_rule((*item).cast::<c_void>().cast()) };
        if let Some(window) = window_from_dictionary(&dictionary) {
            windows.push(window);
        }
    }
    Ok(windows)
}

/// A window-server dictionary read as CF values. Keys are `CFString`s and
/// every value is inspected as a `CFType` first, so a missing or unexpected
/// entry drops the window rather than being trusted as the wrong type.
type CFDict = CFDictionary<CFString, CFType>;

fn window_from_dictionary(dictionary: &CFDict) -> Option<WindowInfo> {
    let app = string_value(dictionary, &cf_key(unsafe { kCGWindowOwnerName }))?;
    let bounds = sub_dictionary(dictionary, &cf_key(unsafe { kCGWindowBounds }))?;
    Some(WindowInfo {
        app,
        title: string_value(dictionary, &cf_key(unsafe { kCGWindowName })).unwrap_or_default(),
        pid: int_value(dictionary, &cf_key(unsafe { kCGWindowOwnerPID })).unwrap_or_default(),
        layer: int_value(dictionary, &cf_key(unsafe { kCGWindowLayer })).unwrap_or_default(),
        x: number_value(&bounds, &CFString::new("X"))?,
        y: number_value(&bounds, &CFString::new("Y"))?,
        width: number_value(&bounds, &CFString::new("Width"))?,
        height: number_value(&bounds, &CFString::new("Height"))?,
    })
}

fn cf_key(key: CFStringRef) -> CFString {
    unsafe { CFString::wrap_under_get_rule(key) }
}

fn string_value(dictionary: &CFDict, key: &CFString) -> Option<String> {
    dictionary
        .find(key)
        .and_then(|value| value.downcast::<CFString>())
        .map(|value| value.to_string())
}

fn number_value(dictionary: &CFDict, key: &CFString) -> Option<f64> {
    dictionary
        .find(key)
        .and_then(|value| value.downcast::<CFNumber>())
        .and_then(|value| value.to_f64())
}

fn int_value(dictionary: &CFDict, key: &CFString) -> Option<i32> {
    dictionary
        .find(key)
        .and_then(|value| value.downcast::<CFNumber>())
        .and_then(|value| value.to_i64())
        .and_then(|value| i32::try_from(value).ok())
}

/// Re-reads a nested dictionary with `CFString`/`CFType` parameters. The
/// downcast proves the value really is a dictionary; only the phantom types
/// change, and every value is still read back as a `CFType`.
fn sub_dictionary(dictionary: &CFDict, key: &CFString) -> Option<CFDict> {
    let nested = dictionary
        .find(key)
        .and_then(|value| value.downcast::<CFDictionary<*const c_void, *const c_void>>())?;
    Some(unsafe { CFDictionary::wrap_under_get_rule(nested.as_concrete_TypeRef()) })
}

pub(crate) fn launch_app(name: &str) -> Result<()> {
    // `open` resolves names, paths, and bundle identifiers, and brings an
    // already-running app forward instead of starting a second copy.
    let mut command = Command::new("/usr/bin/open");
    if name.contains('.') && !name.ends_with(".app") {
        command.arg("-b");
    } else {
        command.arg("-a");
    }
    run_open(command.arg(name), name)
}

pub(crate) fn open_url(url: &str) -> Result<()> {
    run_open(Command::new("/usr/bin/open").arg(url), url)
}

fn run_open(command: &mut Command, target: &str) -> Result<()> {
    let output = command
        .output()
        .map_err(|error| ComputerError::Os(format!("could not run open: {error}")))?;
    if output.status.success() {
        return Ok(());
    }
    let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    Err(ComputerError::InvalidAction(format!(
        "could not open {target:?}: {}",
        if detail.is_empty() {
            "no such application".to_owned()
        } else {
            detail
        }
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_text_into_chunks_without_dropping_characters() {
        assert_eq!(chunks("", 4), Vec::<String>::new());
        assert_eq!(chunks("abc", 4), vec!["abc".to_owned()]);
        assert_eq!(
            chunks("abcdefghi", 4),
            vec!["abcd".to_owned(), "efgh".to_owned(), "i".to_owned()]
        );
    }

    #[test]
    fn chunks_count_characters_not_bytes() {
        let chunked = chunks("héllo wörld", 4);
        assert_eq!(chunked.concat(), "héllo wörld");
        assert!(chunked.iter().all(|chunk| chunk.chars().count() <= 4));
    }

    #[test]
    fn modifier_flags_combine() {
        let flags = flags_for(&[Modifier::Command, Modifier::Shift]);
        assert!(flags.contains(CGEventFlags::CGEventFlagCommand));
        assert!(flags.contains(CGEventFlags::CGEventFlagShift));
        assert!(!flags.contains(CGEventFlags::CGEventFlagControl));
    }
}

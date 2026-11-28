//! Key chord parsing: `"cmd+shift+4"` → modifier flags plus a virtual keycode.
//!
//! Kept free of platform types so the whole table is testable anywhere, and so
//! a bad chord is rejected with a useful message before any event is posted.

use crate::ComputerError;

/// A modifier that is held while the chord's key is pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Modifier {
    Command,
    Shift,
    Option,
    Control,
    Function,
}

impl Modifier {
    /// Reads a modifier name. Returns `None` for anything else, including key
    /// names, so callers can tell the two apart.
    #[must_use]
    pub fn parse(token: &str) -> Option<Self> {
        match token.trim().to_ascii_lowercase().as_str() {
            "cmd" | "command" | "meta" | "super" | "win" => Some(Self::Command),
            "shift" => Some(Self::Shift),
            "alt" | "opt" | "option" => Some(Self::Option),
            "ctrl" | "control" => Some(Self::Control),
            "fn" | "function" => Some(Self::Function),
            _ => None,
        }
    }
}

/// A parsed chord: zero or more modifiers plus exactly one non-modifier key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyChord {
    pub modifiers: Vec<Modifier>,
    pub key_code: u16,
}

/// Parses a chord such as `"cmd+c"`, `"Return"`, or `"ctrl+alt+delete"`.
///
/// Separators are `+` or `-`, and names are case-insensitive.
///
/// # Errors
///
/// Returns [`ComputerError::InvalidAction`] when the chord is empty, names an
/// unknown key, or does not contain exactly one non-modifier key.
pub fn parse_chord(input: &str) -> Result<KeyChord, ComputerError> {
    let compact: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.is_empty() {
        return Err(ComputerError::InvalidAction("key chord was empty".into()));
    }

    let mut modifiers = Vec::new();
    let mut key_code = None;
    for token in tokenize(&compact) {
        let lower = token.to_ascii_lowercase();
        if let Some(modifier) = Modifier::parse(&lower) {
            if !modifiers.contains(&modifier) {
                modifiers.push(modifier);
            }
            continue;
        }
        let code = key_code_for(&lower).ok_or_else(|| {
            ComputerError::InvalidAction(format!(
                "unknown key {token:?} in chord {input:?}; use a name like `return`, `tab`, \
                 `escape`, `f5`, `left`, or a single character, and use the type action for text"
            ))
        })?;
        if key_code.replace(code).is_some() {
            return Err(ComputerError::InvalidAction(format!(
                "chord {input:?} names more than one key; hold modifiers with `+`, e.g. `cmd+shift+4`"
            )));
        }
    }

    key_code.map_or_else(
        || {
            Err(ComputerError::InvalidAction(format!(
                "chord {input:?} is only modifiers and has no key to press"
            )))
        },
        |key_code| {
            modifiers.sort_unstable();
            Ok(KeyChord {
                modifiers,
                key_code,
            })
        },
    )
}

/// Splits a whitespace-free chord on `+` and `-`.
///
/// Those characters are also keys, which is the whole difficulty: `cmd+-`
/// zooms out. A separator only separates when something precedes it, so the
/// second character of `cmd+-` is read as the key it is.
fn tokenize(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    for character in input.chars() {
        if matches!(character, '+' | '-') {
            if current.is_empty() {
                tokens.push(character.to_string());
            } else {
                tokens.push(std::mem::take(&mut current));
            }
        } else {
            current.push(character);
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// Maps a lowercase key name to its macOS virtual keycode.
///
/// Codes are layout positions on an ANSI keyboard, which is what `CGEvent`
/// wants; they are stable constants regardless of the user's active layout.
#[allow(clippy::too_many_lines)]
fn key_code_for(name: &str) -> Option<u16> {
    let code = match name {
        "a" => 0x00,
        "s" => 0x01,
        "d" => 0x02,
        "f" => 0x03,
        "h" => 0x04,
        "g" => 0x05,
        "z" => 0x06,
        "x" => 0x07,
        "c" => 0x08,
        "v" => 0x09,
        "b" => 0x0B,
        "q" => 0x0C,
        "w" => 0x0D,
        "e" => 0x0E,
        "r" => 0x0F,
        "y" => 0x10,
        "t" => 0x11,
        "1" => 0x12,
        "2" => 0x13,
        "3" => 0x14,
        "4" => 0x15,
        "6" => 0x16,
        "5" => 0x17,
        // `+` is shift-`=`; callers writing `cmd++` mean zoom in, which is the
        // same key macOS binds without the shift.
        "=" | "equal" | "+" | "plus" => 0x18,
        "9" => 0x19,
        "7" => 0x1A,
        "-" | "minus" => 0x1B,
        "8" => 0x1C,
        "0" => 0x1D,
        "]" | "rightbracket" => 0x1E,
        "o" => 0x1F,
        "u" => 0x20,
        "[" | "leftbracket" => 0x21,
        "i" => 0x22,
        "p" => 0x23,
        "l" => 0x25,
        "j" => 0x26,
        "'" | "quote" => 0x27,
        "k" => 0x28,
        ";" | "semicolon" => 0x29,
        "\\" | "backslash" => 0x2A,
        "," | "comma" => 0x2B,
        "/" | "slash" => 0x2C,
        "n" => 0x2D,
        "m" => 0x2E,
        "." | "period" => 0x2F,
        "`" | "grave" | "backtick" => 0x32,

        "return" | "enter" => 0x24,
        "tab" => 0x30,
        "space" | "spacebar" => 0x31,
        "delete" | "backspace" => 0x33,
        "escape" | "esc" => 0x35,
        "capslock" => 0x39,
        "forwarddelete" | "del" => 0x75,
        "help" | "insert" => 0x72,
        "home" => 0x73,
        "pageup" | "pgup" => 0x74,
        "end" => 0x77,
        "pagedown" | "pgdn" => 0x79,
        "left" | "arrowleft" => 0x7B,
        "right" | "arrowright" => 0x7C,
        "down" | "arrowdown" => 0x7D,
        "up" | "arrowup" => 0x7E,
        "keypadenter" => 0x4C,

        "f1" => 0x7A,
        "f2" => 0x78,
        "f3" => 0x63,
        "f4" => 0x76,
        "f5" => 0x60,
        "f6" => 0x61,
        "f7" => 0x62,
        "f8" => 0x64,
        "f9" => 0x65,
        "f10" => 0x6D,
        "f11" => 0x67,
        "f12" => 0x6F,
        "f13" => 0x69,
        "f14" => 0x6B,
        "f15" => 0x71,
        "f16" => 0x6A,
        "f17" => 0x40,
        "f18" => 0x4F,
        "f19" => 0x50,
        "f20" => 0x5A,
        _ => return None,
    };
    Some(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_plain_key_by_name() {
        let chord = parse_chord("Return").expect("chord");
        assert_eq!(chord.modifiers, Vec::new());
        assert_eq!(chord.key_code, 0x24);
    }

    #[test]
    fn parses_modifiers_case_insensitively_and_dedupes() {
        let chord = parse_chord("CMD+Shift+cmd+4").expect("chord");
        assert_eq!(chord.modifiers, vec![Modifier::Command, Modifier::Shift]);
        assert_eq!(chord.key_code, 0x15);
    }

    #[test]
    fn accepts_hyphen_as_a_separator_and_a_bare_hyphen_as_a_key() {
        assert_eq!(parse_chord("ctrl-c").expect("chord").key_code, 0x08);
        let minus = parse_chord("-").expect("chord");
        assert_eq!(minus.key_code, 0x1B);
        assert_eq!(minus.modifiers, Vec::new());
    }

    #[test]
    fn reads_zoom_chords_where_the_key_is_also_the_separator() {
        let zoom_out = parse_chord("cmd+-").expect("zoom out");
        assert_eq!(zoom_out.modifiers, vec![Modifier::Command]);
        assert_eq!(zoom_out.key_code, 0x1B);

        let zoom_in = parse_chord("cmd++").expect("zoom in");
        assert_eq!(zoom_in.modifiers, vec![Modifier::Command]);
        assert_eq!(zoom_in.key_code, 0x18);
    }

    #[test]
    fn ignores_whitespace_around_separators() {
        assert_eq!(
            parse_chord(" cmd + shift + c ").expect("chord"),
            parse_chord("cmd+shift+c").expect("chord")
        );
    }

    #[test]
    fn rejects_chords_that_name_no_key_or_several() {
        for input in ["", "   ", "cmd", "cmd+shift"] {
            assert!(matches!(
                parse_chord(input),
                Err(ComputerError::InvalidAction(_))
            ));
        }
        assert!(matches!(
            parse_chord("a+b"),
            Err(ComputerError::InvalidAction(_))
        ));
    }

    #[test]
    fn rejects_unknown_key_names_with_guidance() {
        let error = parse_chord("cmd+hello").expect_err("unknown key");
        let ComputerError::InvalidAction(message) = error else {
            panic!("expected an invalid action error");
        };
        assert!(message.contains("unknown key"), "{message}");
        assert!(message.contains("type action"), "{message}");
    }

    #[test]
    fn covers_the_keys_an_agent_reaches_for_first() {
        for name in [
            "tab", "escape", "space", "delete", "up", "down", "left", "right", "f5", "pageup",
            "home", "end",
        ] {
            assert!(parse_chord(name).is_ok(), "{name} should parse");
        }
    }
}

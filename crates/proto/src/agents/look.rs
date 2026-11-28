//! An Agent's look: the icon and tint its tile is drawn with.
//!
//! `AgentRow::icon` holds a name from [`ICONS`] (Solar Icons, Linear weight,
//! the set the app's own glyphs come from) or free text such as an emoji.
//! `AgentRow::tint` holds a key from [`TINTS`]. Each client bundles the icons
//! under these names; a name a client doesn't know (from a newer build)
//! falls back to the name's initial, like an Agent with no icon.

/// The icons offered by the pickers, in picker order.
pub const ICONS: &[&str] = &[
    // Building and shipping.
    "bot",
    "cpu-bolt",
    "programming",
    "code",
    "code-square",
    "git-branch",
    "git-pull-request",
    "bug",
    "test-tube",
    "rocket",
    "bolt",
    "magic-stick",
    "stars",
    "lightbulb",
    "brain",
    "atom",
    // Planning and finding.
    "compass",
    "map",
    "route",
    "target",
    "radar",
    "telescope",
    "flag",
    "kanban",
    "checklist",
    "clipboard-list",
    // Systems.
    "shield-check",
    "key",
    "database",
    "server",
    "cloud",
    "global",
    "box",
    "layers",
    "toolbox",
    "sledgehammer",
    // People and words.
    "document-text",
    "notebook",
    "inbox",
    "chat-round-dots",
    "bell",
    "letter",
    "users-group-rounded",
    "hand-shake",
    // Business.
    "graph-up",
    "pie-chart",
    "wallet",
    "shop",
    "cup-star",
    "crown",
    // For fun.
    "planet",
    "ufo",
    "ghost",
    "cat",
    "leaf",
    "fire",
    "snowflake",
    "sun",
    "moon-stars",
    "palette",
];

/// A tile colour: its stored key, a label, and sRGB (`0xRRGGBB`). One value
/// serves light and dark appearances; tiles draw it at full strength for the
/// glyph over a faint wash of itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tint {
    pub key: &'static str,
    pub label: &'static str,
    pub rgb: u32,
}

/// The tints offered by the pickers. No tint draws the neutral tile.
pub const TINTS: &[Tint] = &[
    Tint {
        key: "red",
        label: "Red",
        rgb: 0xE5484D,
    },
    Tint {
        key: "orange",
        label: "Orange",
        rgb: 0xF76B15,
    },
    Tint {
        key: "amber",
        label: "Amber",
        rgb: 0xE2A336,
    },
    Tint {
        key: "green",
        label: "Green",
        rgb: 0x30A46C,
    },
    Tint {
        key: "teal",
        label: "Teal",
        rgb: 0x12A594,
    },
    Tint {
        key: "cyan",
        label: "Cyan",
        rgb: 0x00A2C7,
    },
    Tint {
        key: "blue",
        label: "Blue",
        rgb: 0x0090FF,
    },
    Tint {
        key: "indigo",
        label: "Indigo",
        rgb: 0x3E63DD,
    },
    Tint {
        key: "violet",
        label: "Violet",
        rgb: 0x8E4EC6,
    },
    Tint {
        key: "pink",
        label: "Pink",
        rgb: 0xD6409F,
    },
    Tint {
        key: "gray",
        label: "Gray",
        rgb: 0x8B8D98,
    },
];

/// Longest free-text icon (an emoji with modifiers, a short mark).
pub const MAX_ICON_CHARS: usize = 16;

/// What a tile shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Glyph {
    /// A name from [`ICONS`].
    Icon(&'static str),
    /// Free text, drawn as is (an emoji).
    Text(String),
    /// The Agent's initial: no icon, or a name this build doesn't have.
    Initial(String),
}

/// The glyph for an Agent with `icon` named `name`.
pub fn glyph(icon: Option<&str>, name: &str) -> Glyph {
    let icon = icon.map(str::trim).filter(|icon| !icon.is_empty());
    if let Some(icon) = icon {
        if let Some(known) = ICONS.iter().find(|known| **known == icon) {
            return Glyph::Icon(known);
        }
        if !looks_like_icon_name(icon) {
            return Glyph::Text(icon.to_owned());
        }
    }
    Glyph::Initial(
        name.trim()
            .chars()
            .next()
            .map(|c| c.to_uppercase().collect())
            .unwrap_or_default(),
    )
}

/// The tint stored under `key`, if this build has it.
pub fn tint(key: Option<&str>) -> Option<Tint> {
    let key = key?.trim();
    TINTS.iter().copied().find(|tint| tint.key == key)
}

/// Bound a client's icon: a known name, or short free text.
pub fn validate_icon(icon: &str) -> Result<(), String> {
    let icon = icon.trim();
    if icon.chars().count() > MAX_ICON_CHARS && !ICONS.contains(&icon) {
        return Err(format!("icon is longer than {MAX_ICON_CHARS} characters"));
    }
    Ok(())
}

/// Bound a client's tint to a key's shape. A key this build doesn't have
/// (from a newer build) is kept and drawn neutral.
pub fn validate_tint(key: &str) -> Result<(), String> {
    let key = key.trim();
    if key.len() > 24 || !looks_like_icon_name(key) {
        return Err(format!("not a tint: {key:?}"));
    }
    Ok(())
}

/// Lowercase ASCII words joined by dashes: an icon name, not free text.
fn looks_like_icon_name(icon: &str) -> bool {
    icon.len() > 1
        && icon
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pickers_offer_about_sixty_distinct_icons() {
        let mut names = ICONS.to_vec();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), ICONS.len());
        assert_eq!(ICONS.len(), 60);
        assert!(ICONS.iter().all(|name| looks_like_icon_name(name)));
    }

    #[test]
    fn tints_have_distinct_keys() {
        let mut keys: Vec<_> = TINTS.iter().map(|tint| tint.key).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), TINTS.len());
    }

    #[test]
    fn glyphs_read_names_text_and_fall_back_to_the_initial() {
        assert_eq!(glyph(Some("rocket"), "Ops"), Glyph::Icon("rocket"));
        assert_eq!(glyph(Some("🤖"), "Ops"), Glyph::Text("🤖".into()));
        assert_eq!(glyph(Some("new-icon-2"), "ops"), Glyph::Initial("O".into()));
        assert_eq!(glyph(None, "ops"), Glyph::Initial("O".into()));
        assert_eq!(glyph(Some("  "), ""), Glyph::Initial(String::new()));
    }

    #[test]
    fn icons_and_tints_are_bounded() {
        assert!(validate_icon("users-group-rounded").is_ok());
        assert!(validate_icon("🚀").is_ok());
        assert!(validate_icon(&"x".repeat(17)).is_err());
        assert!(validate_tint("blue").is_ok());
        assert!(validate_tint("chartreuse").is_ok());
        assert!(validate_tint("#ff0000").is_err());
        assert_eq!(tint(Some("chartreuse")), None);
        assert_eq!(tint(Some("teal")).map(|t| t.rgb), Some(0x12A594));
        assert_eq!(tint(None), None);
    }
}

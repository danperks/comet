//! Account-scoped transcript density (Summary / In progress / Full /
//! Expanded, keyed `compact` / `in-progress` / `default` / `detailed`): how much
//! of a turn's thinking and tool calls the transcript shows. The choice lives
//! on the synced registry `preferences/transcript` row so it follows the user
//! across devices; each device also caches it in its local UI settings.

use serde::{Deserialize, Serialize};

pub mod methods {
    /// `{ density: "compact" | "in-progress" | "default" | "detailed" }` →
    /// `DensitySettings`.
    /// Writes the account's choice to the registry (a no-op when unchanged).
    pub const SET_DENSITY: &str = "SetDensity";
    /// Stream of `DensitySettings`: the current value first, then one frame
    /// per change (local writes and applied server frames alike).
    pub const WATCH_DENSITY: &str = "WatchDensity";
}

/// The keys the registry field may hold, in picker order.
pub const DENSITY_KEYS: [&str; 4] = ["compact", "in-progress", "default", "detailed"];

/// Whether `key` names one of the four densities.
pub fn is_density_key(key: &str) -> bool {
    DENSITY_KEYS.contains(&key)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetDensityParams {
    pub density: String,
}

/// WatchDensity frame: the synced value plus whether the replica is ready to
/// be seeded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DensitySettings {
    /// Density key (`compact`, `default`, `detailed`). `None` when the account
    /// has never written one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub density: Option<String>,
    /// True once the replica has heard from the server this boot (or has no
    /// server at all). Clients seed a missing value only when `ready`.
    #[serde(default)]
    pub ready: bool,
}

impl DensitySettings {
    /// The known density key on this frame.
    pub fn key(&self) -> Option<&str> {
        self.density
            .as_deref()
            .map(str::trim)
            .filter(|key| is_density_key(key))
    }

    /// Key a watcher should apply. `None` when the account has no key yet, or
    /// when `current` already matches (the echo of its own write).
    pub fn apply_key<'a>(&'a self, current: Option<&str>) -> Option<&'a str> {
        let key = self.key()?;
        match current.map(str::trim) {
            Some(cur) if cur == key => None,
            _ => Some(key),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_key_skips_echo_missing_and_unknown() {
        let compact = DensitySettings {
            density: Some("compact".into()),
            ready: true,
        };
        assert_eq!(compact.apply_key(Some("default")), Some("compact"));
        assert_eq!(compact.apply_key(Some("compact")), None);
        assert_eq!(compact.apply_key(Some("  compact  ")), None);
        assert_eq!(compact.apply_key(None), Some("compact"));

        let empty = DensitySettings {
            density: None,
            ready: true,
        };
        assert_eq!(empty.apply_key(Some("default")), None);
        for junk in ["  ", "verbose"] {
            let frame = DensitySettings {
                density: Some(junk.into()),
                ready: true,
            };
            assert_eq!(frame.apply_key(Some("default")), None);
        }
    }

    #[test]
    fn keys_are_known() {
        assert!(DENSITY_KEYS.iter().all(|key| is_density_key(key)));
        assert!(!is_density_key("Compact"));
    }
}

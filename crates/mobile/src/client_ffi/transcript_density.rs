//! Account-scoped transcript density (Summary / In progress / Full / Expanded):
//! synced via `preferences/transcript` on `RegistryDoc`, mirrored to the mobile
//! layout engine.

use super::{CoreClient, CoreResult};

/// How much of a turn's thinking and tool calls a transcript shows.
/// Keys match desktop `zeron_proto::density::DENSITY_KEYS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, uniffi::Enum)]
pub enum TranscriptDensity {
    /// `"compact"` — each turn's work folds into one summary line.
    Summary,
    /// `"in-progress"` — groups stay closed, trailing group peeks its live/last tool.
    InProgress,
    /// `"default"` — tools fold into groups, and the latest one stays open.
    #[default]
    Full,
    /// `"detailed"` — every group opens, with thinking and tool output expanded.
    Expanded,
}

impl TranscriptDensity {
    pub fn as_key(self) -> &'static str {
        match self {
            Self::Summary => "compact",
            Self::InProgress => "in-progress",
            Self::Full => "default",
            Self::Expanded => "detailed",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        match key.trim() {
            "compact" => Some(Self::Summary),
            "in-progress" => Some(Self::InProgress),
            "default" => Some(Self::Full),
            "detailed" => Some(Self::Expanded),
            _ => None,
        }
    }
}

#[uniffi::export]
impl CoreClient {
    /// The account's synced transcript density, or `None` when no device has
    /// written one yet.
    pub fn transcript_density(&self) -> Option<TranscriptDensity> {
        self.client
            .transcript_density()
            .and_then(|key| TranscriptDensity::from_key(&key))
    }

    /// Write the account's transcript density (syncs across devices).
    pub fn set_transcript_density(&self, density: TranscriptDensity) -> CoreResult<()> {
        self.client.set_transcript_density(density.as_key())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_round_trip_with_proto() {
        let pairs = [
            (TranscriptDensity::Summary, "compact"),
            (TranscriptDensity::InProgress, "in-progress"),
            (TranscriptDensity::Full, "default"),
            (TranscriptDensity::Expanded, "detailed"),
        ];
        for (density, key) in pairs {
            assert_eq!(density.as_key(), key);
            assert!(zeron_proto::density::is_density_key(key));
            assert_eq!(TranscriptDensity::from_key(key), Some(density));
        }
        assert_eq!(TranscriptDensity::from_key("unknown"), None);
        assert_eq!(TranscriptDensity::from_key("Compact"), None);
        assert_eq!(TranscriptDensity::default(), TranscriptDensity::Full);
    }
}

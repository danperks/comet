//! Import chats from Claude Code, Codex, and Cursor (IDE / Glass / CLI).
//! Each source is scanned and imported independently. Cutoff uses the later of
//! the transcript file's mtime and the newest message timestamp when present.

mod branch;
mod claude;
mod cli;
mod codex;
mod composer;
mod jsonl;
mod map;
mod rpc;
mod scan;
mod secrets;
mod space;
mod state;
mod subagents;
mod write;

use std::path::PathBuf;

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use zeron_doc::{MessagePart, MessageRole};
use zeron_proto::HarnessId;

use self::map::finalize;
use crate::repos::home_dir;

pub use rpc::{handle_rpc, handles, methods};
use scan::path_is_nested_subagent;
pub use scan::{preview_source, scan_source};
pub use state::{AppliedState, ImportedState, Lifecycle, ReadState};
pub use write::{apply_import, clear_imported};

/// Wire id for one import card. Glass/CLI/IDE history is transcript import
/// onto [`HarnessId::Cursor`]; Cursor Cloud agents are not a transcript source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImportSource {
    CursorIde,
    CursorGlass,
    CursorCli,
    ClaudeCode,
    Codex,
}

impl ImportSource {
    /// Display order: larger stores first.
    pub const ALL: [Self; 5] = [
        Self::ClaudeCode,
        Self::Codex,
        Self::CursorIde,
        Self::CursorGlass,
        Self::CursorCli,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::CursorIde => "cursor-ide",
            Self::CursorGlass => "cursor-glass",
            Self::CursorCli => "cursor-cli",
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::CursorIde => "Cursor IDE",
            Self::CursorGlass => "Cursor Glass",
            Self::CursorCli => "Cursor CLI",
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
        }
    }

    pub fn harness(self) -> HarnessId {
        match self {
            Self::ClaudeCode => HarnessId::ClaudeCode,
            Self::Codex => HarnessId::Codex,
            Self::CursorIde | Self::CursorGlass | Self::CursorCli => HarnessId::Cursor,
        }
    }
}

/// How far back to import. Presets plus an optional calendar date.
///
/// Cutoff uses `max(file mtime, newest message timestamp)`. Chats older than
/// the cutoff are not imported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImportRange {
    Hours24,
    Days7,
    Days30,
    Days90,
    All,
}

impl ImportRange {
    /// Default import window.
    pub const DEFAULT: Self = Self::Days7;

    pub const ALL: [Self; 5] = [
        Self::Hours24,
        Self::Days7,
        Self::Days30,
        Self::Days90,
        Self::All,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Hours24 => "24h",
            Self::Days7 => "7d",
            Self::Days30 => "30d",
            Self::Days90 => "90d",
            Self::All => "All",
        }
    }

    /// Inclusive lower bound in epoch ms, or `None` for all time.
    pub fn cutoff_ms(self, now_ms: i64) -> Option<i64> {
        let dur_ms = match self {
            Self::Hours24 => 24 * 60 * 60 * 1000,
            Self::Days7 => 7 * 24 * 60 * 60 * 1000,
            Self::Days30 => 30 * 24 * 60 * 60 * 1000,
            Self::Days90 => 90 * 24 * 60 * 60 * 1000,
            Self::All => return None,
        };
        Some(now_ms.saturating_sub(dur_ms))
    }
}

/// Resolve the effective cutoff from a preset and/or a calendar day (`YYYY-MM-DD`).
/// The later bound wins when both are set (more restrictive).
pub fn resolve_cutoff(range: ImportRange, since_date: Option<&str>, now_ms: i64) -> Option<i64> {
    let from_range = range.cutoff_ms(now_ms);
    let from_date = since_date.and_then(parse_since_date_ms);
    match (from_range, from_date) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) | (None, Some(a)) => Some(a),
        (None, None) => None,
    }
}

fn parse_since_date_ms(raw: &str) -> Option<i64> {
    let date = NaiveDate::parse_from_str(raw.trim(), "%Y-%m-%d").ok()?;
    Some(
        DateTime::<Utc>::from_naive_utc_and_offset(date.and_hms_opt(0, 0, 0)?, Utc)
            .timestamp_millis(),
    )
}

/// Stable Zeron chat id for a foreign transcript (dedup on re-run). Salted
/// with the importing device so two machines importing the same transcript
/// never co-write one chat.
pub fn imported_chat_id(device_id: &str, source: ImportSource, foreign_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"zeron-import\0");
    hasher.update(device_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(source.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(foreign_id.as_bytes());
    let d = hasher.finalize();
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-4{:01x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        d[0],
        d[1],
        d[2],
        d[3],
        d[4],
        d[5],
        d[6] & 0x0f,
        d[7],
        (d[8] & 0x3f) | 0x80,
        d[9],
        d[10],
        d[11],
        d[12],
        d[13],
        d[14],
        d[15]
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportPreview {
    pub source: ImportSource,
    pub found: bool,
    pub coming_soon: bool,
    pub chat_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_activity_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub store_paths: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportRequest {
    pub source: ImportSource,
    #[serde(default)]
    pub range: Option<ImportRange>,
    #[serde(default)]
    pub since_date: Option<String>,
    #[serde(default)]
    pub since_ms: Option<i64>,
}

impl ImportRequest {
    pub fn cutoff_ms(&self, now: i64) -> Option<i64> {
        if let Some(ms) = self.since_ms {
            return Some(ms);
        }
        resolve_cutoff(
            self.range.unwrap_or(ImportRange::DEFAULT),
            self.since_date.as_deref(),
            now,
        )
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportResult {
    pub imported: u32,
    pub skipped: u32,
    pub failed: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<ImportError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportError {
    pub foreign_id: String,
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClearImportedResult {
    pub cleared: u32,
}

/// Stamped on imported chats so Clear can find them without a foreign-id index.
pub const IMPORT_SOURCE_KEY: &str = "zeronImportSource";

#[derive(Debug, Clone)]
pub struct ParsedMessage {
    pub id: String,
    pub role: MessageRole,
    pub text: String,
    pub parts: Vec<MessagePart>,
    pub created_ms: Option<i64>,
    /// Tool part id → child thread id for spawn tools that named their
    /// child. Side table for subagent pairing; never written to the doc.
    pub spawn_child_ids: map::SpawnChildIds,
}

impl ParsedMessage {
    fn is_blank(&self) -> bool {
        self.parts.is_empty() && self.text.trim().is_empty()
    }
}

#[derive(Debug, Clone)]
pub struct ParsedChat {
    pub foreign_id: String,
    pub title: Option<String>,
    pub cwd: Option<String>,
    pub created_ms: Option<i64>,
    pub activity_ms: i64,
    pub messages: Vec<ParsedMessage>,
    /// Scan-time state, refined by anything the transcript body reveals.
    pub state: ImportedState,
    /// Git branch the transcript itself recorded.
    pub branch: Option<String>,
}

impl ParsedChat {
    pub fn within_cutoff(&self, cutoff_ms: Option<i64>) -> bool {
        match cutoff_ms {
            None => true,
            Some(min) => self.activity_ms >= min,
        }
    }
}

/// How to reopen a scanned chat and read its messages.
#[derive(Debug, Clone)]
pub enum ChatLoader {
    Jsonl {
        path: PathBuf,
    },
    Composer {
        db: PathBuf,
        composer_id: String,
        bubble_ids: Vec<String>,
        transcript: Option<PathBuf>,
    },
    Cli {
        session_dir: PathBuf,
    },
}

impl ChatLoader {
    /// Parent transcript path used to discover sibling `subagents/*.jsonl`.
    pub fn parent_transcript(&self) -> Option<&std::path::Path> {
        match self {
            Self::Jsonl { path } => Some(path.as_path()),
            Self::Composer { transcript, .. } => transcript.as_deref(),
            Self::Cli { session_dir } => Some(session_dir.as_path()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScannedChat {
    pub foreign_id: String,
    pub title: Option<String>,
    pub cwd: Option<String>,
    pub created_ms: Option<i64>,
    pub activity_ms: i64,
    pub loader: ChatLoader,
    /// State the provider's index exposes. Sources with no state leave this
    /// default (unknown ⇒ imported as read, see [`state`]).
    pub state: ImportedState,
}

impl ScannedChat {
    pub fn within_cutoff(&self, cutoff_ms: Option<i64>) -> bool {
        match cutoff_ms {
            None => true,
            Some(min) => self.activity_ms >= min,
        }
    }
}

pub fn load_chat(scan: &ScannedChat) -> Result<ParsedChat, String> {
    load_chat_for(inferred_source(scan), scan)
}

pub fn load_chat_for(source: ImportSource, scan: &ScannedChat) -> Result<ParsedChat, String> {
    if loader_is_subagent(&scan.loader) {
        return Ok(ParsedChat {
            foreign_id: scan.foreign_id.clone(),
            title: scan.title.clone(),
            cwd: scan.cwd.clone(),
            created_ms: scan.created_ms,
            activity_ms: scan.activity_ms,
            messages: Vec::new(),
            state: scan.state,
            branch: None,
        });
    }
    let mut state = scan.state;
    let mut branch = None;
    let messages = match &scan.loader {
        ChatLoader::Jsonl { path } => {
            let parse = jsonl::parse_file(path)?;
            state = merge_transcript_lifecycle(state, parse.lifecycle);
            branch = parse.branch;
            parse.messages
        }
        ChatLoader::Composer {
            db,
            composer_id,
            bubble_ids,
            transcript,
        } => {
            let mut msgs = composer::load_bubbles(db, composer_id, bubble_ids)?;
            if msgs.iter().all(|m| m.is_blank()) {
                if let Some(path) = transcript {
                    if let Ok(parse) = jsonl::parse_file(path) {
                        state = merge_transcript_lifecycle(state, parse.lifecycle);
                        branch = parse.branch;
                        msgs = parse.messages;
                    }
                }
            }
            msgs
        }
        ChatLoader::Cli { session_dir } => cli::load_session(session_dir)?,
    };
    let messages: Vec<ParsedMessage> = finalize(source, messages)
        .into_iter()
        .filter(|m| !secrets::looks_like_secret_dump(&m.text))
        .filter(|m| !m.is_blank())
        .collect();
    Ok(ParsedChat {
        foreign_id: scan.foreign_id.clone(),
        title: scan.title.clone(),
        cwd: scan.cwd.clone(),
        created_ms: scan.created_ms,
        activity_ms: scan.activity_ms,
        messages,
        state,
        branch,
    })
}

/// The transcript body only fills in a lifecycle the scan index did not
/// already supply — a composer header's own status is more current than the
/// tail of a log file it happens to point at.
fn merge_transcript_lifecycle(state: ImportedState, from_body: Lifecycle) -> ImportedState {
    state.or(ImportedState::lifecycle(from_body))
}

fn loader_is_subagent(loader: &ChatLoader) -> bool {
    match loader {
        ChatLoader::Jsonl { path } => path_is_nested_subagent(path),
        ChatLoader::Composer { transcript, .. } => transcript
            .as_ref()
            .is_some_and(|p| path_is_nested_subagent(p)),
        ChatLoader::Cli { .. } => false,
    }
}

fn inferred_source(scan: &ScannedChat) -> ImportSource {
    match &scan.loader {
        ChatLoader::Composer { .. } => ImportSource::CursorIde,
        ChatLoader::Cli { .. } => ImportSource::CursorCli,
        ChatLoader::Jsonl { path } => {
            let s = path.to_string_lossy();
            if s.contains(".claude") {
                ImportSource::ClaudeCode
            } else if s.contains(".codex") {
                ImportSource::Codex
            } else {
                ImportSource::CursorIde
            }
        }
    }
}

pub(crate) fn cursor_home() -> PathBuf {
    if let Ok(dir) = std::env::var("CURSOR_DATA_DIR") {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    home_dir().join(".cursor")
}

pub(crate) fn file_mtime_ms(path: &std::path::Path) -> Option<i64> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    let secs = modified
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_millis();
    i64::try_from(secs).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cutoff_presets_and_since_date() {
        let now = 1_786_348_800_000; // ~2026-08-10
        assert_eq!(ImportRange::Hours24.cutoff_ms(now), Some(now - 86_400_000));
        assert_eq!(ImportRange::All.cutoff_ms(now), None);
        let from_date = parse_since_date_ms("2026-08-01").unwrap();
        let combined = resolve_cutoff(ImportRange::Days90, Some("2026-08-01"), now).unwrap();
        assert_eq!(
            combined,
            from_date.max(ImportRange::Days90.cutoff_ms(now).unwrap())
        );
        assert!(
            ParsedChat {
                foreign_id: "a".into(),
                title: None,
                cwd: None,
                created_ms: None,
                activity_ms: now,
                messages: vec![],
                state: ImportedState::default(),
                branch: None,
            }
            .within_cutoff(Some(now - 1000))
        );
        assert!(
            !ParsedChat {
                foreign_id: "b".into(),
                title: None,
                cwd: None,
                created_ms: None,
                activity_ms: now - 10_000,
                messages: vec![],
                state: ImportedState::default(),
                branch: None,
            }
            .within_cutoff(Some(now - 1000))
        );
    }

    #[test]
    fn foreign_ids_are_stable_and_source_and_device_scoped() {
        let a = imported_chat_id("dev", ImportSource::CursorIde, "abc");
        let b = imported_chat_id("dev", ImportSource::CursorIde, "abc");
        let c = imported_chat_id("dev", ImportSource::CursorGlass, "abc");
        let d = imported_chat_id("other-dev", ImportSource::CursorIde, "abc");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_ne!(a, d, "device-salted");
        assert_eq!(a.len(), 36);
        assert!(a.chars().all(|ch| ch.is_ascii_hexdigit() || ch == '-'));
    }

    #[test]
    fn default_cutoff_is_seven_days() {
        let now = 1_786_348_800_000;
        let req = ImportRequest {
            source: ImportSource::ClaudeCode,
            range: None,
            since_date: None,
            since_ms: None,
        };
        assert_eq!(req.cutoff_ms(now), ImportRange::Days7.cutoff_ms(now));
        assert_ne!(req.cutoff_ms(now), ImportRange::Days30.cutoff_ms(now));
    }
}

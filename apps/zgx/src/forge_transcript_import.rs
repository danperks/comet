//! Forge (`transcript-import`): Settings → Import, the chats this machine's
//! other tools kept (Cursor's IDE, Glass and CLI, Claude Code, Codex)
//! brought into Zeron. The GPUI app's crates/ui/src/settings/import.rs
//! (docs/forge-desktop-port.md, `transcript-import`). The page is
//! ui/screens/settings/forge_transcript_import.luau, over
//! ui/account/forge_transcript_import.luau.
//!
//! The three calls are this device's engine's
//! (crates/engine/src/transcript_import/rpc.rs), asked over its local IPC
//! and never forwarded to another device: they read this machine's stores.
//!
//!   forge.transcript_import.scan({ source, range })
//!                          → { found, chats, last_at?, note? }: how many
//!                            chats the store holds inside the window, and
//!                            when the newest was last active (`os.time()`
//!                            seconds); `found` false where the tool keeps
//!                            no store here, `note` saying where it looked
//!                            (`PreviewImport`)
//!   forge.transcript_import.import({ source, range })
//!                          → { imported, skipped, failed }: the window's
//!                            chats written into this workspace
//!                            (`ImportChats`)
//!   forge.transcript_import.clear({ source })
//!                          → { cleared }: the chats that source's imports
//!                            made, deleted (`ClearImported`)
//!
//! `source` is one of [`Source::ALL`]'s words and `range` one of
//! [`Range::ALL`]'s, as the engine names them; the page's lists are
//! ui/account/forge_transcript_import_rules.luau's.
//!
//! Each rejects with a word (`offline`, `outdated`: an engine without the
//! importers, `invalid`: a source or window there isn't, `failed`: an
//! answer that isn't one) or, for a store it couldn't read, the engine's
//! own words. A scan only counts. Importing and clearing write and delete
//! the person's chats, so a template that's only a preview is refused both.
//!
//! A scan walks folders and opens SQLite stores and an import writes every
//! chat it finds: seconds, or for a large store minutes. Neither is given
//! up on after a wait (`Engine::call`, not `call_soon`).

use serde::Deserialize;
use serde_json::{Value as Json, json};
use zgx_script::{ScriptHost, Value};

use crate::auth::text;
use crate::engine;
use crate::plugins::preview::refuse;

pub(crate) fn install(host: &ScriptHost) {
    host.async_action("forge.transcript_import.scan", |args| {
        let request = request(&args);
        async move {
            let (source, range) = request?;
            preview_answer(call("PreviewImport", request_params(source, range)).await?)
        }
    });
    host.async_action("forge.transcript_import.import", |args| {
        let request = request(&args);
        async move {
            refuse("forge.transcript_import.import")?;
            let (source, range) = request?;
            result_answer(call("ImportChats", request_params(source, range)).await?)
        }
    });
    host.async_action("forge.transcript_import.clear", |args| {
        let source = source(&args);
        async move {
            refuse("forge.transcript_import.clear")?;
            cleared_answer(call("ClearImported", clear_params(source?)).await?)
        }
    });
}

/// One local store, as the engine names it (`ImportSource`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    ClaudeCode,
    Codex,
    CursorIde,
    CursorGlass,
    CursorCli,
}

impl Source {
    /// The engine's order (`ImportSource::ALL`): larger stores first.
    const ALL: [Self; 5] = [Self::ClaudeCode, Self::Codex, Self::CursorIde, Self::CursorGlass, Self::CursorCli];

    fn wire(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::CursorIde => "cursor-ide",
            Self::CursorGlass => "cursor-glass",
            Self::CursorCli => "cursor-cli",
        }
    }

    fn named(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|source| source.wire() == word)
    }
}

/// How far back a scan or an import goes, as the engine names it
/// (`ImportRange`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Range {
    Hours24,
    Days7,
    Days30,
    Days90,
    All,
}

impl Range {
    const ALL: [Self; 5] = [Self::Hours24, Self::Days7, Self::Days30, Self::Days90, Self::All];

    fn wire(self) -> &'static str {
        match self {
            Self::Hours24 => "hours24",
            Self::Days7 => "days7",
            Self::Days30 => "days30",
            Self::Days90 => "days90",
            Self::All => "all",
        }
    }

    fn named(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|range| range.wire() == word)
    }
}

/// The source a call names, or `invalid`.
fn source(args: &Value) -> Result<Source, String> {
    args.field("source").map(text).and_then(|word| Source::named(&word)).ok_or_else(|| "invalid".to_string())
}

/// The source and window a scan or an import names, or `invalid`. (Never a
/// default: a window the page didn't choose isn't imported.)
fn request(args: &Value) -> Result<(Source, Range), String> {
    let range = args.field("range").map(text).and_then(|word| Range::named(&word)).ok_or_else(|| "invalid".to_string())?;
    Ok((source(args)?, range))
}

/// `PreviewImport`'s and `ImportChats`' params (the engine's `ImportRequest`).
fn request_params(source: Source, range: Range) -> Json {
    json!({ "source": source.wire(), "range": range.wire() })
}

/// `ClearImported`'s params.
fn clear_params(source: Source) -> Json {
    json!({ "source": source.wire() })
}

/// One call to this device's engine: its answer, or why not as the scripts
/// are told it.
async fn call(method: &str, params: Json) -> Result<Json, String> {
    engine::get().call(method, params).await.map_err(said)
}

/// An engine error as the scripts are told it: `offline` (no engine, or the
/// connection dropped mid-call), `outdated` (an engine without the
/// importers), else its own words (which store it couldn't read, and why).
fn said(error: String) -> String {
    if error == "offline" || error == "closed" {
        "offline".into()
    } else if error.to_ascii_lowercase().contains("unknown method") {
        "outdated".into()
    } else if error.trim().is_empty() {
        "failed".into()
    } else {
        error
    }
}

/// The engine's `ImportPreview`, as far as the page reads it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Preview {
    found: bool,
    #[serde(default)]
    chat_count: u64,
    #[serde(default)]
    last_activity_ms: Option<i64>,
    #[serde(default)]
    note: Option<String>,
}

/// The engine's `ImportResult` (its per-chat errors aren't shown).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Imported {
    imported: u32,
    skipped: u32,
    failed: u32,
}

/// The engine's `ClearImportedResult`.
#[derive(Deserialize)]
struct Cleared {
    cleared: u32,
}

/// An answer read as `T`, or `failed` for one that isn't.
fn read<T: serde::de::DeserializeOwned>(reply: Json) -> Result<T, String> {
    serde_json::from_value(reply).map_err(|_| "failed".to_string())
}

fn preview_answer(reply: Json) -> Result<Value, String> {
    let preview: Preview = read(reply)?;
    let mut fields = vec![("found", Value::Bool(preview.found)), ("chats", Value::Num(preview.chat_count as f64))];
    // (In seconds, as the scripts' clock is. A store with no chat inside
    // the window has no newest one.)
    if let Some(ms) = preview.last_activity_ms.filter(|ms| *ms > 0) {
        fields.push(("last_at", Value::Num((ms / 1000) as f64)));
    }
    if let Some(note) = preview.note.as_deref().map(str::trim).filter(|note| !note.is_empty()) {
        fields.push(("note", Value::from(note)));
    }
    Ok(Value::record(fields))
}

fn result_answer(reply: Json) -> Result<Value, String> {
    let done: Imported = read(reply)?;
    Ok(Value::record([
        ("imported", Value::Num(f64::from(done.imported))),
        ("skipped", Value::Num(f64::from(done.skipped))),
        ("failed", Value::Num(f64::from(done.failed))),
    ]))
}

fn cleared_answer(reply: Json) -> Result<Value, String> {
    let done: Cleared = read(reply)?;
    Ok(Value::record([("cleared", Value::Num(f64::from(done.cleared)))]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::value_json;

    fn args(fields: &[(&str, &str)]) -> Value {
        Value::record(fields.iter().map(|(key, value)| (*key, Value::from(*value))))
    }

    /// crates/ui's `requests_use_the_engine_wire_shape`: a source is its
    /// kebab id and a window its serde name, under `source` and `range`.
    #[test]
    fn requests_use_the_engine_wire_shape() {
        assert_eq!(request_params(Source::CursorGlass, Range::Days30), json!({ "source": "cursor-glass", "range": "days30" }));
        assert_eq!(clear_params(Source::Codex), json!({ "source": "codex" }));
        // Every id, as the engine's `ImportSource` and `ImportRange` spell
        // them (crates/engine transcript_import `params_take_kebab_ids_and_camel_keys`).
        assert_eq!(Source::ALL.map(Source::wire), ["claude-code", "codex", "cursor-ide", "cursor-glass", "cursor-cli"]);
        assert_eq!(Range::ALL.map(Range::wire), ["hours24", "days7", "days30", "days90", "all"]);
    }

    /// What the page hands over is a source and a window the engine has, or
    /// nothing is asked of it: no window is ever assumed.
    #[test]
    fn a_request_names_a_source_and_a_window_there_are() {
        assert_eq!(request(&args(&[("source", "claude-code"), ("range", "hours24")])), Ok((Source::ClaudeCode, Range::Hours24)));
        for source in Source::ALL {
            assert_eq!(Source::named(source.wire()), Some(source));
        }
        for range in Range::ALL {
            assert_eq!(Range::named(range.wire()), Some(range));
        }
        let invalid = Err("invalid".to_string());
        assert_eq!(request(&args(&[("source", "cursor-cloud"), ("range", "days7")])), invalid);
        assert_eq!(request(&args(&[("source", "codex"), ("range", "forever")])), invalid);
        assert_eq!(request(&args(&[("source", "codex")])), invalid);
        assert_eq!(request(&Value::Nil), invalid);
        assert_eq!(source(&args(&[("range", "all")])), Err("invalid".to_string()));
        assert_eq!(source(&args(&[("source", "codex")])), Ok(Source::Codex));
    }

    /// The page's own lists (the rules the scripts group and offer by) name
    /// every source and window the host sends, and no other: one the page
    /// offered and the host didn't know would only ever answer `invalid`.
    #[test]
    fn the_pages_sources_and_windows_are_the_hosts() {
        let rules = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui/account/forge_transcript_import_rules.luau");
        let rules = std::fs::read_to_string(&rules).unwrap_or_else(|e| panic!("{}: {e}", rules.display()));
        // The words between a list's braces, in order.
        let list = |name: &str| -> Vec<String> {
            let head = format!("M.{name} = {{");
            let at = rules.find(&head).unwrap_or_else(|| panic!("no {head} in the rules"));
            let body = &rules[at + head.len()..];
            let body = &body[..body.find('}').expect("the list closes")];
            body.split('"').skip(1).step_by(2).map(str::to_string).collect()
        };
        assert_eq!(list("SOURCES"), Source::ALL.map(Source::wire));
        assert_eq!(list("RANGES"), Range::ALL.map(Range::wire));
    }

    /// A scan's answer as the page reads it: the count inside the window,
    /// the newest chat's time in seconds, and where the engine looked.
    #[test]
    fn a_scan_says_how_many_chats_and_when_the_last_was() {
        let found = preview_answer(json!({
            "source": "claude-code", "found": true, "comingSoon": false, "chatCount": 42,
            "lastActivityMs": 1_793_600_123_456_i64, "storePaths": ["/Users/ada/.claude/projects"],
            "note": "Counts use the later of a transcript's mtime and its newest message.",
        }))
        .unwrap();
        assert_eq!(
            value_json(&found),
            json!({
                "found": true, "chats": 42, "last_at": 1_793_600_123_i64,
                "note": "Counts use the later of a transcript's mtime and its newest message.",
            })
        );
        // No store here: nothing counted, and no time to say.
        let missing = preview_answer(json!({ "source": "codex", "found": false, "comingSoon": false, "chatCount": 0, "note": "~/.codex/sessions not found" })).unwrap();
        assert_eq!(value_json(&missing), json!({ "found": false, "chats": 0, "note": "~/.codex/sessions not found" }));
        // A store with nothing inside the window.
        let empty = preview_answer(json!({ "source": "codex", "found": true, "comingSoon": false, "chatCount": 0, "note": " " })).unwrap();
        assert_eq!(value_json(&empty), json!({ "found": true, "chats": 0 }));
        assert_eq!(preview_answer(json!({ "nope": true })).unwrap_err(), "failed");
    }

    /// An import's and a clear's answers are their counts.
    #[test]
    fn an_import_and_a_clear_say_their_counts() {
        let done = result_answer(json!({ "imported": 12, "skipped": 3, "failed": 1, "errors": [{ "foreignId": "a", "message": "no cwd" }] })).unwrap();
        assert_eq!(value_json(&done), json!({ "imported": 12, "skipped": 3, "failed": 1 }));
        assert_eq!(result_answer(json!({ "imported": 12 })).unwrap_err(), "failed");
        assert_eq!(value_json(&cleared_answer(json!({ "cleared": 7 })).unwrap()), json!({ "cleared": 7 }));
        assert_eq!(cleared_answer(json!([])).unwrap_err(), "failed");
    }

    /// The engine's errors as the scripts are told them: no engine is
    /// `offline`, one without the importers `outdated`, and a store it
    /// couldn't read stays in its own words.
    #[test]
    fn an_engine_error_is_a_word_or_the_engines_own() {
        assert_eq!(said("offline".into()), "offline");
        assert_eq!(said("closed".into()), "offline");
        assert_eq!(said("unknown method: PreviewImport".into()), "outdated");
        assert_eq!(said("read /Users/ada/.cursor/projects: Permission denied".into()), "read /Users/ada/.cursor/projects: Permission denied");
        assert_eq!(said("  ".into()), "failed");
    }
}

//! The composer's `/` menu for viewer devices: the phone's shape of the
//! desktop composer's slash popup (`crates/ui/src/composer.rs`
//! `slash_token`, `invocation_token`).
//!
//! The catalog is not synced state. The chat's HOST engine discovers what the
//! agent advertises for the chat's directory and answers `ListCommands`
//! (`{ harness, chatId }` → `[SlashCommand]`), so a [`SlashCatalog`] asks that
//! host over the relay, once per (host, harness), and only when a `/` is
//! typed — a cold agent is spawned to answer. Picking a command only writes
//! `/name ` into the draft; the ordinary send carries it to the agent
//! verbatim.
//!
//! Offsets crossing to the platform are UTF-16 code units (what a text view's
//! selection counts in).

use std::sync::Mutex;

use serde_json::json;
use zeron_proto::SlashCommand;

use crate::error::{ClientError, Result};
use crate::{Client, lock};

pub const LIST_COMMANDS: &str = "ListCommands";

/// A `/…` token in a draft: the span a completion replaces (the `/`
/// included, UTF-16 offsets) and what has been typed after the slash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlashToken {
    pub start: usize,
    pub end: usize,
    pub query: String,
}

/// What the menu shows for a draft: the token, the matching rows, and whether
/// the agent's list is still unknown (the first ask is out, or not made yet).
#[derive(Debug, Clone, PartialEq)]
pub struct SlashMenu {
    pub token: SlashToken,
    pub rows: Vec<SlashCommand>,
    pub loading: bool,
}

/// A draft after a completion, with the caret (UTF-16) after the inserted
/// command and its separator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlashEdit {
    pub text: String,
    pub cursor: usize,
}

fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '-' | '_' | ':' | '.') || is_combining_mark(c)
}

/// Combining marks continue the grapheme before them ("re\u{301}view"). The
/// desktop walks graphemes; this crate has no segmentation tables, so the
/// common combining blocks stand in.
fn is_combining_mark(c: char) -> bool {
    matches!(c as u32,
        0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F)
}

fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// The byte offset of UTF-16 offset `units`, if it lands on a char boundary.
fn byte_offset(text: &str, units: usize) -> Option<usize> {
    let mut seen = 0;
    for (i, c) in text.char_indices() {
        if seen == units {
            return Some(i);
        }
        if seen > units {
            return None;
        }
        seen += c.len_utf16();
    }
    (seen == units).then_some(text.len())
}

/// composer.rs `invocation_token` for `/`: the token opens at the start, after
/// whitespace or after `(`/`[`/`{`/`>`; the query up to the caret is all name
/// characters; the token runs to the first non-name character, and a `/`
/// there makes it a path, not a command. (The desktop's markdown-context
/// check is left out: the phone's composer is plain text.)
pub fn token(text: &str, cursor: usize) -> Option<SlashToken> {
    let cursor = byte_offset(text, cursor)?;
    let start = text[..cursor]
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_whitespace() || matches!(c, '(' | '[' | '{' | '>'))
        .map_or(0, |(i, c)| i + c.len_utf8());
    if !text[start..cursor].starts_with('/') {
        return None;
    }
    let query = &text[start + 1..cursor];
    if !query.chars().all(is_name_char) {
        return None;
    }
    let end = text[start + 1..]
        .char_indices()
        .find_map(|(i, c)| (!is_name_char(c)).then_some(start + 1 + i))
        .unwrap_or(text.len());
    if text[end..].starts_with('/') {
        return None;
    }
    Some(SlashToken {
        start: utf16_len(&text[..start]),
        end: utf16_len(&text[..end]),
        query: query.to_owned(),
    })
}

/// 0 prefix, 1 substring, `None` no match; case-insensitive, and an empty
/// query matches everything.
fn rank(query: &str, name: &str) -> Option<u8> {
    if query.is_empty() {
        return Some(1);
    }
    let query = query.to_lowercase();
    let name = name.to_lowercase();
    if name.starts_with(&query) {
        Some(0)
    } else {
        name.contains(&query).then_some(1)
    }
}

/// Prefix matches first, then substring matches, stable within each rank.
pub fn filter(query: &str, commands: &[SlashCommand]) -> Vec<SlashCommand> {
    let mut ranked: Vec<(u8, usize, &SlashCommand)> = commands
        .iter()
        .enumerate()
        .filter_map(|(ix, c)| rank(query, &c.name).map(|r| (r, ix, c)))
        .collect();
    ranked.sort_by_key(|(r, ix, _)| (*r, *ix));
    ranked.into_iter().map(|(_, _, c)| c.clone()).collect()
}

/// The row's second line: the description, the argument hint, or both,
/// flattened to one line (an agent's description can be a whole prompt).
pub fn subtitle(command: &SlashCommand) -> String {
    let flat = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let description = flat(&command.description);
    match command.input_hint.as_deref().map(flat) {
        Some(hint) if !hint.is_empty() && description.is_empty() => format!("<{hint}>"),
        Some(hint) if !hint.is_empty() => format!("{description} · <{hint}>"),
        _ => description,
    }
}

/// Write `/name` over `token`, followed by a space unless one already is, so
/// the argument starts a word. `None` when the token no longer fits `text`.
pub fn accept(text: &str, token: &SlashToken, name: &str) -> Option<SlashEdit> {
    let start = byte_offset(text, token.start)?;
    let end = byte_offset(text, token.end)?;
    if start > end || !text[start..].starts_with('/') {
        return None;
    }
    let followed = text[end..].starts_with([' ', '\t']);
    let insert = if followed {
        format!("/{name}")
    } else {
        format!("/{name} ")
    };
    let caret = utf16_len(&text[..start]) + utf16_len(&insert) + usize::from(followed);
    Some(SlashEdit {
        text: format!("{}{insert}{}", &text[..start], &text[end..]),
        cursor: caret,
    })
}

/// Agents routinely omit `description`, or send odd rows; one bad row must
/// not fail the list.
pub fn parse_commands(value: serde_json::Value) -> Vec<SlashCommand> {
    match value {
        serde_json::Value::Array(rows) => rows
            .into_iter()
            .filter_map(|row| serde_json::from_value(row).ok())
            .collect(),
        _ => Vec::new(),
    }
}

/// One chat's slash catalog, asked of its host on demand and held for the
/// catalog's lifetime (a session screen). A failed ask isn't kept, so the next
/// ask retries; concurrent asks share one call.
pub struct SlashCatalog {
    client: Client,
    chat_id: String,
    /// (host|harness, commands).
    cached: Mutex<Option<(String, Vec<SlashCommand>)>>,
    asking: tokio::sync::Mutex<()>,
}

impl SlashCatalog {
    pub fn new(client: Client, chat_id: impl Into<String>) -> Self {
        Self {
            client,
            chat_id: chat_id.into(),
            cached: Mutex::new(None),
            asking: tokio::sync::Mutex::new(()),
        }
    }

    /// `host|harness` for the chat as it stands, or `None` while its row
    /// hasn't synced or names no harness.
    fn key(&self) -> Option<(String, String, String)> {
        let workspace = self.client.workspace();
        let row = workspace.session(&self.chat_id)?;
        let harness = row.harness.clone()?;
        let host = row.device_id.clone();
        Some((format!("{host}|{harness}"), host, harness))
    }

    fn cached_for(&self, key: &str) -> Option<Vec<SlashCommand>> {
        lock(&self.cached)
            .as_ref()
            .filter(|(k, _)| k == key)
            .map(|(_, commands)| commands.clone())
    }

    /// The menu for a draft with the caret at `cursor` (UTF-16), or `None`
    /// when the caret isn't in a `/` token or the chat can't offer commands.
    pub fn menu(&self, text: &str, cursor: usize) -> Option<SlashMenu> {
        let token = token(text, cursor)?;
        let (key, _, _) = self.key()?;
        let (rows, loading) = match self.cached_for(&key) {
            Some(commands) => (filter(&token.query, &commands), false),
            None => (Vec::new(), true),
        };
        Some(SlashMenu {
            token,
            rows,
            loading,
        })
    }

    /// Ask the chat's host what its agent offers (answered from memory once
    /// known).
    pub async fn load(&self) -> Result<Vec<SlashCommand>> {
        let (key, host, harness) = self
            .key()
            .ok_or_else(|| ClientError::NotFound(self.chat_id.clone()))?;
        let chat_id = self.chat_id.clone();
        let client = self.client.clone();
        self.load_with(&key, || async move {
            let reply = client
                .host_call(
                    &host,
                    LIST_COMMANDS,
                    json!({ "harness": harness, "chatId": chat_id }),
                )
                .await?;
            Ok(parse_commands(reply))
        })
        .await
    }

    async fn load_with<F, Fut>(&self, key: &str, fetch: F) -> Result<Vec<SlashCommand>>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<Vec<SlashCommand>>>,
    {
        if let Some(commands) = self.cached_for(key) {
            return Ok(commands);
        }
        let _asking = self.asking.lock().await;
        if let Some(commands) = self.cached_for(key) {
            return Ok(commands);
        }
        let commands = fetch().await?;
        *lock(&self.cached) = Some((key.to_owned(), commands.clone()));
        Ok(commands)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(text: &str, cursor: usize) -> Option<(String, String)> {
        let t = token(text, cursor)?;
        let units: Vec<u16> = text.encode_utf16().collect();
        Some((String::from_utf16_lossy(&units[t.start..t.end]), t.query))
    }

    fn cmd(name: &str) -> SlashCommand {
        SlashCommand {
            name: name.into(),
            description: String::new(),
            input_hint: None,
        }
    }

    #[test]
    fn the_token_opens_at_prose_boundaries() {
        assert_eq!(span("/comp", 5), Some(("/comp".into(), "comp".into())));
        // The span covers the whole command word with the caret inside it.
        assert_eq!(
            span("/compact now", 3),
            Some(("/compact".into(), "co".into()))
        );
        assert_eq!(span("run /compact", 12).unwrap().0, "/compact");
        assert_eq!(span("See (/comp", 10).unwrap().0, "/comp");
        assert_eq!(span("> /comp", 7).unwrap().0, "/comp");
        assert_eq!(span("/zeron:model", 12).unwrap().1, "zeron:model");
        assert_eq!(span("/", 1), Some(("/".into(), String::new())));
    }

    #[test]
    fn the_token_closes_on_prose_and_paths() {
        assert_eq!(token("/goal ship it", 10), None, "typing the argument");
        assert_eq!(token("/usr/bin", 8), None);
        assert_eq!(token("/usr/bin", 4), None, "a `/` after the word is a path");
        assert_eq!(token("open src/lib.rs", 15), None);
        assert_eq!(token("2026/08", 7), None, "mid-word `/` is prose");
        assert_eq!(token("/", 0), None);
        assert_eq!(token("/🧑", 3), None, "emoji aren't name characters");
    }

    #[test]
    fn offsets_are_utf16_and_keep_combining_marks() {
        // "🧑 " is three UTF-16 units.
        let text = "🧑 /re\u{301}view";
        let t = token(text, utf16_len(text)).unwrap();
        assert_eq!((t.start, t.end), (3, utf16_len(text)));
        assert_eq!(t.query, "re\u{301}view");
        for name in ["réview", "確認", "レビュー"] {
            let text = format!("please /{name}");
            assert_eq!(token(&text, utf16_len(&text)).unwrap().query, name);
        }
        // A caret inside a surrogate pair is no caret at all.
        assert_eq!(token("🧑/a", 1), None);
    }

    #[test]
    fn filter_ranks_prefixes_above_substrings() {
        let catalog = [cmd("compact"), cmd("review"), cmd("precommit")];
        let names = |q: &str| {
            filter(q, &catalog)
                .into_iter()
                .map(|c| c.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names("com"), ["compact", "precommit"]);
        assert_eq!(names("REV"), ["review"]);
        assert_eq!(names(""), ["compact", "review", "precommit"]);
        assert!(names("zzz").is_empty());
    }

    #[test]
    fn accept_writes_the_command_and_opens_its_argument() {
        let t = token("/comp", 5).unwrap();
        assert_eq!(
            accept("/comp", &t, "compact"),
            Some(SlashEdit {
                text: "/compact ".into(),
                cursor: 9
            })
        );
        // A separator already there is not doubled; the rest survives.
        let mid = "/co the log";
        let t = token(mid, 3).unwrap();
        assert_eq!(
            accept(mid, &t, "compact"),
            Some(SlashEdit {
                text: "/compact the log".into(),
                cursor: 9
            })
        );
        let emoji = "🧑 /re";
        let t = token(emoji, utf16_len(emoji)).unwrap();
        assert_eq!(accept(emoji, &t, "review").unwrap().cursor, 3 + 8);
        // A draft that changed under the token isn't edited.
        assert_eq!(accept("x", &t, "review"), None);
    }

    #[test]
    fn rows_decode_leniently_and_flatten_their_subtitle() {
        let value = serde_json::json!([
            { "name": "compact" },
            { "name": "goal", "description": "Set the\n  goal", "inputHint": "what to aim for" },
            { "description": "no name" },
            { "name": "hint", "inputHint": "path" },
        ]);
        let commands = parse_commands(value);
        assert_eq!(
            commands.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["compact", "goal", "hint"]
        );
        assert_eq!(subtitle(&commands[0]), "");
        assert_eq!(subtitle(&commands[1]), "Set the goal · <what to aim for>");
        assert_eq!(subtitle(&commands[2]), "<path>");
        assert!(parse_commands(serde_json::json!({ "nope": 1 })).is_empty());
    }

    fn demo_client(tag: &str) -> (Client, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("zeron-slash-{tag}-{}", std::process::id()));
        let mut config = crate::ClientConfig::new("https://edge.invalid", &dir);
        config.device_id = "ios-slash".into();
        let client = Client::new(
            config,
            crate::Credentials::Demo(crate::DemoOptions::default()),
            std::sync::Arc::new(crate::events::NullListener),
        )
        .unwrap();
        (client, dir)
    }

    #[test]
    fn the_catalog_keeps_answers_but_not_failures() {
        let (client, dir) = demo_client("cache");
        let catalog = SlashCatalog::new(client.clone(), "chat");
        let rt = crate::runtime::shared();
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let bump = || calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let failed = rt.block_on(catalog.load_with("k", || async {
            bump();
            Err(ClientError::HostUnavailable("offline".into()))
        }));
        assert!(failed.is_err());
        assert_eq!(catalog.cached_for("k"), None);
        let answered = rt.block_on(catalog.load_with("k", || async {
            bump();
            Ok(vec![cmd("compact")])
        }));
        assert_eq!(answered.unwrap(), vec![cmd("compact")]);
        let again = rt.block_on(catalog.load_with("k", || async {
            bump();
            Ok(vec![])
        }));
        assert_eq!(again.unwrap(), vec![cmd("compact")]);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        // Another host or harness asks afresh.
        assert_eq!(catalog.cached_for("k2"), None);
        client.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_demo_chat_offers_no_menu_until_it_names_a_harness_and_host() {
        let (client, dir) = demo_client("demo");
        let workspace = client.workspace();
        let row = workspace
            .sessions
            .values()
            .find(|r| r.harness.is_some())
            .expect("the demo has a chat with a harness")
            .clone();
        let catalog = SlashCatalog::new(client.clone(), row.id.clone());
        let menu = catalog.menu("/co", 3).expect("a token opens the menu");
        assert!(menu.loading, "nothing asked yet");
        assert!(menu.rows.is_empty());
        assert_eq!(catalog.menu("plain", 5), None);
        // The demo has no host to ask.
        let asked = crate::runtime::shared().block_on(catalog.load());
        assert!(
            matches!(asked, Err(ClientError::Unsupported(_))),
            "{asked:?}"
        );
        assert!(catalog.menu("/co", 3).unwrap().loading);
        assert_eq!(
            SlashCatalog::new(client.clone(), "missing").menu("/co", 3),
            None
        );
        client.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }
}

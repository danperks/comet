//! Imported subagent threads as per-subagent docs.
//!
//! Sibling `subagents/*.jsonl` next to a parent transcript are paired with
//! the parent's spawn chips; each pair becomes a subagent doc under
//! [`subagent_doc_id`] and the chip is stamped with `subagent_ref` + `Done`,
//! exactly as a live run leaves it. No registry row: the chip is the index.
//! Unpaired children are dropped; unpaired chips stay plain.

use std::collections::HashMap;
use std::path::Path;

use zeron_doc::{MessagePart, MessageRole, SessionMessageEntry, SidecarPayload, SubagentStatus};

use super::write::{entries_for, save_doc};
use super::{ImportSource, ParsedMessage, jsonl, map, scan};
use crate::doc_host::DocHost;
use crate::sessions::subagent_doc_id;

/// A parent spawn chip, as pairing sees it.
#[derive(Debug, Clone)]
pub(super) struct Chip {
    pub part_id: String,
    pub title: String,
    pub child_id: Option<String>,
}

/// A child transcript found next to the parent.
#[derive(Debug, Clone)]
pub(super) struct Child {
    pub stem: String,
    pub title: String,
}

/// Build and save the subagent docs for `entries`' spawn chips, stamping
/// each paired chip in place. Returns how many children were attached.
pub(super) fn attach(
    docs: &DocHost,
    chat_id: &str,
    device_id: &str,
    source: ImportSource,
    parent_path: Option<&Path>,
    messages: &[ParsedMessage],
    entries: &mut [SessionMessageEntry],
    fallback_ms: i64,
) -> Result<usize, String> {
    let Some(parent_path) = parent_path else {
        return Ok(0);
    };
    let chips = chips(messages, entries);
    if chips.is_empty() {
        return Ok(0);
    }
    let mut children = Vec::new();
    let mut threads = Vec::new();
    for (stem, path) in scan::sibling_subagent_jsonls(parent_path) {
        let Ok(parse) = jsonl::parse_file(&path) else {
            continue;
        };
        let messages: Vec<ParsedMessage> = map::finalize(source, parse.messages)
            .into_iter()
            .filter(|m| !super::secrets::looks_like_secret_dump(&m.text))
            .filter(|m| !m.is_blank())
            .collect();
        if messages.is_empty() {
            continue;
        }
        children.push(Child {
            title: child_title(&messages),
            stem,
        });
        threads.push(messages);
    }
    let pairs = pair(&chips, &children);
    if pairs.len() < children.len() {
        tracing::debug!(
            chat = %chat_id,
            unpaired = children.len() - pairs.len(),
            "imported subagent threads left unpaired"
        );
    }
    let mut stamped: HashMap<String, String> = HashMap::new();
    for (chip_ix, child_ix) in pairs {
        let chip = &chips[chip_ix];
        let sub_id = subagent_doc_id(chat_id, &chip.part_id);
        let sub_entries = entries_for(&threads[child_ix], device_id, fallback_ms, <[_]>::to_vec);
        save_doc(docs, &sub_id, &sub_entries).map_err(|e| e.to_string())?;
        if let Ok(json) = serde_json::to_string(&zeron_doc::join_continuation_entries(sub_entries))
        {
            docs.upload_tool_sidecar(
                chat_id,
                SidecarPayload {
                    part_id: sub_id.clone(),
                    output: Some(json),
                    diff: None,
                },
            );
        }
        stamped.insert(chip.part_id.clone(), sub_id);
    }
    for entry in entries.iter_mut() {
        for part in entry.parts.iter_mut() {
            if let MessagePart::Tool {
                id,
                subagent_ref,
                subagent_status,
                ..
            } = part
                && let Some(sub_id) = stamped.get(id.as_str())
            {
                *subagent_ref = Some(sub_id.clone());
                *subagent_status = Some(SubagentStatus::Done);
            }
        }
    }
    Ok(stamped.len())
}

fn chips(messages: &[ParsedMessage], entries: &[SessionMessageEntry]) -> Vec<Chip> {
    let child_ids: HashMap<&str, &str> = messages
        .iter()
        .flat_map(|m| m.spawn_child_ids.iter())
        .map(|(part, child)| (part.as_str(), child.as_str()))
        .collect();
    entries
        .iter()
        .flat_map(|e| e.parts.iter())
        .filter_map(|part| match part {
            MessagePart::Tool { id, call, .. } if call.is_subagent_spawn() => {
                let name = match call {
                    zeron_proto::ToolCall::Unknown { name, .. } => name.as_str(),
                    _ => "",
                };
                Some(Chip {
                    part_id: id.clone(),
                    title: name.strip_prefix("Agent: ").unwrap_or("").to_string(),
                    child_id: child_ids.get(id.as_str()).map(|c| c.to_string()),
                })
            }
            _ => None,
        })
        .collect()
}

fn child_title(messages: &[ParsedMessage]) -> String {
    messages
        .iter()
        .find(|m| m.role == MessageRole::User)
        .and_then(|m| {
            m.text
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && !looks_like_placeholder_title(l))
        })
        .map(|line| clip(line, 72))
        .unwrap_or_default()
}

/// Pair chips with children: first by the child id the spawn named, then by
/// title, then by order among whatever is left on both sides.
pub(super) fn pair(chips: &[Chip], children: &[Child]) -> Vec<(usize, usize)> {
    let mut chip_taken = vec![false; chips.len()];
    let mut child_taken = vec![false; children.len()];
    let mut out = Vec::new();
    let mut take = |ci: usize, ki: usize, ct: &mut Vec<bool>, kt: &mut Vec<bool>| {
        ct[ci] = true;
        kt[ki] = true;
        out.push((ci, ki));
    };
    for (ci, chip) in chips.iter().enumerate() {
        let Some(want) = chip.child_id.as_deref() else {
            continue;
        };
        if let Some(ki) =
            (0..children.len()).find(|&ki| !child_taken[ki] && children[ki].stem == want)
        {
            take(ci, ki, &mut chip_taken, &mut child_taken);
        }
    }
    for ci in 0..chips.len() {
        if chip_taken[ci] {
            continue;
        }
        if let Some(ki) = (0..children.len())
            .find(|&ki| !child_taken[ki] && titles_align(&chips[ci].title, &children[ki].title))
        {
            take(ci, ki, &mut chip_taken, &mut child_taken);
        }
    }
    let rest_chips = (0..chips.len()).filter(|&ci| !chip_taken[ci]);
    let rest_children: Vec<usize> = (0..children.len()).filter(|&ki| !child_taken[ki]).collect();
    for (ci, ki) in rest_chips.zip(rest_children) {
        out.push((ci, ki));
    }
    out.sort_unstable();
    out
}

/// A placeholder on either side disqualifies the pair: "Subagent" says
/// nothing about WHICH helper.
fn titles_align(a: &str, b: &str) -> bool {
    if looks_like_placeholder_title(a) || looks_like_placeholder_title(b) {
        return false;
    }
    let have = a.trim().to_ascii_lowercase();
    let want = b.trim().to_ascii_lowercase();
    if have == want || have.starts_with(&want) || want.starts_with(&have) {
        return true;
    }
    let wa = significant_words(&have);
    let wb = significant_words(&want);
    if wa.is_empty() || wb.is_empty() {
        return false;
    }
    let hits = wa.iter().filter(|w| wb.contains(*w)).count();
    hits >= 1 && hits * 2 >= wa.len().min(wb.len())
}

fn significant_words(s: &str) -> Vec<String> {
    const STOP: &[&str] = &[
        "the", "a", "an", "to", "for", "and", "on", "in", "of", "add", "do", "ios",
    ];
    s.split(|c: char| !c.is_ascii_alphanumeric())
        .map(str::to_ascii_lowercase)
        .filter(|w| w.len() >= 2 && !STOP.contains(&w.as_str()))
        .collect()
}

fn looks_like_placeholder_title(raw: &str) -> bool {
    let t = raw.trim();
    let numbered = t.split_once(' ').is_some_and(|(word, n)| {
        word.eq_ignore_ascii_case("subagent")
            && !n.is_empty()
            && n.bytes().all(|b| b.is_ascii_digit())
    });
    t.is_empty()
        || numbered
        || looks_like_uuid(t)
        || [
            "subagent",
            "new subagent",
            "task",
            "subagent task",
            "task: subagent task",
        ]
        .iter()
        .any(|p| t.eq_ignore_ascii_case(p))
}

fn looks_like_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && s.bytes().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

fn clip(raw: &str, max: usize) -> String {
    let mut out: String = raw.chars().take(max).collect();
    if raw.chars().count() > max {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chip(part_id: &str, title: &str, child_id: Option<&str>) -> Chip {
        Chip {
            part_id: part_id.into(),
            title: title.into(),
            child_id: child_id.map(str::to_string),
        }
    }

    fn child(stem: &str, title: &str) -> Child {
        Child {
            stem: stem.into(),
            title: title.into(),
        }
    }

    #[test]
    fn pairs_by_child_id_then_title_then_order() {
        let chips = [
            chip("t1", "Hide archive", None),
            chip("t2", "Pairing QR", Some("child-b")),
            chip("t3", "", None),
        ];
        let children = [
            child("child-a", "Add QR pairing login"),
            child("child-b", "Something else"),
            child("child-c", "Hide the archive button on iOS"),
        ];
        // t2 by id → child-b; t1 by title → child-c; t3 by order → child-a.
        assert_eq!(pair(&chips, &children), vec![(0, 2), (1, 1), (2, 0)]);
    }

    #[test]
    fn placeholders_never_pair_by_title() {
        assert!(!titles_align("Subagent", "Subagent"));
        assert!(!titles_align("Subagent 2", "Subagent 3"));
        assert!(titles_align("Pairing QR", "Add QR pairing login"));
        assert!(!titles_align("Pairing QR", "Hide the archive button"));
    }

    #[test]
    fn surplus_children_stay_unpaired() {
        let chips = [chip("t1", "", None)];
        let children = [child("a", "One"), child("b", "Two")];
        assert_eq!(pair(&chips, &children), vec![(0, 0)]);
    }
}

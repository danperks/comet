//! Forge chat rows' `prUrl` stamps, and their resolved states on the
//! `preferences/forgePullRequests` row (see `zeron_proto::forge_prs`).

use std::collections::{BTreeMap, HashSet};

use zeron_proto::forge_prs::ForgePullRequest;

use super::*;

pub const FORGE_PULL_REQUESTS_ID: &str = "forgePullRequests";

/// Fields per op (a PR is ~250 bytes against the server's 16 KiB op cap; a
/// removal is ~50).
const WRITE_FIELDS: usize = 40;
const PRUNE_FIELDS: usize = 200;

impl RegistryDoc {
    /// `(chat id, prUrl)` for every active chat a Forge host stamped.
    pub fn forge_pr_urls(&self) -> Vec<(String, String)> {
        self.overlay_rows(KIND_CHATS)
            .into_iter()
            .filter(|row| !row.deleted)
            .filter(|row| row.fields.get("archived").and_then(Value::as_bool) != Some(true))
            .filter_map(|row| {
                let url = row.fields.get("prUrl")?.as_str()?.trim().to_owned();
                (!url.is_empty()).then_some((row.id, url))
            })
            .collect()
    }

    /// Resolved PRs by chat id.
    pub fn forge_pull_requests(&self) -> BTreeMap<String, ForgePullRequest> {
        self.overlay_row(KIND_PREFERENCES, FORGE_PULL_REQUESTS_ID)
            .filter(|row| !row.deleted)
            .map(|row| {
                row.fields
                    .into_values()
                    .filter_map(|value| serde_json::from_value::<ForgePullRequest>(value).ok())
                    .map(|pr| (pr.chat_id.clone(), pr))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Forget the PRs of chats that no longer show a badge (archived,
    /// deleted, or unstamped). A chat that comes back is asked again, since
    /// nothing is held for it. `false` when nothing was held for them.
    pub fn prune_forge_pull_requests(&mut self, active: &HashSet<String>) -> bool {
        let gone: BTreeMap<String, Value> = self
            .forge_pull_requests()
            .into_keys()
            .filter(|chat| !active.contains(chat))
            .map(|chat| (ForgePullRequest::field_key(&chat), Value::Null))
            .collect();
        if gone.is_empty() {
            return false;
        }
        self.write_chunked(gone, PRUNE_FIELDS);
        true
    }

    /// One op per `per_op` fields: the server caps an op's size, and one
    /// field per chat adds up.
    fn write_chunked(&mut self, mut fields: BTreeMap<String, Value>, per_op: usize) {
        while !fields.is_empty() {
            let rest = match fields.keys().nth(per_op) {
                Some(key) => fields.split_off(&key.clone()),
                None => BTreeMap::new(),
            };
            self.write(
                KIND_PREFERENCES,
                FORGE_PULL_REQUESTS_ID,
                OpKind::Upsert,
                std::mem::replace(&mut fields, rest),
            );
        }
    }

    /// LWW write of resolved PRs (`false` when every one is already held).
    pub fn set_forge_pull_requests(&mut self, prs: &BTreeMap<String, ForgePullRequest>) -> bool {
        let held = self.forge_pull_requests();
        let changed: BTreeMap<String, Value> = prs
            .iter()
            .filter(|(chat, pr)| held.get(*chat) != Some(pr))
            .filter_map(|(chat, pr)| {
                Some((
                    ForgePullRequest::field_key(chat),
                    serde_json::to_value(pr).ok()?,
                ))
            })
            .collect();
        if changed.is_empty() {
            return false;
        }
        self.write_chunked(changed, WRITE_FIELDS);
        true
    }
}

#[cfg(test)]
mod tests {
    use zeron_proto::pr::PrState;

    use super::*;

    #[test]
    fn stamped_active_chats_list_and_resolutions_round_trip() {
        let mut doc = RegistryDoc::new("dev-a");
        for (id, archived, url) in [
            ("a", false, Some("https://github.com/o/r/pull/1")),
            ("b", true, Some("https://github.com/o/r/pull/2")),
            ("c", false, None),
        ] {
            let mut set = BTreeMap::new();
            set.insert("archived".to_owned(), json!(archived));
            if let Some(url) = url {
                set.insert("prUrl".to_owned(), json!(url));
            }
            doc.write(KIND_CHATS, id, OpKind::Upsert, set);
        }
        assert_eq!(
            doc.forge_pr_urls(),
            [("a".to_owned(), "https://github.com/o/r/pull/1".to_owned())]
        );

        let prs = BTreeMap::from([(
            "a".to_owned(),
            ForgePullRequest {
                chat_id: "a".into(),
                url: "https://github.com/o/r/pull/1".into(),
                number: 1,
                state: PrState::Merged,
                checked_at_ms: 5,
            },
        )]);
        assert!(doc.set_forge_pull_requests(&prs));
        assert_eq!(doc.forge_pull_requests(), prs);
        assert!(!doc.set_forge_pull_requests(&prs), "no echo");
    }

    #[test]
    fn archived_chats_drop_their_prs_and_are_asked_again_when_they_return() {
        let mut doc = RegistryDoc::new("dev-a");
        let url = |n: u64| format!("https://github.com/o/r/pull/{n}");
        let stamp = |doc: &mut RegistryDoc, id: &str, n: u64, archived: bool| {
            let mut set = BTreeMap::new();
            set.insert("archived".to_owned(), json!(archived));
            set.insert("prUrl".to_owned(), json!(url(n)));
            doc.write(KIND_CHATS, id, OpKind::Upsert, set);
        };
        stamp(&mut doc, "a", 1, false);
        stamp(&mut doc, "b", 2, false);
        let resolved: BTreeMap<String, ForgePullRequest> = ["a", "b"]
            .into_iter()
            .zip(1..)
            .map(|(chat, n)| {
                (
                    chat.to_owned(),
                    ForgePullRequest {
                        chat_id: chat.into(),
                        url: url(n),
                        number: n,
                        state: PrState::Merged,
                        checked_at_ms: 5,
                    },
                )
            })
            .collect();
        assert!(doc.set_forge_pull_requests(&resolved));

        let active = |doc: &RegistryDoc| -> HashSet<String> {
            doc.forge_pr_urls()
                .into_iter()
                .map(|(chat, _)| chat)
                .collect()
        };
        assert!(!doc.prune_forge_pull_requests(&active(&doc)), "all active");

        stamp(&mut doc, "b", 2, true);
        assert!(doc.prune_forge_pull_requests(&active(&doc)));
        assert_eq!(doc.forge_pull_requests().keys().collect::<Vec<_>>(), ["a"]);
        assert!(!doc.prune_forge_pull_requests(&active(&doc)), "no echo");

        // Unarchived: stamped and active again, with no PR held, so due.
        stamp(&mut doc, "b", 2, false);
        assert!(active(&doc).contains("b"));
        assert!(!doc.forge_pull_requests().contains_key("b"));
    }

    #[test]
    fn many_prs_write_in_ops_under_the_servers_cap() {
        let mut doc = RegistryDoc::new("dev-a");
        let prs: BTreeMap<String, ForgePullRequest> = (0..300u64)
            .map(|n| {
                let chat = format!("{n:0>8}-d569-42f2-9e34-751f3bee0972");
                let pr = ForgePullRequest {
                    chat_id: chat.clone(),
                    url: format!("https://github.com/xai-org/backoffice/pull/{n}"),
                    number: n,
                    state: PrState::Merged,
                    checked_at_ms: 1_792_000_000_000,
                };
                (chat, pr)
            })
            .collect();
        assert!(doc.set_forge_pull_requests(&prs));
        assert_eq!(doc.forge_pull_requests(), prs);
        for batch in doc.take_pushable() {
            for op in &batch.ops {
                assert!(serde_json::to_string(op).unwrap().len() <= 16 * 1024);
            }
        }
    }
}

//! PRs of chats hosted by Forge engines, from the synced
//! `preferences/forgePullRequests` row (`zeron_proto::forge_prs`): the badge
//! a row shows when no host answered for its checkout.

use std::collections::HashMap;
use std::sync::Mutex;

use zeron_doc::RegistryDoc;
use zeron_proto::ChangeRequestSummary;

use crate::lock;

/// Resolved PRs by chat id, in the badge's shape.
pub(crate) fn summaries(doc: &Mutex<RegistryDoc>) -> HashMap<String, ChangeRequestSummary> {
    lock(doc)
        .forge_pull_requests()
        .into_iter()
        .map(|(chat, pr)| (chat, pr.summary()))
        .collect()
}

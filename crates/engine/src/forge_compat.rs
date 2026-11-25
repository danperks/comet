//! Reading chats hosted by Forge engines.
//!
//! Forge trims long chats into shallow checkpoints, and a shallow checkpoint
//! only imports into an empty doc or one already on its lineage. A reader
//! that stamps `meta` on first open holds ops of its own outside it, so the
//! checkpoint parks as pending and the transcript stays empty. Nothing reads
//! a session doc's `meta` and its host stamps it anyway, so a reader starts
//! from an empty doc and lets the room fill it.

use loro::LoroDoc;
use zeron_doc::{DocError, SessionDoc};
use zeron_proto::Chat;

/// The doc a chat starts from when this device has no snapshot of it.
pub(crate) fn first_open_doc(
    chat_id: &str,
    row: Option<&Chat>,
    device_id: &str,
) -> Result<SessionDoc, DocError> {
    match row {
        Some(row) if row.device_id != device_id => Ok(SessionDoc::from_doc(LoroDoc::new())),
        _ => SessionDoc::init(chat_id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(device_id: &str) -> Chat {
        serde_json::from_value(serde_json::json!({
            "id": "c1",
            "deviceId": device_id,
            "archived": false,
            "createdAt": "2026-10-15T12:00:00Z",
        }))
        .expect("chat row")
    }

    /// A shallow checkpoint (what Forge's trim uploads) imports into a
    /// reader's first-open doc without parking as pending.
    #[test]
    fn a_reader_takes_a_shallow_checkpoint() {
        let host = SessionDoc::init("c1").unwrap();
        host.doc().get_list("messages").push("m1").unwrap();
        host.doc().commit();
        let frontiers = host.doc().oplog_frontiers();
        let shallow = host
            .doc()
            .export(loro::ExportMode::shallow_snapshot(&frontiers))
            .unwrap();

        let reader = first_open_doc("c1", Some(&row("forge-host")), "me").unwrap();
        let status = reader.doc().import(&shallow).unwrap();
        assert!(status.pending.is_none(), "{status:?}");
        assert_eq!(reader.doc().get_list("messages").len(), 1);

        let stamped = SessionDoc::init("c1").unwrap();
        let status = stamped.doc().import(&shallow).unwrap();
        assert!(
            status.pending.is_some(),
            "a stamped doc parks the checkpoint"
        );
    }

    #[test]
    fn the_host_and_a_chat_being_born_still_stamp_meta() {
        for doc in [
            first_open_doc("c1", Some(&row("me")), "me").unwrap(),
            first_open_doc("c1", None, "me").unwrap(),
        ] {
            assert!(doc.doc().get_map("meta").get("chatId").is_some());
        }
    }
}

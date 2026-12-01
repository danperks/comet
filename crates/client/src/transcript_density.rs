//! Account-scoped transcript density (`preferences/transcript` on the synced
//! registry, `zeron_proto::density`): how much of a turn's thinking and tool
//! calls the transcript shows across devices.

use std::sync::Mutex;

use zeron_doc::RegistryDoc;
use zeron_proto::density::is_density_key;

use crate::error::{ClientError, Result};
use crate::{Client, lock};

impl Client {
    /// The account's synced transcript density key (`compact`, `in-progress`,
    /// `default`, `detailed`), or `None` when no device has written a known one.
    pub fn transcript_density(&self) -> Option<String> {
        self.inner
            .workspace
            .mutate(|doc| doc.transcript_density())
            .filter(|key| is_density_key(key))
    }

    /// Write the account's transcript density key (`compact`, `in-progress`,
    /// `default`, `detailed`). Returns `Ok(false)` when unchanged; rejects
    /// unknown keys with [`ClientError::InvalidArgument`].
    pub fn set_transcript_density(&self, density: &str) -> Result<bool> {
        let density = density.trim();
        if !is_density_key(density) {
            return Err(ClientError::InvalidArgument(format!(
                "unknown transcript density: {density}"
            )));
        }
        self.inner
            .registry_write(|doc| Ok(doc.set_transcript_density(density)))
    }
}

/// The last density key a snapshot was derived under: a remote or local change
/// to `preferences/transcript` alone must still bump workspace revision so
/// observers (`AppModel`) pick it up.
#[derive(Debug, Default)]
pub(crate) struct SeenDensity(Mutex<Option<String>>);

impl SeenDensity {
    pub(crate) fn moved(&self, doc: &Mutex<RegistryDoc>) -> bool {
        let current = lock(doc).transcript_density();
        let mut seen = lock(&self.0);
        let moved = *seen != current;
        *seen = current;
        moved
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};
    use std::sync::Arc;

    use serde_json::json;
    use zeron_doc::{KIND_PREFERENCES, RegistryDoc, RegistryRow};

    use crate::config::{ClientConfig, Credentials};
    use crate::error::ClientError;
    use crate::workspace::WorkspaceStore;
    use crate::Client;

    fn demo_client() -> Client {
        let dir = tempfile::tempdir().unwrap();
        let mut config = ClientConfig::new("https://edge.invalid", dir.path());
        config.device_id = "ios-test".into();
        Client::new(
            config,
            Credentials::Demo(Default::default()),
            Arc::new(crate::events::NullListener),
        )
        .unwrap()
    }

    #[test]
    fn local_write_round_trips_and_skips_echo() {
        let client = demo_client();
        assert_eq!(client.transcript_density(), None);
        let rev0 = client.workspace().revision;

        assert_eq!(client.set_transcript_density("compact"), Ok(true));
        assert_eq!(client.transcript_density().as_deref(), Some("compact"));
        let rev1 = client.workspace().revision;
        assert!(rev1 > rev0, "density write must bump workspace revision");

        // Writing the same value is a no-op (no echo).
        assert_eq!(client.set_transcript_density("compact"), Ok(false));
        assert_eq!(client.workspace().revision, rev1);

        // Switching through all four valid keys works and bumps revision.
        for key in ["in-progress", "default", "detailed"] {
            let before = client.workspace().revision;
            assert_eq!(client.set_transcript_density(key), Ok(true));
            assert_eq!(client.transcript_density().as_deref(), Some(key));
            assert!(client.workspace().revision > before);
        }
    }

    #[test]
    fn invalid_keys_are_rejected_without_writing() {
        let client = demo_client();
        for bad in ["", "   ", "verbose", "Compact", "FULL"] {
            let err = client.set_transcript_density(bad).unwrap_err();
            assert!(
                matches!(err, ClientError::InvalidArgument(_)),
                "expected InvalidArgument for {bad:?}, got {err:?}"
            );
        }
        assert_eq!(client.transcript_density(), None);
    }

    #[test]
    fn remote_replica_sync_bumps_workspace_revision() {
        let store = WorkspaceStore::new(RegistryDoc::new("phone"), None);
        let rev0 = store.recompute("phone", &HashMap::new(), true).unwrap();
        assert_eq!(store.recompute("phone", &HashMap::new(), true), None);

        // Another device (desktop) writes `preferences/transcript` and the
        // server relays the authoritative row to this replica.
        let mut desktop = RegistryDoc::new("mac");
        assert!(desktop.set_transcript_density("in-progress"));
        let batches = desktop.take_pushable();
        let mut rows = Vec::new();
        for batch in &batches {
            for op in &batch.ops {
                let mut fields = BTreeMap::new();
                let mut clocks = BTreeMap::new();
                for (field, value) in op.set.iter().flatten() {
                    fields.insert(field.clone(), value.clone());
                    clocks.insert(field.clone(), op.hlc.clone());
                }
                rows.push(RegistryRow {
                    kind: op.kind.clone(),
                    id: op.id.clone(),
                    seq: 1,
                    deleted: false,
                    del_hlc: None,
                    fields,
                    clocks,
                });
            }
        }
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, KIND_PREFERENCES);
        assert_eq!(rows[0].id, "transcript");
        assert_eq!(rows[0].fields.get("density"), Some(&json!("in-progress")));

        store.mutate(|doc| {
            let _ = doc.apply_rows(1, rows);
        });
        assert_eq!(
            store.mutate(|doc| doc.transcript_density()).as_deref(),
            Some("in-progress")
        );

        let rev1 = store
            .recompute("phone", &HashMap::new(), true)
            .expect("remote density update must bump workspace revision");
        assert!(rev1 > rev0);
        assert_eq!(store.recompute("phone", &HashMap::new(), true), None);
    }
}

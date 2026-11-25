//! Per-row registry persistence in the [`DocsStore`] (see
//! `zeron_doc::registry::storage`): one `registry_rows` row per registry row
//! and a single `registry_meta` document. A batch writes only the rows the
//! doc changed, in one transaction with the meta, so a `lastSeenAt` write
//! costs one small row instead of the whole 6 MB JSON blob the `snapshots`
//! table used to hold under `registry1`.

use rusqlite::{OptionalExtension, params};
use zeron_doc::{KIND_CHATS, KIND_SESSIONS, PersistBatch, REGISTRY_DOC_ID, StoredRow};

use crate::store::{DocsStore, StoreError, store_blocking};

/// What a launch loads: the meta document, every warm row, and the ids of
/// the cold (archived) chats whose rows stayed on disk.
#[derive(Debug, Default)]
pub struct RegistryLoad {
    pub meta: Vec<u8>,
    pub warm: Vec<StoredRow>,
    pub cold_ids: Vec<String>,
}

/// What a batch wrote (tests and logs).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RegistryWrite {
    pub rows: usize,
    pub bytes: usize,
}

impl DocsStore {
    /// The per-row registry, or `None` when it has never been written (a
    /// fresh install, or a store still on the `registry1` blob).
    pub fn load_registry(&self) -> Result<Option<RegistryLoad>, StoreError> {
        store_blocking(|| {
            let conn = self.conn();
            let meta: Option<Vec<u8>> = conn
                .query_row("SELECT body FROM registry_meta WHERE id = 1", [], |row| {
                    row.get(0)
                })
                .optional()?;
            let Some(meta) = meta else {
                return Ok(None);
            };
            let mut stmt = conn.prepare(
                "SELECT id FROM registry_rows WHERE kind = ?1 AND archived = 1 ORDER BY id",
            )?;
            let cold_ids = stmt
                .query_map(params![KIND_CHATS], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            let mut stmt = conn.prepare(
                "SELECT kind, id, archived, body FROM registry_rows
                 WHERE NOT (kind IN (?1, ?2)
                            AND id IN (SELECT id FROM registry_rows WHERE kind = ?1 AND archived = 1))",
            )?;
            let warm = stmt
                .query_map(params![KIND_CHATS, KIND_SESSIONS], stored_row)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Some(RegistryLoad {
                meta,
                warm,
                cold_ids,
            }))
        })
    }

    /// The `chats` and `sessions` rows of `chat_ids` (warming cold chats).
    pub fn load_registry_chat_rows(
        &self,
        chat_ids: &[String],
    ) -> Result<Vec<StoredRow>, StoreError> {
        store_blocking(|| {
            let conn = self.conn();
            let mut stmt = conn.prepare(
                "SELECT kind, id, archived, body FROM registry_rows WHERE kind IN (?1, ?2) AND id = ?3",
            )?;
            let mut out = Vec::with_capacity(chat_ids.len() * 2);
            for id in chat_ids {
                let rows = stmt.query_map(params![KIND_CHATS, KIND_SESSIONS, id], stored_row)?;
                for row in rows {
                    out.push(row?);
                }
            }
            Ok(out)
        })
    }

    /// Every cold chat's rows (the archive view / a search warming them all).
    pub fn load_registry_cold_rows(&self) -> Result<Vec<StoredRow>, StoreError> {
        store_blocking(|| {
            let conn = self.conn();
            let mut stmt = conn.prepare(
                "SELECT kind, id, archived, body FROM registry_rows
                 WHERE kind IN (?1, ?2)
                   AND id IN (SELECT id FROM registry_rows WHERE kind = ?1 AND archived = 1)",
            )?;
            Ok(stmt
                .query_map(params![KIND_CHATS, KIND_SESSIONS], stored_row)?
                .collect::<Result<Vec<_>, _>>()?)
        })
    }

    /// Write a batch: meta plus the changed rows, one transaction. A
    /// `replace_all` batch clears the table first and retires the legacy
    /// `registry1` blob.
    pub fn save_registry_batch(&self, batch: &PersistBatch) -> Result<RegistryWrite, StoreError> {
        store_blocking(|| {
            let mut conn = self.conn();
            let tx = conn.transaction()?;
            if batch.replace_all {
                tx.execute("DELETE FROM registry_rows", [])?;
                tx.execute(
                    "DELETE FROM snapshots WHERE doc_id = ?1",
                    params![REGISTRY_DOC_ID],
                )?;
            }
            let mut write = RegistryWrite::default();
            {
                let mut upsert = tx.prepare_cached(
                    "INSERT INTO registry_rows (kind, id, archived, body) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(kind, id) DO UPDATE SET archived = excluded.archived, body = excluded.body",
                )?;
                for row in &batch.rows {
                    upsert.execute(params![row.kind, row.id, row.archived as i64, row.body])?;
                    write.rows += 1;
                    write.bytes += row.body.len() + row.kind.len() + row.id.len();
                }
            }
            tx.execute(
                "INSERT INTO registry_meta (id, body) VALUES (1, ?1)
                 ON CONFLICT(id) DO UPDATE SET body = excluded.body",
                params![batch.meta],
            )?;
            write.bytes += batch.meta.len();
            tx.commit()?;
            Ok(write)
        })
    }

    /// Row count in the per-row registry (tests).
    pub fn registry_row_count(&self) -> Result<usize, StoreError> {
        store_blocking(|| {
            Ok(self
                .conn()
                .query_row("SELECT COUNT(*) FROM registry_rows", [], |row| {
                    row.get::<_, i64>(0)
                })? as usize)
        })
    }
}

fn stored_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredRow> {
    Ok(StoredRow {
        kind: row.get(0)?,
        id: row.get(1)?,
        archived: row.get::<_, i64>(2)? != 0,
        body: row.get(3)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored(kind: &str, id: &str, archived: bool, body: &[u8]) -> StoredRow {
        StoredRow {
            kind: kind.into(),
            id: id.into(),
            archived,
            body: body.to_vec(),
        }
    }

    #[test]
    fn batches_write_only_their_rows_and_loads_split_warm_from_cold() {
        let dir = tempfile::tempdir().unwrap();
        let store = DocsStore::open(dir.path()).unwrap();
        assert!(store.load_registry().unwrap().is_none());
        // The legacy blob goes with the first full write.
        store.save_snapshot(REGISTRY_DOC_ID, b"legacy").unwrap();

        let first = PersistBatch {
            replace_all: true,
            meta: b"m1".to_vec(),
            rows: vec![
                stored(KIND_CHATS, "live", false, b"c-live"),
                stored(KIND_SESSIONS, "live", false, b"s-live"),
                stored(KIND_CHATS, "old", true, b"c-old"),
                stored(KIND_SESSIONS, "old", false, b"s-old"),
                stored("spaces", "sp", false, b"space"),
            ],
        };
        let write = store.save_registry_batch(&first).unwrap();
        assert_eq!(write.rows, 5);
        assert!(store.load_snapshot(REGISTRY_DOC_ID).unwrap().is_none());

        let load = store.load_registry().unwrap().unwrap();
        assert_eq!(load.meta, b"m1");
        assert_eq!(load.cold_ids, ["old"]);
        let mut warm: Vec<(String, String)> = load
            .warm
            .iter()
            .map(|r| (r.kind.clone(), r.id.clone()))
            .collect();
        warm.sort();
        assert_eq!(
            warm,
            [
                ("chats".to_owned(), "live".to_owned()),
                ("sessions".to_owned(), "live".to_owned()),
                ("spaces".to_owned(), "sp".to_owned()),
            ]
        );
        let cold = store.load_registry_cold_rows().unwrap();
        assert_eq!(cold.len(), 2);
        assert!(cold.iter().all(|r| r.id == "old"));
        let one = store.load_registry_chat_rows(&["old".to_owned()]).unwrap();
        assert_eq!(one.len(), 2);

        // An incremental batch touches one row and leaves the rest.
        let second = PersistBatch {
            replace_all: false,
            meta: b"m2".to_vec(),
            rows: vec![stored(KIND_CHATS, "live", false, b"c-live-2")],
        };
        let write = store.save_registry_batch(&second).unwrap();
        assert_eq!(write.rows, 1);
        assert_eq!(
            write.bytes,
            "c-live-2".len() + "chats".len() + "live".len() + 2
        );
        let load = store.load_registry().unwrap().unwrap();
        assert_eq!(load.meta, b"m2");
        assert_eq!(store.registry_row_count().unwrap(), 5);
        let live = load
            .warm
            .iter()
            .find(|r| r.kind == KIND_CHATS && r.id == "live")
            .unwrap();
        assert_eq!(live.body, b"c-live-2");

        // A replace drops rows the server no longer has.
        let third = PersistBatch {
            replace_all: true,
            meta: b"m3".to_vec(),
            rows: vec![stored(KIND_CHATS, "live", false, b"c-live-3")],
        };
        store.save_registry_batch(&third).unwrap();
        assert_eq!(store.registry_row_count().unwrap(), 1);
        assert!(store.load_registry().unwrap().unwrap().cold_ids.is_empty());
    }
}

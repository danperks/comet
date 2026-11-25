//! Per-row persistence for a [`RegistryDoc`] replica.
//!
//! The legacy format ([`RegistryDoc::to_bytes`]) is one JSON blob of every
//! row: 6 MB for a 2 200-chat workspace, re-serialised on every change and
//! parsed whole on every launch. This module gives the host two cheaper
//! shapes instead:
//!
//! - rows: each authoritative row is one [`StoredRow`] (kind + id + a compact
//!   binary body). The doc tracks which rows changed since the last
//!   [`RegistryDoc::take_persist_batch`], so a `lastSeenAt` write persists one
//!   row, not the workspace;
//! - a small `meta` document (cursor, clock, pending batches, …) that rides
//!   along with every batch.
//!
//! Bodies keep field values as JSON but encode clocks as `(ms, counter,
//! device-index)` tuples over a per-row device table — the HLC strings were
//! 3.5 MB of the 6 MB blob. The wire format to peers and the edge is
//! untouched: [`RegistryRow`] decodes to exactly what was encoded.
//!
//! Cold rows: with [`RegistryDoc::enable_cold_archive`] an archived chat's
//! rows (`chats` and `sessions` under its id) live only in the row store.
//! The doc keeps their ids so existence checks and local writes still work,
//! server updates to them are forwarded to disk without warming them, and a
//! server un-archive (or any host read that needs the row) warms them —
//! [`RegistryDoc::warm_rows`].

use super::*;

/// One persisted registry row: `(kind, id)` keys the store, `archived`
/// marks a chat row whose chat (and session) stay cold on the next load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredRow {
    pub kind: String,
    pub id: String,
    pub archived: bool,
    pub body: Vec<u8>,
}

/// What the host writes after a run of mutations: `meta` always, then
/// either every row (`replace_all`: the store's rows are replaced
/// wholesale, e.g. after a full `state` frame) or only the rows touched.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PersistBatch {
    pub replace_all: bool,
    pub meta: Vec<u8>,
    pub rows: Vec<StoredRow>,
}

impl PersistBatch {
    pub fn is_empty(&self) -> bool {
        !self.replace_all && self.rows.is_empty() && self.meta.is_empty()
    }
}

/// Everything in the doc that is not a row.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedMeta {
    v: u32,
    #[serde(default)]
    resync_epoch: u32,
    device_id: String,
    server_seq: u64,
    gc_floor: u64,
    clock: HlcClock,
    #[serde(default)]
    local_writes: bool,
    pending: Vec<PendingBatch>,
}

/// Rows whose stored copy is stale, by `(kind, id)`; `all` replaces the
/// store. `meta`: the meta document is stale whatever the generation says
/// (its last batch was not written).
#[derive(Debug, Default)]
pub(super) struct PersistDirty {
    pub(super) all: bool,
    pub(super) rows: HashSet<(String, String)>,
    pub(super) meta: bool,
}

impl PersistDirty {
    pub(super) fn mark(&mut self, kind: &str, id: &str) {
        if !self.all {
            self.rows.insert((kind.to_owned(), id.to_owned()));
        }
    }

    pub(super) fn mark_all(&mut self) {
        self.all = true;
        self.rows.clear();
    }
}

/// Whether a chat row's chat is archived (a tombstone never is).
pub(super) fn row_archived(row: &RegistryRow) -> bool {
    row.kind == KIND_CHATS
        && !row.deleted
        && row.fields.get("archived").and_then(Value::as_bool) == Some(true)
}

// ── body codec ──────────────────────────────────────────────────────────────

const BODY_VERSION: u8 = 1;
const FLAG_DELETED: u8 = 1;
const FLAG_DEL_HLC: u8 = 2;
const CLOCK_CANONICAL: u8 = 0;
const CLOCK_RAW: u8 = 1;

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    put_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn u8(&mut self) -> Result<u8, DocError> {
        let byte = *self
            .bytes
            .get(self.at)
            .ok_or_else(|| DocError::Schema("registry row body truncated".into()))?;
        self.at += 1;
        Ok(byte)
    }

    fn varint(&mut self) -> Result<u64, DocError> {
        let mut value = 0u64;
        let mut shift = 0;
        loop {
            let byte = self.u8()?;
            if shift >= 64 {
                return Err(DocError::Schema("registry row varint overflow".into()));
            }
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
            shift += 7;
        }
    }

    fn bytes(&mut self) -> Result<&'a [u8], DocError> {
        let len = self.varint()? as usize;
        let end = self
            .at
            .checked_add(len)
            .filter(|end| *end <= self.bytes.len())
            .ok_or_else(|| DocError::Schema("registry row body truncated".into()))?;
        let slice = &self.bytes[self.at..end];
        self.at = end;
        Ok(slice)
    }

    fn string(&mut self) -> Result<String, DocError> {
        String::from_utf8(self.bytes()?.to_vec())
            .map_err(|_| DocError::Schema("registry row body not UTF-8".into()))
    }
}

/// `{ms:013}-{counter:06}-{device}` → its parts, only when re-encoding them
/// reproduces the string byte for byte (anything else is stored raw).
fn parse_canonical_hlc(clock: &str) -> Option<(u64, u32, &str)> {
    let (ms, rest) = clock.split_at_checked(13)?;
    let rest = rest.strip_prefix('-')?;
    let (counter, rest) = rest.split_at_checked(6)?;
    let device = rest.strip_prefix('-')?;
    if !ms.bytes().all(|b| b.is_ascii_digit()) || !counter.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let ms: u64 = ms.parse().ok()?;
    let counter: u32 = counter.parse().ok()?;
    (encode_hlc(i64::try_from(ms).ok()?, counter, device) == clock).then_some((ms, counter, device))
}

struct DeviceTable<'a> {
    devices: Vec<&'a str>,
}

impl<'a> DeviceTable<'a> {
    fn index(&mut self, device: &'a str) -> u64 {
        if let Some(at) = self.devices.iter().position(|d| *d == device) {
            return at as u64;
        }
        self.devices.push(device);
        (self.devices.len() - 1) as u64
    }
}

/// The table is written before the clocks, so encoding is two passes over
/// the row (`encode_row`); by the second every device is already indexed.
fn put_clock<'a>(out: &mut Vec<u8>, devices: &mut DeviceTable<'a>, clock: &'a str) {
    match parse_canonical_hlc(clock) {
        Some((ms, counter, device)) => {
            out.push(CLOCK_CANONICAL);
            put_varint(out, ms);
            put_varint(out, u64::from(counter));
            put_varint(out, devices.index(device));
        }
        None => {
            out.push(CLOCK_RAW);
            put_bytes(out, clock.as_bytes());
        }
    }
}

fn read_clock(reader: &mut Reader<'_>, devices: &[String]) -> Result<String, DocError> {
    match reader.u8()? {
        CLOCK_CANONICAL => {
            let ms = reader.varint()?;
            let counter = reader.varint()?;
            let device = reader.varint()? as usize;
            let device = devices
                .get(device)
                .ok_or_else(|| DocError::Schema("registry row clock device index".into()))?;
            Ok(encode_hlc(
                i64::try_from(ms).map_err(|_| DocError::Schema("registry row clock ms".into()))?,
                u32::try_from(counter)
                    .map_err(|_| DocError::Schema("registry row clock counter".into()))?,
                device,
            ))
        }
        CLOCK_RAW => reader.string(),
        tag => Err(DocError::Schema(format!("registry row clock tag {tag}"))),
    }
}

/// Encode a row for the store.
pub fn encode_row(row: &RegistryRow) -> Result<StoredRow, DocError> {
    // Pass 1: the device table, in first-use order (del_hlc, then clocks in
    // key order), so the decoder can read clocks in one pass.
    let mut devices = DeviceTable {
        devices: Vec::new(),
    };
    for clock in row.del_hlc.iter().chain(row.clocks.values()) {
        if let Some((_, _, device)) = parse_canonical_hlc(clock) {
            devices.index(device);
        }
    }
    let mut out = Vec::with_capacity(64 + row.fields.len() * 48 + row.clocks.len() * 24);
    out.push(BODY_VERSION);
    put_varint(&mut out, row.seq);
    let mut flags = 0;
    if row.deleted {
        flags |= FLAG_DELETED;
    }
    if row.del_hlc.is_some() {
        flags |= FLAG_DEL_HLC;
    }
    out.push(flags);
    put_varint(&mut out, devices.devices.len() as u64);
    for device in &devices.devices {
        put_bytes(&mut out, device.as_bytes());
    }
    if let Some(del_hlc) = &row.del_hlc {
        put_clock(&mut out, &mut devices, del_hlc);
    }
    put_bytes(&mut out, &serde_json::to_vec(&row.fields)?);
    put_varint(&mut out, row.clocks.len() as u64);
    for (key, clock) in &row.clocks {
        put_bytes(&mut out, key.as_bytes());
        put_clock(&mut out, &mut devices, clock);
    }
    Ok(StoredRow {
        kind: row.kind.clone(),
        id: row.id.clone(),
        archived: row_archived(row),
        body: out,
    })
}

/// Decode a stored row.
pub fn decode_row(stored: &StoredRow) -> Result<RegistryRow, DocError> {
    let mut reader = Reader {
        bytes: &stored.body,
        at: 0,
    };
    let version = reader.u8()?;
    if version != BODY_VERSION {
        return Err(DocError::Schema(format!(
            "unknown registry row body version {version}"
        )));
    }
    let seq = reader.varint()?;
    let flags = reader.u8()?;
    let device_count = reader.varint()? as usize;
    let mut devices = Vec::with_capacity(device_count);
    for _ in 0..device_count {
        devices.push(reader.string()?);
    }
    let del_hlc = if flags & FLAG_DEL_HLC != 0 {
        Some(read_clock(&mut reader, &devices)?)
    } else {
        None
    };
    let fields: BTreeMap<String, Value> = serde_json::from_slice(reader.bytes()?)?;
    let clock_count = reader.varint()? as usize;
    let mut clocks = BTreeMap::new();
    for _ in 0..clock_count {
        let key = reader.string()?;
        let clock = read_clock(&mut reader, &devices)?;
        clocks.insert(key, clock);
    }
    Ok(RegistryRow {
        kind: stored.kind.clone(),
        id: stored.id.clone(),
        seq,
        deleted: flags & FLAG_DELETED != 0,
        del_hlc,
        fields,
        clocks,
    })
}

// ── the doc ─────────────────────────────────────────────────────────────────

impl RegistryDoc {
    /// Keep archived chats cold: rows for them that arrive from the server
    /// (or are loaded) stay out of the in-memory set and go to the store
    /// only. Hosts that need every row in memory (the engine) leave this off.
    pub fn enable_cold_archive(&mut self) {
        self.cold_enabled = true;
    }

    /// Whether `chat_id`'s rows are cold (on disk, not in memory).
    pub fn is_cold(&self, chat_id: &str) -> bool {
        self.cold.contains(chat_id)
    }

    /// Ids of every cold chat.
    pub fn cold_ids(&self) -> impl Iterator<Item = &str> {
        self.cold.iter().map(String::as_str)
    }

    /// Cold chats a queued local op targets: the host warms these first, so
    /// the overlay can show the write.
    pub fn cold_ids_with_pending(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .pending_ops()
            .filter(|op| {
                (op.kind == KIND_CHATS || op.kind == KIND_SESSIONS) && self.cold.contains(&op.id)
            })
            .map(|op| op.id.clone())
            .collect();
        ids.sort();
        ids.dedup();
        ids
    }

    /// Cold chats the server un-archived whose `sessions` rows the host must
    /// load ([`Self::warm_rows`]); drained.
    pub fn take_warm_requests(&mut self) -> Vec<String> {
        std::mem::take(&mut self.warm_requests)
    }

    /// Rebuild from the row store: `meta` as written by the last batch,
    /// `warm` every row except cold chats' `chats`/`sessions` rows, and
    /// `cold_ids` those chats. Nothing is dirty afterwards.
    pub fn from_stored(
        meta: &[u8],
        warm: &[StoredRow],
        cold_ids: impl IntoIterator<Item = String>,
        device_id: &str,
    ) -> Result<Self, DocError> {
        let meta: PersistedMeta = serde_json::from_slice(meta)?;
        if meta.v != 1 {
            return Err(DocError::Schema(format!(
                "unknown registry meta version {}",
                meta.v
            )));
        }
        let mut doc = Self::new(device_id);
        doc.cold_enabled = true;
        doc.server_seq = if meta.resync_epoch < CURRENT_RESYNC_EPOCH {
            0
        } else {
            meta.server_seq
        };
        doc.gc_floor = meta.gc_floor;
        doc.clock = meta.clock;
        doc.local_writes = meta.local_writes;
        doc.pending = meta.pending;
        doc.cold = cold_ids.into_iter().collect();
        for stored in warm {
            let row = decode_row(stored)?;
            doc.authoritative
                .entry(row.kind.clone())
                .or_default()
                .insert(row.id.clone(), row);
        }
        // Nothing is dirty after a load — unless the queue compacted (see
        // `from_bytes`), which the next batch's meta then records.
        doc.dirty = PersistDirty::default();
        doc.persisted_generation = doc.generation;
        if doc.coalesce_unsent() > 0 {
            tracing::info!(
                batches = doc.pending.len(),
                "registry: compacted queued writes on load"
            );
        }
        Ok(doc)
    }

    /// Every row the doc holds must be rewritten on the next batch
    /// (migration from the blob format, or a store the host found empty).
    pub fn mark_persist_all(&mut self) {
        self.dirty.mark_all();
    }

    /// Whether [`Self::take_persist_batch`] would write anything.
    pub fn has_persist_work(&self) -> bool {
        self.dirty.all
            || self.dirty.meta
            || !self.dirty.rows.is_empty()
            || self.generation != self.persisted_generation
    }

    /// The rows (and meta) changed since the last call, encoded for the
    /// store; clears the dirty set. A batch the store fails to write goes
    /// back through [`Self::restore_persist_batch`].
    ///
    /// Rows of `replace_all` batches are the doc's entire row set (warm and
    /// cold). A cold chat whose rows are only on disk cannot be part of
    /// one, so while any exists the batch upserts every row the doc holds
    /// instead of replacing the store.
    pub fn take_persist_batch(&mut self) -> Result<PersistBatch, DocError> {
        let dirty = std::mem::take(&mut self.dirty);
        self.persisted_generation = self.generation;
        let cold_updates = std::mem::take(&mut self.cold_updates);
        let replace_all = dirty.all
            && self
                .cold
                .iter()
                .all(|id| cold_updates.contains_key(&(KIND_CHATS.to_owned(), id.clone())));
        let meta = serde_json::to_vec(&PersistedMeta {
            v: 1,
            resync_epoch: CURRENT_RESYNC_EPOCH,
            device_id: self.device_id.clone(),
            server_seq: self.server_seq,
            gc_floor: self.gc_floor,
            clock: self.clock.clone(),
            local_writes: self.local_writes,
            pending: self.pending.clone(),
        })?;
        let mut rows = Vec::new();
        if dirty.all {
            for row in self
                .authoritative
                .values()
                .flat_map(|m| m.values())
                .chain(cold_updates.values())
            {
                rows.push(encode_row(row)?);
            }
        } else {
            for (kind, id) in &dirty.rows {
                let row = cold_updates
                    .get(&(kind.clone(), id.clone()))
                    .or_else(|| self.authoritative.get(kind).and_then(|m| m.get(id)));
                if let Some(row) = row {
                    rows.push(encode_row(row)?);
                }
            }
            rows.sort_by(|a, b| (&a.kind, &a.id).cmp(&(&b.kind, &b.id)));
        }
        Ok(PersistBatch {
            replace_all,
            meta,
            rows,
        })
    }

    /// Give back a batch the store failed to write: its rows are dirty
    /// again (and its cold rows back in the outbox), so the next batch
    /// writes what this one would have. Rows changed since keep their newer
    /// copy.
    pub fn restore_persist_batch(&mut self, batch: PersistBatch) {
        self.dirty.meta = true;
        if batch.replace_all {
            self.dirty.mark_all();
        }
        for stored in &batch.rows {
            self.dirty.mark(&stored.kind, &stored.id);
            let key = (stored.kind.clone(), stored.id.clone());
            if !matches!(stored.kind.as_str(), KIND_CHATS | KIND_SESSIONS)
                || !self.cold.contains(&stored.id)
                || self.cold_updates.contains_key(&key)
            {
                continue;
            }
            match decode_row(stored) {
                Ok(row) => {
                    self.cold_updates.insert(key, row);
                }
                Err(err) => {
                    tracing::warn!(kind = %stored.kind, id = %stored.id, error = %err, "registry: unsaved cold row unreadable");
                }
            }
        }
    }

    /// Bring cold rows into memory (the host read them from the store). A
    /// row the server has since updated keeps the newer copy; a row already
    /// warm is left alone. The chats stop being cold.
    pub fn warm_rows(&mut self, rows: impl IntoIterator<Item = RegistryRow>) {
        let mut touched = false;
        for row in rows {
            let key = (row.kind.clone(), row.id.clone());
            self.cold.remove(&row.id);
            let row = match self.cold_updates.remove(&key) {
                Some(newer) => newer,
                None => row,
            };
            if self
                .authoritative
                .get(&row.kind)
                .is_some_and(|m| m.contains_key(&row.id))
            {
                continue;
            }
            touched = true;
            self.touch_overlay(&row.kind, &row.id);
            self.authoritative
                .entry(row.kind.clone())
                .or_default()
                .insert(row.id.clone(), row);
        }
        if touched {
            self.generation += 1;
        }
    }

    /// Stop treating `chat_ids` as cold without warming anything (the store
    /// had no rows for them).
    pub fn forget_cold(&mut self, chat_ids: &[String]) {
        for id in chat_ids {
            self.cold.remove(id);
        }
    }

    /// Move every warm archived chat (its `chats` and `sessions` rows) to
    /// the cold set, keeping its rows for the next persist batch. Chats a
    /// queued local op targets stay warm. Returns how many chats went cold.
    pub fn demote_archived(&mut self) -> usize {
        self.cold_enabled = true;
        let pending: HashSet<&str> = self
            .pending_ops()
            .filter(|op| op.kind == KIND_CHATS || op.kind == KIND_SESSIONS)
            .map(|op| op.id.as_str())
            .collect();
        let ids: Vec<String> = self
            .authoritative
            .get(KIND_CHATS)
            .map(|m| {
                m.values()
                    .filter(|row| row_archived(row) && !pending.contains(row.id.as_str()))
                    .map(|row| row.id.clone())
                    .collect()
            })
            .unwrap_or_default();
        if ids.is_empty() {
            return 0;
        }
        for id in &ids {
            for kind in [KIND_CHATS, KIND_SESSIONS] {
                if let Some(row) = self.authoritative.get_mut(kind).and_then(|m| m.remove(id)) {
                    self.touch_overlay(kind, id);
                    self.dirty.mark(kind, id);
                    self.cold_updates.insert((kind.to_owned(), id.clone()), row);
                }
            }
            self.cold.insert(id.clone());
        }
        self.generation += 1;
        ids.len()
    }

    /// Where a server row for a cold chat goes: `true` when it was absorbed
    /// cold (store only). An un-archive or tombstone of a cold chat warms it
    /// (and asks the host for its session row); a new archived chat arrives
    /// cold.
    pub(super) fn absorb_cold(&mut self, row: &RegistryRow) -> bool {
        if !self.cold_enabled || (row.kind != KIND_CHATS && row.kind != KIND_SESSIONS) {
            return false;
        }
        let cold = self.cold.contains(&row.id);
        if row.kind == KIND_CHATS {
            let pending = self
                .pending_ops()
                .any(|op| op.kind == KIND_CHATS && op.id == row.id);
            if row_archived(row) && !pending {
                let warm = self
                    .authoritative
                    .get(KIND_CHATS)
                    .is_some_and(|m| m.contains_key(&row.id));
                if cold || !warm {
                    self.cold.insert(row.id.clone());
                    self.dirty.mark(&row.kind, &row.id);
                    self.cold_updates
                        .insert((row.kind.clone(), row.id.clone()), row.clone());
                    return true;
                }
                return false;
            }
            if cold {
                // Warming: the session row is on disk (or in the cold
                // outbox, newer than disk — it becomes warm right now).
                self.cold.remove(&row.id);
                let session_key = (KIND_SESSIONS.to_owned(), row.id.clone());
                match self.cold_updates.remove(&session_key) {
                    Some(session) => {
                        self.touch_overlay(KIND_SESSIONS, &row.id);
                        self.authoritative
                            .entry(KIND_SESSIONS.to_owned())
                            .or_default()
                            .insert(row.id.clone(), session);
                    }
                    None => self.warm_requests.push(row.id.clone()),
                }
                self.cold_updates
                    .remove(&(KIND_CHATS.to_owned(), row.id.clone()));
            }
            return false;
        }
        // Sessions row.
        if cold {
            self.dirty.mark(&row.kind, &row.id);
            self.cold_updates
                .insert((row.kind.clone(), row.id.clone()), row.clone());
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(kind: &str, id: &str, fields: &[(&str, Value)], clocks: &[(&str, &str)]) -> RegistryRow {
        RegistryRow {
            kind: kind.into(),
            id: id.into(),
            seq: 77,
            deleted: false,
            del_hlc: None,
            fields: fields
                .iter()
                .map(|(k, v)| ((*k).to_owned(), v.clone()))
                .collect(),
            clocks: clocks
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
        }
    }

    #[test]
    fn rows_round_trip_through_the_compact_body() {
        let live = row(
            KIND_CHATS,
            "c1",
            &[
                ("id", json!("c1")),
                ("archived", json!(true)),
                ("title", json!("héllo — wörld")),
                ("config", json!({"harness": "mock", "model": null})),
            ],
            &[
                ("archived", &encode_hlc(1_700_000_000_123, 0, "dev-a")),
                ("config", &encode_hlc(1_700_000_000_123, 5, "dev-b")),
                ("id", &encode_hlc(1_699_999_999_999, 999_999, "dev-a")),
                // Not canonical: stored raw, reproduced exactly.
                ("title", "weird-clock"),
            ],
        );
        let stored = encode_row(&live).unwrap();
        assert!(stored.archived);
        assert_eq!(decode_row(&stored).unwrap(), live);

        let mut tomb = RegistryRow::tombstone(KIND_SESSIONS, "c1", encode_hlc(5, 1, "x"));
        tomb.seq = 1 << 40;
        let stored = encode_row(&tomb).unwrap();
        assert!(!stored.archived);
        assert_eq!(decode_row(&stored).unwrap(), tomb);

        // Odd clock strings that LOOK canonical but are not (sign, width,
        // leading zeros that re-encode differently) survive too.
        for odd in [
            "-000000000001-000000-x",
            "00000000000001-000000-x",
            "0000000000001-0000000-x",
            "",
            "1-2-3",
        ] {
            let r = row(KIND_CHATS, "o", &[("a", json!(1))], &[("a", odd)]);
            assert_eq!(decode_row(&encode_row(&r).unwrap()).unwrap(), r, "{odd:?}");
        }
    }

    #[test]
    fn compact_body_is_much_smaller_than_json_for_clock_heavy_rows() {
        let clocks: Vec<(String, String)> = (0..11)
            .map(|i| {
                (
                    format!("field{i}"),
                    encode_hlc(
                        1_700_000_000_000 + i,
                        0,
                        "0d2c4e6f-8a1b-4c3d-9e5f-7a8b9c0d1e2f",
                    ),
                )
            })
            .collect();
        let fields: Vec<(&str, Value)> =
            clocks.iter().map(|(k, _)| (k.as_str(), json!(1))).collect();
        let clocks: Vec<(&str, &str)> = clocks
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let r = row(KIND_SESSIONS, "s", &fields, &clocks);
        let json = serde_json::to_vec(&r).unwrap().len();
        let body = encode_row(&r).unwrap().body.len();
        assert!(body * 2 < json, "body {body} vs json {json}");
    }
}

//! chat2 wire frames — Rust twin of `edge/src/chat-frames.ts` (the DO's
//! codec). Binary WS frames: `[type u8][headerLen u32 LE][header JSON][payload]`.
//! Headers are tiny JSON; payloads are opaque bytes (Loro updates, checkpoint
//! frontiers, presence ephemera). Cross-language contract — the layout tests
//! here pin the same vectors as the TS suite; change both together.

use serde::{Deserialize, Serialize};

/// Frame type bytes (shared client/server space; mirror `FRAME` in TS).
pub mod frame_type {
    pub const HELLO: u8 = 0x01;
    pub const STATE: u8 = 0x02;
    pub const ROWS_REQ: u8 = 0x03;
    pub const ROW: u8 = 0x04;
    pub const ROWS_DONE: u8 = 0x05;
    pub const PUSH: u8 = 0x06;
    pub const ACK: u8 = 0x07;
    pub const PRESENCE: u8 = 0x08;
    pub const PROBE: u8 = 0x09;
    pub const PROBE_OK: u8 = 0x0a;
    pub const ERROR: u8 = 0x0b;
    // The relay layer (docs/design/relay-layer.md).
    pub const RELAY: u8 = 0x0c;
    pub const ANNOUNCE: u8 = 0x0d;
    pub const SYNC_REQ: u8 = 0x0e;
    pub const SYNC_DATA: u8 = 0x0f;
    pub const ENQUEUE: u8 = 0x10;
    pub const QUEUED: u8 = 0x11;
    pub const QUEUE_REQ: u8 = 0x12;
    pub const QUEUE_DONE: u8 = 0x13;
    pub const DELIVERED: u8 = 0x14;
    pub const LEGACY_PEER: u8 = 0x15;
    // Forge: batched live rows and attachment, numbered from 0x40 to stay
    // clear of upstream's frames. (Before the relay layer took 0x0c and 0x0d
    // these were ROWS = 0x0c under the capability "rows", and ATTACH = 0x0d.)
    /// Server → client, only to sockets whose hello declared `caps:
    /// ["rows2"]`: several relayed rows in one frame (`{rows: [{seq, device,
    /// batchId, len}, …]}` + the concatenated payloads, seq-ascending).
    pub const ROWS: u8 = 0x40;
    /// Client → server: `{attached}` — whether this socket wants live relays.
    /// A detached socket keeps its membership (pushes, acks, presence) but
    /// gets no `row`/`rows` until it attaches again and asks for a backfill.
    pub const ATTACH: u8 = 0x41;
}

/// Frames a room forwards to the relay layer's task, not the row protocol.
pub fn is_relay_frame(kind: u8) -> bool {
    matches!(
        kind,
        frame_type::RELAY
            | frame_type::ANNOUNCE
            | frame_type::SYNC_REQ
            | frame_type::SYNC_DATA
            | frame_type::QUEUE_DONE
            | frame_type::LEGACY_PEER
    )
}

/// Capabilities a client declares in its hello.
pub const CLIENT_CAPS: &[&str] = &[CAP_ROWS];
/// Accepts batched `rows` frames.
pub const CAP_ROWS: &str = "rows2";

/// Headers are ids + a few integers; anything bigger is a peer bug.
pub const MAX_HEADER_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq)]
pub struct WireFrame {
    pub kind: u8,
    pub header: serde_json::Value,
    pub payload: Vec<u8>,
}

pub fn encode(kind: u8, header: &impl Serialize, payload: &[u8]) -> Vec<u8> {
    let header = serde_json::to_vec(header).expect("frame header serializes");
    let mut out = Vec::with_capacity(5 + header.len() + payload.len());
    out.push(kind);
    out.extend_from_slice(&(header.len() as u32).to_le_bytes());
    out.extend_from_slice(&header);
    out.extend_from_slice(payload);
    out
}

/// `None` = malformed. Unknown type bytes are NOT rejected here (unlike the
/// DO): the client tolerates future server frame types by skipping them.
pub fn decode(bytes: &[u8]) -> Option<WireFrame> {
    if bytes.len() < 5 {
        return None;
    }
    let kind = bytes[0];
    let header_len = u32::from_le_bytes(bytes[1..5].try_into().ok()?) as usize;
    if header_len > MAX_HEADER_BYTES || 5 + header_len > bytes.len() {
        return None;
    }
    let header: serde_json::Value = serde_json::from_slice(&bytes[5..5 + header_len]).ok()?;
    if !header.is_object() {
        return None;
    }
    Some(WireFrame {
        kind,
        header,
        payload: bytes[5 + header_len..].to_vec(),
    })
}

// ── typed headers (parse via `serde_json::from_value(frame.header)`) ────────

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HelloHeader<'a> {
    pub cursor: u64,
    pub device: &'a str,
    /// See [`CLIENT_CAPS`]; an older edge ignores the field.
    pub caps: &'a [&'a str],
    /// Initial attachment (see [`frame_type::ATTACH`]).
    pub attached: bool,
    /// `Some(1)` asks for the relay layer. Absent, the frame is unchanged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relay: Option<u8>,
    /// `Some(3)`: this device knows the chat is on generation 3, so a host that's
    /// away is worth waking.
    #[serde(rename = "gen", skip_serializing_if = "Option::is_none")]
    pub room_gen: Option<u8>,
    /// `Some(1)`: this device is the chat's host and is relaying.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relaying: Option<u8>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachHeader {
    pub attached: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RowsReqHeader {
    pub after: u64,
    pub exclude_own: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PushHeader<'a> {
    pub batch_id: &'a str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PresenceOutHeader {
    pub at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StateHeader {
    pub head_seq: u64,
    pub seq_floor: u64,
    pub checkpoint_seq: u64,
    pub checkpoint_size: u64,
    #[serde(default)]
    pub row_count: u64,
    #[serde(default)]
    pub row_bytes: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RowHeader {
    pub seq: u64,
    pub device: String,
    pub batch_id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RowsDoneHeader {
    pub head_seq: u64,
}

/// One entry of a batched `rows` frame; `len` is its slice of the payload.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RowsEntry {
    pub seq: u64,
    pub device: String,
    pub batch_id: String,
    pub len: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RowsHeader {
    pub rows: Vec<RowsEntry>,
}

impl RowsHeader {
    /// Split the frame payload into `(entry, bytes)` pairs. `None` when the
    /// lengths do not add up to the payload (a malformed frame).
    pub fn split<'a>(&'a self, payload: &'a [u8]) -> Option<Vec<(&'a RowsEntry, &'a [u8])>> {
        let mut offset = 0usize;
        let mut out = Vec::with_capacity(self.rows.len());
        for entry in &self.rows {
            let len = usize::try_from(entry.len).ok()?;
            let end = offset.checked_add(len)?;
            out.push((entry, payload.get(offset..end)?));
            offset = end;
        }
        (offset == payload.len()).then_some(out)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AckHeader {
    pub batch_id: String,
    pub seq: u64,
    #[serde(default)]
    pub dup: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PresenceInHeader {
    pub device: String,
    pub at: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeOkHeader {
    pub head_seq: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ErrorHeader {
    pub code: String,
    #[serde(default)]
    pub message: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_the_wire_layout() {
        // Must match the TS vector: [type][headerLen u32 LE][header][payload].
        let frame = encode(
            frame_type::PUSH,
            &serde_json::json!({"batchId": "b1"}),
            &[9, 8, 7],
        );
        assert_eq!(frame[0], frame_type::PUSH);
        let header = br#"{"batchId":"b1"}"#;
        assert_eq!(&frame[1..5], &(header.len() as u32).to_le_bytes());
        assert_eq!(&frame[5..5 + header.len()], header);
        assert_eq!(&frame[5 + header.len()..], &[9, 8, 7]);
    }

    #[test]
    fn round_trips_and_rejects_malformed() {
        let payload = vec![1u8; 1000];
        let frame = encode(frame_type::ROW, &serde_json::json!({"seq": 7}), &payload);
        let decoded = decode(&frame).unwrap();
        assert_eq!(decoded.kind, frame_type::ROW);
        assert_eq!(decoded.header["seq"], 7);
        assert_eq!(decoded.payload, payload);

        assert!(decode(&[]).is_none());
        assert!(decode(&[frame_type::HELLO]).is_none());
        // Header length past the buffer.
        let mut truncated = encode(frame_type::HELLO, &serde_json::json!({}), &[]);
        truncated[1..5].copy_from_slice(&9999u32.to_le_bytes());
        assert!(decode(&truncated).is_none());
        // Non-object header.
        let arr = encode(frame_type::HELLO, &serde_json::json!([1]), &[]);
        assert!(decode(&arr).is_none());
        // Oversized header.
        let fat = encode(
            frame_type::HELLO,
            &serde_json::json!({"pad": "x".repeat(MAX_HEADER_BYTES)}),
            &[],
        );
        assert!(decode(&fat).is_none());
    }

    #[test]
    fn typed_headers_parse_server_shapes() {
        let state: StateHeader = serde_json::from_value(serde_json::json!({
            "headSeq": 10, "seqFloor": 3, "checkpointSeq": 3,
            "checkpointSize": 160_000, "rowCount": 7, "rowBytes": 14_000
        }))
        .unwrap();
        assert_eq!(state.head_seq, 10);
        assert_eq!(state.checkpoint_seq, 3);
        let ack: AckHeader =
            serde_json::from_value(serde_json::json!({"batchId": "b", "seq": 4})).unwrap();
        assert!(!ack.dup);
    }

    #[test]
    fn batched_rows_split_by_declared_lengths() {
        let header: RowsHeader = serde_json::from_value(serde_json::json!({
            "rows": [
                {"seq": 5, "device": "a", "batchId": "b5", "len": 3},
                {"seq": 6, "device": "b", "batchId": "b6", "len": 0},
                {"seq": 7, "device": "a", "batchId": "b7", "len": 2}
            ]
        }))
        .unwrap();
        let payload = [1u8, 2, 3, 9, 9];
        let rows = header.split(&payload).unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!((rows[0].0.seq, rows[0].1), (5, &[1u8, 2, 3][..]));
        assert_eq!((rows[1].0.seq, rows[1].1), (6, &[][..]));
        assert_eq!((rows[2].0.seq, rows[2].1), (7, &[9u8, 9][..]));
        // Lengths must account for every payload byte, no more, no less.
        assert!(header.split(&payload[..4]).is_none());
        assert!(header.split(&[0u8; 6]).is_none());
    }
}

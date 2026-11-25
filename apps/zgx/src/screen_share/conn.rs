//! A connection to this computer's engine that a thread of its own holds,
//! blocking: a live screen's worker starts its share, watches its frames and
//! sends its input here, apart from the interface's connection, so a
//! stream's megabytes never cross the interface's thread.
//!
//! The engine's IPC, as src/engine/rpc.rs speaks it: `{ id, method, params }`
//! out; `{ id, ok }`, `{ id, err }`, a watch's `{ id, item }` and its
//! `{ id, done }` back.

use std::collections::VecDeque;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value as Json, json};

use crate::engine::rpc::{self, DialError, Socket};

/// The frames kept for [`Conn::next`] while a call waits.
const KEPT: usize = 32;

pub struct Conn {
    socket: Socket,
    next_id: u64,
    /// Frames read while a call waited for its own answer.
    kept: VecDeque<Json>,
    /// A message's frames not yet handed out (one message may carry several
    /// lines).
    lines: VecDeque<Json>,
}

impl Conn {
    /// The engine listening on `port`, by the token in `data_dir`.
    pub fn dial(port: u16, data_dir: &Path) -> Result<Self, String> {
        let token = rpc::read_token(data_dir);
        let socket = rpc::dial(port, token.as_deref()).map_err(|error| match error {
            DialError::Refused => "offline".to_string(),
            DialError::Unauthorized => "unauthorized".to_string(),
            DialError::Other(error) => error,
        })?;
        Ok(Self { socket, next_id: 1, kept: VecDeque::new(), lines: VecDeque::new() })
    }

    /// A request sent, its answer left to come: its id.
    pub fn send(&mut self, method: &str, params: Json) -> Result<u64, String> {
        let id = self.next_id;
        self.next_id += 1;
        self.post(json!({ "id": id, "method": method, "params": params }))?;
        Ok(id)
    }

    /// A watch let go.
    pub fn cancel(&mut self, id: u64) {
        let _ = self.post(json!({ "id": id, "cancel": true }));
    }

    fn post(&mut self, frame: Json) -> Result<(), String> {
        self.socket.send(tungstenite::Message::text(frame.to_string())).map_err(|error| error.to_string())
    }

    /// The next frame off the socket, waiting at most `within`: `None` when
    /// none came.
    fn read(&mut self, within: Duration) -> Result<Option<Json>, String> {
        if let Some(frame) = self.lines.pop_front() {
            return Ok(Some(frame));
        }
        let _ = self.socket.get_mut().set_read_timeout(Some(within.max(Duration::from_millis(1))));
        match self.socket.read() {
            Ok(tungstenite::Message::Text(text)) => {
                self.lines.extend(text.lines().filter_map(|line| serde_json::from_str::<Json>(line).ok()));
                Ok(self.lines.pop_front())
            }
            Ok(tungstenite::Message::Close(_)) => Err("closed".into()),
            Ok(_) => Ok(None),
            Err(error) if rpc::would_block(&error) => Ok(None),
            Err(error) => Err(error.to_string()),
        }
    }

    /// The next frame that is no call's answer (a watch's item, its end),
    /// waiting at most `within`.
    pub fn next(&mut self, within: Duration) -> Result<Option<Json>, String> {
        if let Some(frame) = self.kept.pop_front() {
            return Ok(Some(frame));
        }
        self.read(within)
    }

    /// A call and its answer: its `ok`, or its `err`; "timed out" past
    /// `within`. Other frames that come meanwhile wait for [`Conn::next`].
    pub fn call(&mut self, method: &str, params: Json, within: Duration) -> Result<Json, String> {
        let id = self.send(method, params)?;
        let until = Instant::now() + within;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(format!("{method} timed out"));
            }
            let Some(frame) = self.read(left.min(Duration::from_millis(250)))? else {
                continue;
            };
            if frame["id"].as_u64() != Some(id) {
                // (A stream still pouring while a call waits: only its
                // latest frames are worth keeping.)
                if self.kept.len() >= KEPT {
                    self.kept.pop_front();
                }
                self.kept.push_back(frame);
                continue;
            }
            if let Some(error) = frame["err"].as_str() {
                return Err(error.to_string());
            }
            return Ok(frame["ok"].clone());
        }
    }
}

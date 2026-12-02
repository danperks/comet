//! The edge's `/cursor-cloud/{org}/…` routes, scripted: JSON answers and SSE
//! streams, and a record of every request the client made.
//!
//! Rules match on method and the path after the org (`agents/k1/a1/send`).
//! A rule with several replies answers them in turn and repeats the last, so
//! a poll sees the turn move from running to idle.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Clone, Debug)]
pub enum Reply {
    /// A JSON body with this status.
    Json(u16, Value),
    /// An SSE stream of these frames (each an object with a `type`, and
    /// optionally a `cursor`), then the connection closes.
    Sse(Vec<Value>),
    /// The same, but the connection stays open until the client hangs up
    /// (a run that is still going).
    SseHold(Vec<Value>),
}

#[derive(Clone, Debug)]
pub struct Recorded {
    pub method: String,
    /// After `/cursor-cloud/{org}/`.
    pub path: String,
    pub query: String,
    pub body: Value,
    pub authorization: Option<String>,
}

struct Rule {
    method: String,
    path: String,
    replies: VecDeque<Reply>,
}

#[derive(Default)]
struct Script {
    rules: Vec<Rule>,
    requests: Vec<Recorded>,
}

#[derive(Clone, Default)]
pub struct CursorMock {
    script: Arc<Mutex<Script>>,
}

impl CursorMock {
    pub fn on(&self, method: &str, path: &str, reply: Reply) {
        self.on_seq(method, path, vec![reply]);
    }

    pub fn on_seq(&self, method: &str, path: &str, replies: Vec<Reply>) {
        self.script.lock().unwrap().rules.push(Rule {
            method: method.to_owned(),
            path: path.to_owned(),
            replies: replies.into(),
        });
    }

    pub fn requests(&self) -> Vec<Recorded> {
        self.script.lock().unwrap().requests.clone()
    }

    /// Requests to `path` with `method`, in order.
    pub fn calls(&self, method: &str, path: &str) -> Vec<Recorded> {
        self.requests()
            .into_iter()
            .filter(|r| r.method == method && r.path == path)
            .collect()
    }

    fn answer(&self, request: Recorded) -> Reply {
        let mut script = self.script.lock().unwrap();
        let reply = script
            .rules
            .iter_mut()
            .find(|r| r.method == request.method && r.path == request.path)
            .map(|rule| {
                if rule.replies.len() > 1 {
                    rule.replies.pop_front().unwrap()
                } else {
                    rule.replies.front().cloned().unwrap()
                }
            });
        script.requests.push(request);
        reply.unwrap_or_else(|| {
            Reply::Json(
                404,
                serde_json::json!({ "error": "not_found", "message": "No such Cursor route." }),
            )
        })
    }

    /// Read one request off `stream` and answer it. The connection closes after.
    pub async fn serve(&self, mut stream: tokio::net::TcpStream) {
        let mut request = Vec::new();
        let mut buf = [0u8; 4096];
        let (head_end, length) = loop {
            let Ok(n) = stream.read(&mut buf).await else { return };
            if n == 0 {
                return;
            }
            request.extend_from_slice(&buf[..n]);
            let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") else {
                continue;
            };
            let head = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
            let length = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:")?.trim().parse::<usize>().ok())
                .unwrap_or(0);
            break (end + 4, length);
        };
        while request.len() < head_end + length {
            let Ok(n) = stream.read(&mut buf).await else { return };
            if n == 0 {
                return;
            }
            request.extend_from_slice(&buf[..n]);
        }
        let head = String::from_utf8_lossy(&request[..head_end]).into_owned();
        let mut lines = head.lines();
        let first = lines.next().unwrap_or_default();
        let mut parts = first.split_whitespace();
        let method = parts.next().unwrap_or_default().to_owned();
        let target = parts.next().unwrap_or_default();
        let authorization = lines.find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case("authorization")
                .then(|| value.trim().to_owned())
        });
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        // /cursor-cloud/{org}/{rest…}
        let rest = path
            .trim_start_matches('/')
            .splitn(3, '/')
            .nth(2)
            .unwrap_or_default()
            .to_owned();
        let body = serde_json::from_slice(&request[head_end..head_end + length]).unwrap_or(Value::Null);
        let reply = self.answer(Recorded {
            method,
            path: rest,
            query: query.to_owned(),
            body,
            authorization,
        });
        let hold = matches!(reply, Reply::SseHold(_));
        match reply {
            Reply::Json(status, body) => {
                let body = body.to_string();
                let response = format!(
                    "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            }
            Reply::Sse(frames) | Reply::SseHold(frames) => {
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
                    )
                    .await;
                for frame in frames {
                    let kind = frame["type"].as_str().unwrap_or("message");
                    let id = frame["cursor"]
                        .as_str()
                        .map(|c| format!("id: {c}\n"))
                        .unwrap_or_default();
                    let event = format!("{id}event: {kind}\ndata: {frame}\n\n");
                    if stream.write_all(event.as_bytes()).await.is_err() {
                        return;
                    }
                    let _ = stream.flush().await;
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
                if hold {
                    // Until the client hangs up.
                    while matches!(stream.read(&mut buf).await, Ok(n) if n > 0) {}
                }
            }
        }
        let _ = stream.shutdown().await;
    }
}

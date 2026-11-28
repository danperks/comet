//! A signed, long-lived body for the hands: watches a file for a batch of
//! actions, performs it, and writes back what happened.
//!
//! This exists because macOS grants screen and input access to an application,
//! not to whoever is holding the SSH session. Driving the desktop from off the
//! machine means posting work to something already living inside the logged-in
//! session, and this is that something.
//!
//! Post a batch by writing [`ComputerActionRequest`] JSON to `/tmp/cu-cmd.json`.
//! The reply lands in `/tmp/cu-out.json` and the closing screenshot in
//! `/tmp/cu-shot.png`. The request file is consumed, so the next write is the
//! next batch.

use std::path::Path;
use std::time::{Duration, Instant};
use zeron_proto::computer_use::{ComputerActionRequest, ComputerRegion};

const INBOX: &str = "/tmp/cu-cmd.json";
const OUTBOX: &str = "/tmp/cu-out.json";
const SHOT: &str = "/tmp/cu-shot.png";
const HEARTBEAT: &str = "/tmp/cu-alive";

/// How long to sit there with nothing to do before giving the session back.
/// Long enough to be useful, short enough that a forgotten instance dies.
const IDLE_LIMIT: Duration = Duration::from_secs(60 * 60 * 4);

#[tokio::main]
async fn main() {
    let computer = zeron_engine::computer_use::ComputerUse::new();
    if let Some(blocked) = computer.permissions().blocking_message() {
        let _ = zeron_capture::provoke_permission_entry();
        if let Some(still) = computer.permissions().blocking_message() {
            reply(&serde_json::json!({ "ok": false, "error": still }));
            println!("cannot start: {blocked}");
            return;
        }
    }

    println!("watching {INBOX}");
    let mut last_work = Instant::now();

    loop {
        if last_work.elapsed() > IDLE_LIMIT {
            println!("idle for too long, standing down");
            return;
        }
        let _ = std::fs::write(HEARTBEAT, format!("{}", std::process::id()));

        let Ok(raw) = std::fs::read_to_string(INBOX) else {
            tokio::time::sleep(Duration::from_millis(200)).await;
            continue;
        };
        // Take the work off the queue before doing it, so a batch that wedges
        // the process is not retried forever on the next poll.
        let _ = std::fs::remove_file(INBOX);
        last_work = Instant::now();

        reply(&serde_json::json!({ "ok": false, "error": "still running" }));
        let outcome = run(&computer, &raw).await;
        reply(&outcome);
        println!("handled a batch");
    }
}

/// Runs one posted batch, turning every failure into something the caller can
/// read rather than a process that quietly dies.
async fn run(
    computer: &std::sync::Arc<zeron_engine::computer_use::ComputerUse>,
    raw: &str,
) -> serde_json::Value {
    let value: serde_json::Value = match serde_json::from_str(raw) {
        Ok(value) => value,
        Err(error) => return serde_json::json!({ "ok": false, "error": error.to_string() }),
    };

    // A bare screenshot is the most common ask, so let it be said the short way.
    if value.get("actions").is_none() {
        let display = value
            .get("displayId")
            .and_then(serde_json::Value::as_u64)
            .and_then(|id| u32::try_from(id).ok());
        let region = match value.get("region") {
            None => None,
            Some(raw) => match serde_json::from_value::<ComputerRegion>(raw.clone()) {
                Ok(region) => match region.validate() {
                    Ok(()) => Some(region),
                    Err(error) => return serde_json::json!({ "ok": false, "error": error }),
                },
                Err(error) => {
                    return serde_json::json!({ "ok": false, "error": error.to_string() });
                }
            },
        };
        return match computer.capture(display, region).await {
            Ok(shot) => {
                keep(&shot.path);
                serde_json::json!({ "ok": true, "shot": strip(&shot) })
            }
            Err(error) => serde_json::json!({ "ok": false, "error": error }),
        };
    }

    let request = match ComputerActionRequest::from_arguments(&value) {
        Ok(request) => request,
        Err(error) => return serde_json::json!({ "ok": false, "error": error }),
    };

    match computer.run(&request, None).await {
        Ok(outcome) => {
            if let Some(shot) = outcome.shot.as_ref() {
                keep(&shot.path);
            }
            serde_json::json!({
                "ok": true,
                "performed": outcome.performed,
                "warning": outcome.warning,
                "shot": outcome.shot.as_ref().map(strip),
            })
        }
        Err(error) => serde_json::json!({ "ok": false, "error": error }),
    }
}

/// Drops the base64 payload: the picture is already on disk, and a megabyte of
/// it in the reply file helps nobody reading over a terminal.
fn strip(shot: &zeron_proto::computer_use::ComputerShot) -> serde_json::Value {
    serde_json::json!({
        "displayId": shot.display_id,
        "width": shot.width,
        "height": shot.height,
        "region": shot.region,
        "cursorX": shot.cursor_x,
        "cursorY": shot.cursor_y,
        "frontApp": shot.front_app,
        "path": SHOT,
    })
}

fn keep(from: &str) {
    if let Err(error) = std::fs::copy(from, Path::new(SHOT)) {
        println!("could not park the screenshot: {error}");
    }
}

fn reply(value: &serde_json::Value) {
    if let Ok(text) = serde_json::to_string_pretty(value) {
        let _ = std::fs::write(OUTBOX, text);
    }
}

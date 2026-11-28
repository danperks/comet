//! The live test: drives TextEdit and proves the keystrokes landed.
//!
//! Screenshots alone cannot settle whether typing worked — a picture of text
//! is only as trustworthy as whoever reads it. So this types a nonce, selects
//! it with `cmd+a`, copies it with `cmd+c`, and reads the clipboard back. If
//! the clipboard holds the nonce, then the click focused the right window, the
//! keystrokes arrived, and the chords were parsed correctly.
//!
//! It cleans up after itself: the document is closed without saving.

use std::process::Command;
use zeron_proto::computer_use::{ComputerAction, ComputerActionRequest, ComputerShot};

const SCRATCH: &str = "TextEdit";

/// Parks a screenshot somewhere a person can go and look at it. Driving a
/// desktop blind is guesswork; the pictures are the evidence.
fn keep(shot: Option<&ComputerShot>, to: &str) {
    if let Some(shot) = shot {
        match std::fs::copy(&shot.path, to) {
            Ok(_) => println!("  saved {to}"),
            Err(error) => println!("  could not save {to}: {error}"),
        }
    }
}

#[tokio::main]
async fn main() {
    let computer = zeron_engine::computer_use::ComputerUse::new();
    if let Some(blocked) = computer.permissions().blocking_message() {
        // Ask, rather than only complaining: the request is what puts this
        // binary in the System Settings lists, so someone at the machine has
        // something to switch on.
        println!("asking for what is missing: {blocked}");
        let screen = zeron_capture::request_screen_capture_permission();
        let accessibility = zeron_computer::request_accessibility_permission();
        println!("after asking: screen {screen:?}, accessibility {accessibility:?}");
        // Reaching for the screen and being refused is what puts this app in
        // the Screen Recording list. Asking without reaching does not.
        match zeron_capture::provoke_permission_entry() {
            Ok(displays) => println!("the window server answered with {displays} displays"),
            Err(error) => println!("the window server refused, which registers us: {error}"),
        }

        if let Some(still_blocked) = computer.permissions().blocking_message() {
            println!("FAIL cannot run: {still_blocked}");
            println!(
                "Approve 'computer_live' in System Settings › Privacy & Security, in both Screen & \
                 System Audio Recording and Accessibility, then run this again."
            );
            return;
        }
    }

    let nonce = format!(
        "zeron computer use {}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs())
    );

    let run = |actions: Vec<ComputerAction>, settle: Option<u64>| {
        let computer = computer.clone();
        async move {
            computer
                .run(
                    &ComputerActionRequest {
                        display_id: None,
                        settle_ms: settle,
                        actions,
                    },
                    None,
                )
                .await
        }
    };

    // Anything modal in front will eat the keystrokes, so clear it first.
    let _ = run(
        vec![
            ComputerAction::Key {
                key: "escape".to_owned(),
                count: 1,
            },
            ComputerAction::Wait { ms: 400 },
        ],
        Some(300),
    )
    .await;

    // Put an empty document on screen and let it come up.
    match run(
        vec![
            ComputerAction::Launch {
                app: SCRATCH.to_owned(),
            },
            ComputerAction::Wait { ms: 2500 },
        ],
        Some(600),
    )
    .await
    {
        Ok(outcome) => {
            println!("launch: {}", outcome.performed.join(", "));
            keep(outcome.shot.as_ref(), "/tmp/culive-launched.png");
        }
        Err(error) => {
            println!("FAIL launch: {error}");
            return;
        }
    }

    // A new document needs asking for on a second run, when TextEdit comes
    // back with only its open panel.
    let _ = run(
        vec![
            ComputerAction::Key {
                key: "cmd+n".to_owned(),
                count: 1,
            },
            ComputerAction::Wait { ms: 1200 },
        ],
        Some(400),
    )
    .await;

    let apps = match computer.apps(None).await {
        Ok(apps) => apps,
        Err(error) => {
            println!("FAIL apps: {error}");
            return;
        }
    };
    let Some(window) = apps
        .iter()
        .filter(|app| app.name == SCRATCH)
        .flat_map(|app| app.windows.iter())
        .max_by(|a, b| (a.width * a.height).total_cmp(&(b.width * b.height)))
    else {
        println!("FAIL {SCRATCH} has no window on this display");
        for app in &apps {
            println!("  saw {} with {} windows", app.name, app.windows.len());
        }
        return;
    };

    // Below the title bar, so the click lands in the text area rather than
    // dragging the window.
    let x = window.x + window.width / 2.0;
    let y = window.y + window.height / 2.0;
    println!(
        "{SCRATCH} window at {:.0},{:.0} {:.0}x{:.0}; clicking {x:.0},{y:.0}",
        window.x, window.y, window.width, window.height
    );

    match run(
        vec![
            ComputerAction::Click {
                x,
                y,
                button: "left".to_owned(),
                count: 1,
                modifiers: vec![],
            },
            ComputerAction::Wait { ms: 400 },
            ComputerAction::Type {
                text: nonce.clone(),
            },
            ComputerAction::Wait { ms: 500 },
            // Select all, copy: the clipboard is the ground truth.
            ComputerAction::Key {
                key: "cmd+a".to_owned(),
                count: 1,
            },
            ComputerAction::Key {
                key: "cmd+c".to_owned(),
                count: 1,
            },
            ComputerAction::Wait { ms: 500 },
        ],
        Some(400),
    )
    .await
    {
        Ok(outcome) => {
            println!("typed: {}", outcome.performed.join(", "));
            keep(outcome.shot.as_ref(), "/tmp/culive-typed.png");
        }
        Err(error) => {
            println!("FAIL typing: {error}");
            return;
        }
    }

    let clipboard = Command::new("/usr/bin/pbpaste")
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .unwrap_or_default();

    let verdict = if clipboard == nonce {
        "PASS click, type, and chords all landed"
    } else {
        "FAIL what came back is not what was typed"
    };
    println!("wanted: {nonce:?}");
    println!("got:    {clipboard:?}");
    println!("{verdict}");

    // Close the scratch document without saving. Cmd+Delete is "Don't Save"
    // in the sheet that cmd+w raises on a dirty document.
    let _ = run(
        vec![
            ComputerAction::Key {
                key: "cmd+w".to_owned(),
                count: 1,
            },
            ComputerAction::Wait { ms: 900 },
            ComputerAction::Key {
                key: "cmd+delete".to_owned(),
                count: 1,
            },
            ComputerAction::Wait { ms: 700 },
        ],
        Some(500),
    )
    .await;

    match computer.apps(None).await {
        Ok(after) => {
            let left = after
                .iter()
                .filter(|app| app.name == SCRATCH)
                .flat_map(|app| app.windows.iter())
                .count();
            println!("cleanup: {left} {SCRATCH} windows left open");
        }
        Err(error) => println!("cleanup check failed: {error}"),
    }
}

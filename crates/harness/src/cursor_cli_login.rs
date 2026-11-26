//! The `cursor-agent` CLI's own login, driven so another device can finish
//! it: `login` runs here without a browser and hands back the cursor.com link
//! it prints; whoever asked opens that link, and the CLI (still running here)
//! picks the sign-in up. Separate from the Cursor SDK's login.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

/// How long `login` gets to print its link.
const LINK_TIMEOUT: Duration = Duration::from_secs(20);
/// How long an unfinished login keeps polling before it is dropped.
const LOGIN_LIFETIME: Duration = Duration::from_secs(10 * 60);

/// The login waiting on a browser. Replaced (and killed) by the next start.
static PENDING: Mutex<Option<(u64, Child)>> = Mutex::new(None);
static STARTS: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CliLoginStatus {
    pub installed: bool,
    pub signed_in: bool,
    pub email: Option<String>,
    /// A started login is still waiting for its link to be opened.
    pub pending: bool,
}

pub fn binary() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("CURSOR_EXECUTABLE").map(PathBuf::from)
        && path.is_file()
    {
        return Some(path);
    }
    crate::executable::find_on_paths("cursor-agent", crate::acp::cursor_agent::install_paths())
}

fn command(binary: &PathBuf) -> Command {
    let mut cmd = Command::new(binary);
    cmd.current_dir(crate::executable::home_or_current_dir())
        .stdin(Stdio::null())
        .kill_on_drop(true);
    cmd
}

fn login_pending() -> bool {
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, child)) = pending.as_mut()
        && !matches!(child.try_wait(), Ok(None))
    {
        *pending = None;
    }
    pending.is_some()
}

pub async fn status() -> CliLoginStatus {
    let Some(binary) = binary() else {
        return CliLoginStatus::default();
    };
    let output = command(&binary)
        .args(["status", "--format", "json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output();
    let (signed_in, email) = tokio::time::timeout(Duration::from_secs(15), output)
        .await
        .ok()
        .and_then(Result::ok)
        .map_or((false, None), |out| parse_status(&out.stdout));
    // A login under way is left running: it is reaped once it exits
    // (`login_pending`), and dropping it here would kill it (`kill_on_drop`).
    let pending = login_pending();
    CliLoginStatus {
        installed: true,
        signed_in,
        email,
        pending,
    }
}

/// `status --format json`'s answer: signed in, and as whom. A stale token
/// still says `isAuthenticated` but has no `userInfo` ("Logged in (unable to
/// fetch user details)"), and runs are refused: that is signed out.
fn parse_status(stdout: &[u8]) -> (bool, Option<String>) {
    use serde_json::Value;
    let Ok(v) = serde_json::from_slice::<Value>(stdout) else {
        return (false, None);
    };
    let is_authenticated = v.get("isAuthenticated").and_then(Value::as_bool) == Some(true);
    let has_user_info = v.get("userInfo").is_some_and(Value::is_object);
    let email = v
        .pointer("/userInfo/email")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    (is_authenticated && has_user_info, email)
}

/// Give up the login under way, if any (killing `cursor-agent login`).
pub fn cancel_login() {
    *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// The sign-in link in one line of `login`'s output.
fn link_in(line: &str) -> Option<&str> {
    let start = line.find("https://")?;
    let link = line[start..].split_whitespace().next()?;
    link.contains("cursor.com/").then_some(link)
}

/// Start `cursor-agent login` and return the link to open. The login keeps
/// running here until the link is opened and finished, or it expires.
pub async fn start_login() -> Result<String, String> {
    let binary = binary().ok_or("cursor-agent is not installed on this device")?;
    let mut child = command(&binary)
        .arg("login")
        .env("NO_OPEN_BROWSER", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Could not start cursor-agent login: {e}"))?;
    let stdout = child.stdout.take().ok_or("cursor-agent login has no output")?;
    let mut lines = BufReader::new(stdout).lines();
    let mut seen = Vec::new();
    let link = tokio::time::timeout(LINK_TIMEOUT, async {
        while let Ok(Some(line)) = lines.next_line().await {
            if let Some(link) = link_in(&line) {
                return Some(link.to_owned());
            }
            seen.push(line);
        }
        None
    })
    .await
    .ok()
    .flatten();
    let Some(link) = link else {
        let said = seen.join(" ").trim().to_owned();
        return Err(if said.is_empty() {
            "cursor-agent login did not print a sign-in link".into()
        } else {
            format!("cursor-agent login did not print a sign-in link: {said}")
        });
    };
    // Keep draining so the CLI never blocks on a full pipe while it polls.
    tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
    let start = STARTS.fetch_add(1, Ordering::Relaxed);
    *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some((start, child));
    tokio::spawn(async move {
        tokio::time::sleep(LOGIN_LIFETIME).await;
        let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
        if pending.as_ref().is_some_and(|(id, _)| *id == start) {
            *pending = None;
        }
    });
    Ok(link)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_link_in_the_login_prompt() {
        let line = "Open a browser and navigate to this link: \
            https://cursor.com/loginDeepControl?challenge=abc&uuid=u&mode=login&redirectTarget=cli";
        assert_eq!(
            link_in(line),
            Some(
                "https://cursor.com/loginDeepControl?challenge=abc&uuid=u&mode=login&redirectTarget=cli"
            )
        );
        assert_eq!(link_in("Waiting for browser authentication..."), None);
        assert_eq!(link_in("see https://example.com/x"), None);
    }

    #[test]
    fn signed_in_needs_the_account_not_just_a_token() {
        let signed_in = br#"{"isAuthenticated": true, "userInfo": {"email": "dan@example.com"}}"#;
        assert_eq!(
            parse_status(signed_in),
            (true, Some("dan@example.com".into()))
        );
        let stale =
            br#"{"isAuthenticated": true, "message": "Logged in (unable to fetch user details)"}"#;
        assert_eq!(parse_status(stale), (false, None));
        assert_eq!(
            parse_status(br#"{"isAuthenticated": false}"#),
            (false, None)
        );
        assert_eq!(parse_status(b"not json"), (false, None));
    }
}

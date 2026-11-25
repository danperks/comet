//! Hourly: remove the Cursor ACP sessions that never had a turn and are over
//! a day old ([`zeron_harness::acp::cursor_sessions`] says what those are and
//! why they matter). Zeron's own probes remove theirs as they finish; this
//! catches the ones a probe could not name (it timed out before
//! `session/new` answered) and those earlier builds left.

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use zeron_harness::acp::cursor_sessions;

/// The first pass waits out the boot rush.
const FIRST_PASS: Duration = Duration::from_secs(10 * 60);
const EVERY: Duration = Duration::from_secs(60 * 60);
const MIN_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// Start the hourly pass, once per process.
pub(crate) fn start() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        tokio::spawn(async {
            tokio::time::sleep(FIRST_PASS).await;
            loop {
                if let Some(root) = cursor_sessions::root() {
                    pass(root, MIN_AGE).await;
                }
                tokio::time::sleep(EVERY).await;
            }
        });
    });
}

/// One pass over `root`, off the async threads, and how many it removed.
async fn pass(root: PathBuf, min_age: Duration) -> usize {
    let swept = tokio::task::spawn_blocking(move || {
        // No Cursor sessions on this device: nothing to do, nothing to say.
        root.is_dir()
            .then(|| cursor_sessions::sweep(&root, min_age, SystemTime::now()))
    })
    .await;
    match swept {
        Ok(Some(Ok(removed))) => {
            if removed > 0 {
                tracing::info!(removed, "Removed Cursor ACP sessions that never had a turn");
            } else {
                tracing::debug!("No Cursor ACP sessions to remove");
            }
            removed
        }
        Ok(Some(Err(error))) => {
            tracing::warn!(%error, "Could not sweep Cursor's ACP sessions");
            0
        }
        Ok(None) => 0,
        Err(error) => {
            tracing::warn!(%error, "The sweep of Cursor's ACP sessions did not finish");
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_pass_removes_only_sessions_that_never_had_a_turn() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("acp-sessions");
        assert_eq!(pass(root.clone(), Duration::ZERO).await, 0, "no root yet");

        let session = |id: &str, files: &[&str]| {
            let session = root.join(id);
            std::fs::create_dir_all(&session).unwrap();
            for file in files {
                std::fs::write(session.join(file), "{}").unwrap();
            }
            session
        };
        let probes = [
            session("probe-1", &["meta.json"]),
            session("probe-2", &["meta.json"]),
        ];
        let used = session("used", &["meta.json", "store.db"]);

        assert_eq!(pass(root.clone(), MIN_AGE).await, 0, "none is a day old");
        assert!(probes.iter().all(|probe| probe.is_dir()));

        assert_eq!(pass(root.clone(), Duration::ZERO).await, 2);
        assert!(probes.iter().all(|probe| !probe.exists()));
        assert!(used.join("meta.json").is_file() && used.join("store.db").is_file());
    }
}

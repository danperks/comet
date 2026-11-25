//! Sessions `cursor-agent acp` keeps on disk that never had a turn.
//!
//! Each session is a directory, `<config>/acp-sessions/<id>/`: `session/new`
//! writes its `meta.json`, and the first prompt adds `store.db`. A discovery
//! probe opens a session to read what it advertises and never prompts it, so
//! its directory stays `meta.json` alone for good. `session/load` refuses
//! such a session as not found (it looks for `store.db`), so removing one
//! loses nothing. They are worth removing because Cursor's sandbox launcher
//! scans `~/.cursor` before every MCP server it starts: with tens of
//! thousands of them a launch took a minute and ACP handshakes timed out.

use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

const META: &str = "meta.json";

/// Where `cursor-agent` keeps its ACP sessions, resolved as it resolves it:
/// `CURSOR_CONFIG_DIR`, else `$XDG_CONFIG_HOME/cursor`, else `~/.cursor`.
pub fn root() -> Option<PathBuf> {
    let set = |key: &str| {
        std::env::var_os(key)
            .filter(|value| !value.to_string_lossy().trim().is_empty())
            .map(PathBuf::from)
    };
    let config = set("CURSOR_CONFIG_DIR")
        .or_else(|| set("XDG_CONFIG_HOME").map(|config| config.join("cursor")))
        .or_else(|| crate::executable::home_dir().map(|home| home.join(".cursor")))?;
    Some(config.join("acp-sessions"))
}

/// Whether `dir` is a session that never had a turn: it holds `meta.json`
/// and nothing else.
pub fn never_prompted(dir: &Path) -> bool {
    let Ok(mut entries) = std::fs::read_dir(dir) else {
        return false;
    };
    let (Some(Ok(only)), None) = (entries.next(), entries.next()) else {
        return false;
    };
    only.file_name() == META && only.file_type().is_ok_and(|kind| kind.is_file())
}

/// Remove `dir` when it never had a turn; any other directory is left as it
/// is. Only `meta.json` and the then-empty directory are removed, so a
/// session that gets its first write meanwhile keeps everything, `meta.json`
/// included.
fn remove_never_prompted(dir: &Path) -> bool {
    if !never_prompted(dir) {
        return false;
    }
    let meta = dir.join(META);
    let Ok(saved) = std::fs::read(&meta) else {
        return false;
    };
    if std::fs::remove_file(&meta).is_err() {
        return false;
    }
    if std::fs::remove_dir(dir).is_ok() {
        return true;
    }
    if let Err(error) = std::fs::write(&meta, saved) {
        tracing::warn!(dir = %dir.display(), %error, "Could not put back a Cursor session's meta.json");
    }
    false
}

/// Remove the session a probe opened as `id`, unless it had a turn after
/// all. An id that is not a single directory name is refused.
pub(crate) fn discard_probe(root: &Path, id: &str) -> bool {
    let mut parts = Path::new(id).components();
    let (Some(Component::Normal(_)), None) = (parts.next(), parts.next()) else {
        return false;
    };
    remove_never_prompted(&root.join(id))
}

/// Remove the sessions under `root` that never had a turn and whose
/// `meta.json` was written at least `min_age` before `now`, and say how
/// many. One directory listing per session and nothing deeper; a session
/// with anything besides `meta.json` is not touched, nor is a symlink.
pub fn sweep(root: &Path, min_age: Duration, now: SystemTime) -> std::io::Result<usize> {
    let mut removed = 0;
    for entry in std::fs::read_dir(root)? {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let dir = entry.path();
        if !never_prompted(&dir) {
            continue;
        }
        let old_enough = std::fs::metadata(dir.join(META))
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|written| now.duration_since(written).ok())
            .is_some_and(|age| age >= min_age);
        if old_enough && remove_never_prompted(&dir) {
            removed += 1;
        }
    }
    Ok(removed)
}

/// The session a discovery probe opens, removed when the probe is over,
/// however it ends: the catalog's own deadline can drop a probe mid-flight.
/// Declare it before the agent's child, so it goes after the child has.
pub(crate) struct ProbeSession {
    root: Option<PathBuf>,
    id: std::sync::Mutex<Option<String>>,
}

impl ProbeSession {
    /// A probe that leaves its session where it is (`root` is `None`: every
    /// agent but Cursor).
    pub(crate) fn new(root: Option<PathBuf>) -> Self {
        Self {
            root,
            id: std::sync::Mutex::new(None),
        }
    }

    /// Note the session a `session/new` answer names.
    pub(crate) fn opened(&self, response: &serde_json::Value) {
        if let Some(id) = response.get("sessionId").and_then(|id| id.as_str()) {
            *self.id.lock().unwrap_or_else(|e| e.into_inner()) = Some(id.to_owned());
        }
    }
}

impl Drop for ProbeSession {
    fn drop(&mut self) {
        let id = self.id.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let (Some(root), Some(id)) = (&self.root, id) {
            discard_probe(root, &id);
        }
    }
}

/// A stand-in for `cursor-agent acp` that keeps sessions the way the real
/// one does.
#[cfg(all(test, unix))]
pub(crate) mod fixture {
    use std::path::{Path, PathBuf};

    /// The agent, in `dir`: each start adds a line to `dir/starts`, and each
    /// `session/new` makes `dir/acp-sessions/<id>/meta.json` (with a
    /// `store.db` beside it when `dir/turn` exists).
    pub(crate) fn agent(dir: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("cursor-agent");
        std::fs::write(
            &path,
            r#"#!/usr/bin/python3
import json, pathlib, sys, uuid
root = pathlib.Path(__file__).parent
if '--version' in sys.argv:
    print('2026.11.14-fixture')
    sys.exit(0)
with (root / 'starts').open('a') as starts: starts.write('start\n')
for line in sys.stdin:
    request = json.loads(line)
    if 'id' not in request or 'method' not in request: continue
    result = {}
    if request['method'] == 'session/new':
        session = str(uuid.uuid4())
        home = root / 'acp-sessions' / session
        home.mkdir(parents=True)
        (home / 'meta.json').write_text(json.dumps({'schemaVersion': 1, 'cwd': request['params']['cwd']}))
        if (root / 'turn').exists(): (home / 'store.db').write_text('turn')
        result = {'sessionId': session, 'models': {'availableModels': [{'modelId': 'composer-2.5[fast=true]', 'name': 'Composer 2.5'}]}}
    print(json.dumps({'jsonrpc': '2.0', 'id': request['id'], 'result': result}), flush=True)
    if request['method'] == 'session/new':
        update = {'sessionUpdate': 'available_commands_update', 'availableCommands': [{'name': 'review', 'description': 'Review the changes'}]}
        print(json.dumps({'jsonrpc': '2.0', 'method': 'session/update', 'params': {'sessionId': result['sessionId'], 'update': update}}), flush=True)
"#,
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    pub(crate) fn starts(dir: &Path) -> usize {
        std::fs::read_to_string(dir.join("starts"))
            .map(|starts| starts.lines().count())
            .unwrap_or(0)
    }

    pub(crate) fn sessions(dir: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir.join("acp-sessions"))
            .map(|entries| entries.map(|entry| entry.unwrap().path()).collect())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: Duration = Duration::from_secs(24 * 60 * 60);

    fn session(root: &Path, id: &str, files: &[&str]) -> PathBuf {
        let dir = root.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        for file in files {
            std::fs::write(dir.join(file), r#"{"schemaVersion":1,"cwd":"/tmp"}"#).unwrap();
        }
        dir
    }

    /// What a pass sees `age` after the sessions under `root` were written.
    fn sweep_after(root: &Path, age: Duration) -> usize {
        sweep(root, DAY, SystemTime::now() + age).unwrap()
    }

    #[test]
    fn only_a_lone_meta_json_is_a_session_that_never_had_a_turn() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        assert!(never_prompted(&session(root, "probe", &[META])));
        assert!(!never_prompted(&session(root, "used", &[META, "store.db"])));
        assert!(!never_prompted(&session(root, "other", &["store.db"])));
        assert!(!never_prompted(&session(root, "empty", &[])));
        assert!(!never_prompted(&root.join("missing")));
        // A directory by that name is not the file `session/new` writes.
        let nested = session(root, "nested", &[]);
        std::fs::create_dir(nested.join(META)).unwrap();
        assert!(!never_prompted(&nested));
        // A subdirectory beside it is content too.
        let with_dir = session(root, "with-dir", &[META]);
        std::fs::create_dir(with_dir.join("blobs")).unwrap();
        assert!(!never_prompted(&with_dir));
    }

    #[test]
    fn a_sweep_removes_old_untouched_sessions_and_nothing_else() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let probe = session(root, "probe", &[META]);
        let used = session(root, "used", &[META, "store.db"]);
        let empty = session(root, "empty", &[]);
        std::fs::write(root.join("notes.txt"), "not a session").unwrap();

        assert_eq!(sweep_after(root, DAY - Duration::from_secs(60)), 0);
        assert!(probe.is_dir(), "a session under a day old is kept");

        assert_eq!(sweep_after(root, DAY + Duration::from_secs(60)), 1);
        assert!(!probe.exists());
        assert!(used.join(META).is_file() && used.join("store.db").is_file());
        assert!(empty.is_dir());
        assert!(root.join("notes.txt").is_file());
        assert_eq!(sweep_after(root, DAY + Duration::from_secs(60)), 0);
    }

    #[test]
    fn a_sweep_of_a_missing_root_is_an_error_not_a_panic() {
        let root = tempfile::tempdir().unwrap();
        assert!(sweep(&root.path().join("acp-sessions"), DAY, SystemTime::now()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_sweep_leaves_symlinks_alone() {
        let root = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let target = session(elsewhere.path(), "probe", &[META]);
        std::os::unix::fs::symlink(&target, root.path().join("link")).unwrap();
        assert_eq!(sweep_after(root.path(), DAY * 2), 0);
        assert!(target.join(META).is_file());
    }

    #[test]
    fn a_probe_discards_only_its_own_untouched_session() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().join("acp-sessions");
        let probe = session(&root, "probe", &[META]);
        let other = session(&root, "other", &[META]);
        let used = session(&root, "used", &[META, "store.db"]);
        let outside = session(root.parent().unwrap(), "outside", &[META]);

        assert!(discard_probe(&root, "probe"));
        assert!(!probe.exists());
        assert!(other.is_dir(), "not the probe's session");
        assert!(!discard_probe(&root, "used"));
        assert!(used.join("store.db").is_file());
        for id in ["../outside", "", ".", "..", "a/b"] {
            assert!(!discard_probe(&root, id), "{id:?}");
        }
        assert!(outside.join(META).is_file());
        assert!(!discard_probe(&root, "missing"));
    }

    #[test]
    fn a_probe_session_goes_when_the_probe_does() {
        let root = tempfile::tempdir().unwrap();
        let probe = session(root.path(), "probe", &[META]);
        let kept = session(root.path(), "kept", &[META]);
        {
            let opened = ProbeSession::new(Some(root.path().to_owned()));
            opened.opened(&serde_json::json!({ "sessionId": "probe" }));
            assert!(probe.is_dir(), "not while the probe runs");
        }
        assert!(!probe.exists());
        {
            // Another agent's probe: its session is its own business.
            let opened = ProbeSession::new(None);
            opened.opened(&serde_json::json!({ "sessionId": "kept" }));
        }
        assert!(kept.is_dir());
    }
}

//! The desktop's answer to a computer-use request when the window and the
//! engine run in different processes (a viewport attached to a daemon).
//!
//! The IPC socket is no use for this: the agent's own shell can dial it. This
//! is a separate Unix socket at `{data_dir}/computer-use.sock` that answers
//! only a peer that is the app itself: the same user, this bundle's
//! executable, and not a descendant of the engine. Every agent, harness and
//! `zeron mcp` process is started (directly or not) by the engine, so none of
//! them qualifies; a window the user opened does.
//!
//! One request per connection: a JSON line `{"op", "chatId", "requestId"}`,
//! answered with `{"ok": bool}`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const SOCKET: &str = "computer-use.sock";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Op {
    Approve,
    Deny,
    Revoke,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Request {
    op: Op,
    chat_id: String,
    #[serde(default)]
    request_id: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct Reply {
    ok: bool,
}

pub fn socket_path(data_dir: &Path) -> PathBuf {
    data_dir.join(SOCKET)
}

fn apply(request: &Request) -> bool {
    match request.op {
        Op::Approve => super::approve_from_desktop(&request.chat_id, &request.request_id),
        Op::Deny => super::deny_from_desktop(&request.chat_id, &request.request_id),
        Op::Revoke => super::revoke_from_desktop(&request.chat_id),
    }
}

/// Answer the desktop on `{data_dir}/computer-use.sock` for the life of the
/// process. A no-op outside a tokio runtime or off unix.
pub fn serve(data_dir: &Path) {
    #[cfg(unix)]
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        let path = socket_path(data_dir);
        runtime.spawn(async move {
            if let Err(err) = unix::serve(&path).await {
                tracing::warn!(error = %err, path = %path.display(), "computer-use desktop socket unavailable");
            }
        });
    }
    #[cfg(not(unix))]
    let _ = data_dir;
}

/// Send the desktop's answer to the engine serving `data_dir`. Blocking.
/// `Ok(false)` when the engine refused it or has no such request.
pub fn send(data_dir: &Path, op: Op, chat_id: &str, request_id: &str) -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        use std::io::{BufRead, BufReader, Write};
        let mut stream = std::os::unix::net::UnixStream::connect(socket_path(data_dir))?;
        stream.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
        let mut line = serde_json::to_vec(&Request {
            op,
            chat_id: chat_id.to_owned(),
            request_id: request_id.to_owned(),
        })?;
        line.push(b'\n');
        stream.write_all(&line)?;
        let mut reply = String::new();
        BufReader::new(stream).read_line(&mut reply)?;
        Ok(serde_json::from_str::<Reply>(&reply).is_ok_and(|r| r.ok))
    }
    #[cfg(not(unix))]
    {
        let _ = (data_dir, op, chat_id, request_id);
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

#[cfg(unix)]
mod unix {
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{UnixListener, UnixStream};

    use super::{Reply, Request, apply};

    pub(super) async fn serve(path: &Path) -> std::io::Result<()> {
        // The data-dir lock makes this engine the only one serving `path`, so
        // whatever is there is a previous run's leftover.
        let _ = std::fs::remove_file(path);
        let listener = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        loop {
            let (stream, _) = listener.accept().await?;
            tokio::spawn(async move {
                if let Err(err) = answer(stream).await {
                    tracing::debug!(error = %err, "computer-use desktop socket: connection failed");
                }
            });
        }
    }

    async fn answer(stream: UnixStream) -> std::io::Result<()> {
        let peer = stream.peer_cred()?;
        let allowed = peer.uid() == unsafe { libc::getuid() }
            && peer
                .pid()
                .is_some_and(|pid| super::peer::is_the_app(pid as u32));
        let (read, mut write) = stream.into_split();
        let mut line = String::new();
        BufReader::new(read).read_line(&mut line).await?;
        let ok = match serde_json::from_str::<Request>(&line) {
            Ok(request) if allowed => apply(&request),
            Ok(request) => {
                tracing::warn!(
                    pid = ?peer.pid(),
                    op = ?request.op,
                    chat = %request.chat_id,
                    "computer-use: refused an answer from a process that is not the Zeron window"
                );
                false
            }
            Err(_) => false,
        };
        let mut reply = serde_json::to_vec(&Reply { ok })?;
        reply.push(b'\n');
        write.write_all(&reply).await
    }
}

/// Who is on the other end.
#[cfg(unix)]
mod peer {
    use std::path::{Path, PathBuf};

    /// This bundle's executable, and not started by this engine.
    pub(super) fn is_the_app(pid: u32) -> bool {
        let (Some(peer), Ok(me)) = (exe(pid), std::env::current_exe()) else {
            return false;
        };
        same_bundle(&peer, &me) && !descends_from(pid, std::process::id())
    }

    /// The app and the engine ship side by side (`Contents/MacOS/zeron` and
    /// `Contents/MacOS/Zeron Engine`), or are one binary.
    fn same_bundle(peer: &Path, me: &Path) -> bool {
        let canonical = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let (peer, me) = (canonical(peer), canonical(me));
        peer == me || (peer.parent().is_some() && peer.parent() == me.parent())
    }

    fn descends_from(pid: u32, ancestor: u32) -> bool {
        let mut current = pid;
        for _ in 0..256 {
            if current == ancestor {
                return true;
            }
            match parent(current) {
                Some(next) if next != current && next != 0 => current = next,
                _ => return false,
            }
        }
        // A chain this deep is not a process tree we understand.
        true
    }

    #[cfg(target_os = "macos")]
    fn exe(pid: u32) -> Option<PathBuf> {
        let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        let len =
            unsafe { libc::proc_pidpath(pid as i32, buf.as_mut_ptr().cast(), buf.len() as u32) };
        (len > 0).then(|| {
            buf.truncate(len as usize);
            PathBuf::from(std::ffi::OsString::from(
                String::from_utf8_lossy(&buf).into_owned(),
            ))
        })
    }

    #[cfg(target_os = "macos")]
    fn parent(pid: u32) -> Option<u32> {
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
        let got = unsafe {
            libc::proc_pidinfo(
                pid as i32,
                libc::PROC_PIDTBSDINFO,
                0,
                (&mut info as *mut libc::proc_bsdinfo).cast(),
                size,
            )
        };
        (got == size).then_some(info.pbi_ppid)
    }

    #[cfg(not(target_os = "macos"))]
    fn exe(pid: u32) -> Option<PathBuf> {
        std::fs::read_link(format!("/proc/{pid}/exe")).ok()
    }

    #[cfg(not(target_os = "macos"))]
    fn parent(pid: u32) -> Option<u32> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // `pid (comm) state ppid …`; comm may contain spaces and parens.
        stat.rsplit_once(')')?
            .1
            .split_whitespace()
            .nth(1)?
            .parse()
            .ok()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_child_of_this_process_is_not_the_app() {
            let mut child = std::process::Command::new("sleep")
                .arg("5")
                .spawn()
                .unwrap();
            assert!(descends_from(child.id(), std::process::id()));
            assert!(!is_the_app(child.id()));
            child.kill().unwrap();
            let _ = child.wait();
        }

        #[test]
        fn this_process_parent_is_not_a_descendant() {
            let parent = parent(std::process::id()).unwrap();
            assert!(!descends_from(parent, std::process::id()));
        }

        #[test]
        fn siblings_in_one_directory_share_a_bundle() {
            let dir = Path::new("/Applications/Zeron.app/Contents/MacOS");
            assert!(same_bundle(&dir.join("zeron"), &dir.join("Zeron Engine")));
            assert!(!same_bundle(
                Path::new("/usr/bin/python3"),
                &dir.join("zeron")
            ));
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_engine_process_cannot_answer_its_own_request() {
        // The peer here is the engine itself, which counts as its own
        // descendant, like any agent it starts.
        let dir = tempfile::tempdir().unwrap();
        let approvals = crate::computer_use::ComputerApprovals::load(dir.path());
        let (_guard, mut decision) = approvals.request("chat-x", "click", 1);
        let request_id = approvals.subscribe().borrow().pending[0].request_id.clone();
        serve(dir.path());
        let path = dir.path().to_path_buf();
        for _ in 0..100 {
            if socket_path(&path).exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let ok =
            tokio::task::spawn_blocking(move || send(&path, Op::Approve, "chat-x", &request_id))
                .await
                .unwrap()
                .unwrap();
        assert!(!ok);
        assert!(decision.try_recv().is_err());
        assert!(!approvals.is_approved("chat-x"));
    }
}

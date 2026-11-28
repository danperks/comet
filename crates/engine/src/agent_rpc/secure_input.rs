//! `secure_input`: one secret from the user that the model never sees.
//!
//! `SecureInput` (from `zeron mcp`) parks a request in the [`SecureInputHub`]
//! and blocks. The trusted UI follows `WatchSecureInput` (metadata only),
//! shows a masked field, and answers with `SubmitSecureInput`, a direct RPC
//! that never touches the command ledger, a doc, the registry or the journal.
//! The host then writes the value into a dotenv file inside the chat's folder
//! and/or runs one command with it in the environment, and returns only what
//! it did (the file path, the exit status). The plaintext lives in zeroizing
//! buffers and is never logged, echoed in an error, or returned.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::{oneshot, watch};
use zeroize::Zeroizing;
use zeron_proto::secure_input::{
    MAX_SECURE_INPUT_BYTES, SecureCommandResult, SecureInputPrompt, SecureInputRequest,
    SecureInputResult,
};
use zeron_rpc::{RpcError, parse_params};

use crate::sessions::SessionsEngine;
use crate::workspace_host::WorkspaceHost;

/// How long a request waits for the user before the tool call fails.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// How often a waiting request checks that its turn is still running.
const TURN_POLL: Duration = Duration::from_millis(500);
/// Ceiling on the one command a secret may be handed to.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10 * 60);

enum Answer {
    Secret(Zeroizing<String>),
    Declined,
}

struct Pending {
    prompt: SecureInputPrompt,
    resolver: oneshot::Sender<Answer>,
}

/// Requests waiting on the user. Cheap to clone.
#[derive(Clone)]
pub struct SecureInputHub {
    inner: Arc<HubInner>,
}

struct HubInner {
    pending: Mutex<HashMap<String, Pending>>,
    tx: watch::Sender<Vec<SecureInputPrompt>>,
}

impl Default for SecureInputHub {
    fn default() -> Self {
        Self {
            inner: Arc::new(HubInner {
                pending: Mutex::new(HashMap::new()),
                tx: watch::channel(Vec::new()).0,
            }),
        }
    }
}

impl SecureInputHub {
    pub fn subscribe(&self) -> watch::Receiver<Vec<SecureInputPrompt>> {
        self.inner.tx.subscribe()
    }

    fn register(&self, prompt: SecureInputPrompt, resolver: oneshot::Sender<Answer>) -> Registered {
        let request_id = prompt.request_id.clone();
        self.lock()
            .insert(request_id.clone(), Pending { prompt, resolver });
        self.publish();
        Registered {
            hub: self.clone(),
            request_id,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Pending>> {
        self.inner
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn publish(&self) {
        let mut prompts: Vec<SecureInputPrompt> =
            self.lock().values().map(|p| p.prompt.clone()).collect();
        prompts.sort_by_key(|p| (p.requested_at_ms, p.request_id.clone()));
        self.inner.tx.send_replace(prompts);
    }

    /// Hand `answer` to the waiting request. `false` when it is gone (turn
    /// ended, timed out, answered elsewhere) or names another chat.
    fn resolve(&self, chat_id: &str, request_id: &str, answer: Answer) -> bool {
        let pending = {
            let mut pending = self.lock();
            match pending.get(request_id) {
                Some(p) if p.prompt.chat_id == chat_id => pending.remove(request_id),
                _ => None,
            }
        };
        let Some(pending) = pending else {
            return false;
        };
        self.publish();
        pending.resolver.send(answer).is_ok()
    }
}

/// Removes its request however the wait ends, including the RPC future being
/// dropped (the agent's MCP server went away).
struct Registered {
    hub: SecureInputHub,
    request_id: String,
}

impl Drop for Registered {
    fn drop(&mut self) {
        if self.hub.lock().remove(&self.request_id).is_some() {
            self.hub.publish();
        }
    }
}

/// The `SecureInput` RPC: validate, wait for the user, apply.
pub async fn request(
    hub: &SecureInputHub,
    workspace: &WorkspaceHost,
    sessions: &SessionsEngine,
    params: Value,
) -> Result<SecureInputResult, RpcError> {
    let request = parse_params::<SecureInputRequest>(params)?
        .normalize()
        .map_err(RpcError::BadParams)?;
    if request.chat_id.is_empty() {
        return Err(RpcError::BadParams("chatId is required".into()));
    }
    let chat = workspace
        .chat(&request.chat_id)
        .map_err(|e| RpcError::Failed(e.to_string()))?
        .ok_or_else(|| RpcError::Failed("unknown chat".into()))?;
    let cwd = chat
        .cwd
        .filter(|cwd| !matches!(cwd.as_str(), "" | "~" | "~/"))
        .ok_or_else(|| {
            RpcError::Failed("this chat has no project folder to write into or run from".into())
        })?;
    if !sessions.turn_in_flight(&request.chat_id) {
        return Err(RpcError::Failed(
            "secure input can only be requested while this chat's turn is running".into(),
        ));
    }

    let (resolver, answer) = oneshot::channel();
    let prompt = SecureInputPrompt::new(crate::new_id(), &request, crate::now_ms());
    let registered = hub.register(prompt, resolver);
    let answer = wait(answer, sessions, &request.chat_id).await;
    drop(registered);
    match answer? {
        Answer::Declined => Err(RpcError::Failed(format!(
            "the user declined to provide {}",
            request.label
        ))),
        Answer::Secret(secret) => apply(Path::new(&cwd), &request, secret)
            .await
            .map_err(RpcError::Failed),
    }
}

async fn wait(
    mut answer: oneshot::Receiver<Answer>,
    sessions: &SessionsEngine,
    chat_id: &str,
) -> Result<Answer, RpcError> {
    let deadline = tokio::time::sleep(ANSWER_TIMEOUT);
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            answered = &mut answer => {
                return answered.map_err(|_| RpcError::Failed("secure input was withdrawn".into()));
            }
            _ = &mut deadline => {
                return Err(RpcError::Failed("the user did not answer within 30 minutes".into()));
            }
            _ = tokio::time::sleep(TURN_POLL) => {
                if !sessions.turn_in_flight(chat_id) {
                    return Err(RpcError::Failed(
                        "secure input was cancelled because the turn ended".into(),
                    ));
                }
            }
        }
    }
}

/// The `SubmitSecureInput` RPC. Parsed by hand rather than through serde so
/// no error message can ever quote the value back.
pub fn submit(hub: &SecureInputHub, params: Value) -> Result<bool, RpcError> {
    let Value::Object(mut params) = params else {
        return Err(RpcError::BadParams("expected an object".into()));
    };
    let mut text = |key: &str| match params.remove(key) {
        Some(Value::String(value)) => Ok(Some(value)),
        None | Some(Value::Null) => Ok(None),
        Some(_) => Err(RpcError::BadParams(format!("{key} must be a string"))),
    };
    let secret = text("secret")?.map(Zeroizing::new);
    let chat_id =
        text("chatId")?.ok_or_else(|| RpcError::BadParams("chatId is required".into()))?;
    let request_id =
        text("requestId")?.ok_or_else(|| RpcError::BadParams("requestId is required".into()))?;
    let declined = params.get("declined").and_then(Value::as_bool) == Some(true);
    let answer = match (secret, declined) {
        (_, true) => Answer::Declined,
        (Some(secret), false) => {
            if secret.is_empty() {
                return Err(RpcError::BadParams("secure input cannot be empty".into()));
            }
            if secret.len() > MAX_SECURE_INPUT_BYTES {
                return Err(RpcError::BadParams(format!(
                    "secure input must not exceed {MAX_SECURE_INPUT_BYTES} bytes"
                )));
            }
            Answer::Secret(secret)
        }
        (None, false) => {
            return Err(RpcError::BadParams(
                "secret is required (or declined: true)".into(),
            ));
        }
    };
    Ok(hub.resolve(&chat_id, &request_id, answer))
}

/// Host-side effects. `secret` is used as a dotenv value and/or a subprocess
/// environment value and nothing else.
pub async fn apply(
    workspace: &Path,
    request: &SecureInputRequest,
    secret: Zeroizing<String>,
) -> Result<SecureInputResult, String> {
    if secret.is_empty() {
        return Err("secure input cannot be empty".into());
    }
    if secret.len() > MAX_SECURE_INPUT_BYTES {
        return Err(format!(
            "secure input must not exceed {MAX_SECURE_INPUT_BYTES} bytes"
        ));
    }
    let root = workspace
        .canonicalize()
        .map_err(|error| format!("workspace is unavailable: {error}"))?;
    if !root.is_dir() {
        return Err("chat workspace is not a directory".into());
    }

    let env_file = match &request.env_file {
        Some(path) => Some(
            write_dotenv(&root, path, &request.env_var, &secret)?
                .to_string_lossy()
                .into_owned(),
        ),
        None => None,
    };

    let command = match &request.command {
        Some(command) => Some(run_command(&root, command, &request.env_var, &secret).await?),
        None => None,
    };

    Ok(SecureInputResult { env_file, command })
}

async fn run_command(
    root: &Path,
    command: &str,
    env_var: &str,
    secret: &str,
) -> Result<SecureCommandResult, String> {
    let mut process = tokio::process::Command::new("/bin/sh");
    process
        .arg("-c")
        .arg(command)
        .current_dir(root)
        .env(env_var, secret)
        // No command output enters the result. Redacting the exact value is
        // not enough: a command could encode it, split it, or print a
        // substring. The exit status is the only safe thing to return.
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    configure_process_group(&mut process);
    let mut child = process
        .spawn()
        .map_err(|error| format!("failed to run command: {error}"))?;
    #[cfg(unix)]
    let mut group = ProcessGroupGuard::new(
        child
            .id()
            .ok_or_else(|| "secure command has no process id".to_owned())?,
    );
    let status = match tokio::time::timeout(COMMAND_TIMEOUT, child.wait()).await {
        Ok(result) => result.map_err(|error| format!("failed to wait for command: {error}"))?,
        Err(_) => return Err("secure command exceeded the 10 minute limit".into()),
    };
    // Background descendants must not outlive the call holding the secret
    // in their environment.
    #[cfg(unix)]
    group.terminate();
    Ok(SecureCommandResult {
        exit_code: status.code(),
    })
}

fn relative_env_path(root: &Path, requested: &str) -> Result<PathBuf, String> {
    let requested = Path::new(requested);
    let relative = if requested.is_absolute() {
        requested
            .strip_prefix(root)
            .map_err(|_| "envFile must stay inside the chat workspace".to_owned())?
    } else {
        requested
    };
    let mut clean = PathBuf::new();
    for component in relative.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(component) => clean.push(component),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err("envFile must stay inside the chat workspace".into());
            }
        }
    }
    if clean.file_name().is_none_or(|name| name.is_empty()) {
        return Err("envFile must name a file".into());
    }
    Ok(clean)
}

/// Replace or append `key=` in the dotenv file, walking to it with `openat`
/// and `O_NOFOLLOW` so a symlinked parent or file cannot redirect the write
/// outside the workspace, then write a sibling temp file (0600) and rename.
#[cfg(unix)]
fn write_dotenv(root: &Path, requested: &str, key: &str, secret: &str) -> Result<PathBuf, String> {
    use std::ffi::CString;
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;

    let relative = relative_env_path(root, requested)?;
    let expected =
        std::fs::metadata(root).map_err(|error| format!("workspace is unavailable: {error}"))?;
    let mut directory =
        File::open(root).map_err(|error| format!("open workspace directory: {error}"))?;
    let opened = directory
        .metadata()
        .map_err(|error| format!("inspect workspace directory: {error}"))?;
    if expected.dev() != opened.dev() || expected.ino() != opened.ino() {
        return Err("workspace changed while secure input was being applied".into());
    }

    let parent = relative.parent().unwrap_or_else(|| Path::new(""));
    for component in parent.components() {
        let Component::Normal(component) = component else {
            continue;
        };
        let component = CString::new(component.as_bytes())
            .map_err(|_| "envFile contains an invalid NUL character".to_owned())?;
        // SAFETY: a valid directory fd and a NUL-terminated name.
        let fd = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                component.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(format!(
                "envFile parent is unavailable or contains a symbolic link: {}",
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: `openat` returned a new owned descriptor.
        directory = unsafe { File::from_raw_fd(fd) };
    }

    let name = relative
        .file_name()
        .ok_or_else(|| "envFile must name a file".to_owned())?;
    let name = CString::new(name.as_bytes())
        .map_err(|_| "envFile contains an invalid NUL character".to_owned())?;
    // SAFETY: a valid directory fd and a NUL-terminated name.
    let existing_fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    let mut existing = Zeroizing::new(String::new());
    if existing_fd >= 0 {
        // SAFETY: `openat` returned a new owned descriptor.
        let mut file = unsafe { File::from_raw_fd(existing_fd) };
        file.read_to_string(&mut existing)
            .map_err(|error| format!("read envFile: {error}"))?;
    } else {
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::NotFound {
            return Err(format!(
                "read envFile (symbolic links are not allowed): {error}"
            ));
        }
    }

    let quoted = dotenv_quote(secret);
    let assignment = Zeroizing::new(format!("{key}={}", quoted.as_str()));
    let mut replaced = false;
    let mut lines: Vec<Zeroizing<String>> = Vec::new();
    for line in existing.lines() {
        let trimmed = line.trim_start();
        let matches = !trimmed.starts_with('#')
            && trimmed
                .split_once('=')
                .is_some_and(|(held, _)| held.trim() == key);
        if matches {
            if !replaced {
                lines.push(assignment.clone());
                replaced = true;
            }
        } else {
            lines.push(Zeroizing::new(line.to_owned()));
        }
    }
    if !replaced {
        lines.push(assignment);
    }
    let mut content = Zeroizing::new(String::new());
    for line in &lines {
        content.push_str(line);
        content.push('\n');
    }

    let temp_name = CString::new(format!(
        ".zeron-secure-{}.tmp",
        uuid::Uuid::new_v4().as_simple()
    ))
    .map_err(|_| "temporary envFile name was invalid".to_owned())?;
    let result = (|| -> Result<(), String> {
        // SAFETY: a valid directory fd and a NUL-terminated name.
        let fd = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                temp_name.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600,
            )
        };
        if fd < 0 {
            return Err(format!(
                "create temporary envFile: {}",
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: `openat` returned a new owned descriptor.
        let mut file = unsafe { File::from_raw_fd(fd) };
        file.write_all(content.as_bytes())
            .map_err(|error| format!("write temporary envFile: {error}"))?;
        file.sync_all()
            .map_err(|error| format!("sync temporary envFile: {error}"))?;
        // SAFETY: valid directory fds and NUL-terminated names.
        let renamed = unsafe {
            libc::renameat(
                directory.as_raw_fd(),
                temp_name.as_ptr(),
                directory.as_raw_fd(),
                name.as_ptr(),
            )
        };
        if renamed != 0 {
            return Err(format!(
                "replace envFile: {}",
                std::io::Error::last_os_error()
            ));
        }
        directory
            .sync_all()
            .map_err(|error| format!("sync envFile directory: {error}"))?;
        Ok(())
    })();
    if result.is_err() {
        // SAFETY: a valid directory fd and a NUL-terminated name.
        unsafe {
            libc::unlinkat(directory.as_raw_fd(), temp_name.as_ptr(), 0);
        }
    }
    result.map(|_| root.join(relative))
}

#[cfg(not(unix))]
fn write_dotenv(
    _root: &Path,
    _requested: &str,
    _key: &str,
    _secret: &str,
) -> Result<PathBuf, String> {
    Err("secure dotenv writes are unsupported on this platform".into())
}

#[cfg(unix)]
fn configure_process_group(command: &mut tokio::process::Command) {
    use std::os::unix::process::CommandExt;

    // SAFETY: `setpgid` is async-signal-safe.
    unsafe {
        command.as_std_mut().pre_exec(|| {
            if libc::setpgid(0, 0) == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        });
    }
}

#[cfg(not(unix))]
fn configure_process_group(_command: &mut tokio::process::Command) {}

#[cfg(unix)]
struct ProcessGroupGuard {
    process_group: i32,
    armed: bool,
}

#[cfg(unix)]
impl ProcessGroupGuard {
    fn new(pid: u32) -> Self {
        Self {
            process_group: pid as i32,
            armed: true,
        }
    }

    fn terminate(&mut self) {
        // SAFETY: signalling our own child's process group.
        unsafe {
            libc::kill(-self.process_group, libc::SIGKILL);
        }
        self.armed = false;
    }
}

#[cfg(unix)]
impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        if self.armed {
            self.terminate();
        }
    }
}

fn dotenv_quote(secret: &str) -> Zeroizing<String> {
    let mut quoted = Zeroizing::new(String::with_capacity(secret.len() + 2));
    quoted.push('"');
    for ch in secret.chars() {
        match ch {
            '\\' => quoted.push_str("\\\\"),
            '"' => quoted.push_str("\\\""),
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            other => quoted.push(other),
        }
    }
    quoted.push('"');
    quoted
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(env_file: Option<&str>, command: Option<&str>) -> SecureInputRequest {
        SecureInputRequest {
            chat_id: "chat-1".into(),
            label: "Token".into(),
            prompt: "Authenticate".into(),
            env_var: "API_TOKEN".into(),
            env_file: env_file.map(str::to_owned),
            command: command.map(str::to_owned),
        }
    }

    #[tokio::test]
    async fn writes_dotenv_and_withholds_command_output() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".env"), "KEPT=yes\nAPI_TOKEN=old\n").unwrap();
        let result = apply(
            dir.path(),
            &request(
                Some(".env"),
                Some("printf '%s' \"$API_TOKEN\"; printf '%s' \"$API_TOKEN\" >&2"),
            ),
            Zeroizing::new("top-secret".into()),
        )
        .await
        .unwrap();
        let saved = std::fs::read_to_string(dir.path().join(".env")).unwrap();
        assert_eq!(saved, "KEPT=yes\nAPI_TOKEN=\"top-secret\"\n");
        let command = result.command.unwrap();
        assert_eq!(command.exit_code, Some(0));
        assert!(!format!("{command:?}").contains("top-secret"));
    }

    #[tokio::test]
    async fn env_file_cannot_escape_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let error = apply(
            dir.path(),
            &request(Some("../outside.env"), None),
            Zeroizing::new("secret".into()),
        )
        .await
        .unwrap_err();
        assert!(error.contains("inside the chat workspace"), "{error}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn env_file_parent_symlink_is_rejected() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), root.path().join("linked")).unwrap();
        let error = apply(
            root.path(),
            &request(Some("linked/.env"), None),
            Zeroizing::new("secret".into()),
        )
        .await
        .unwrap_err();
        assert!(error.contains("symbolic link"), "{error}");
        assert!(!outside.path().join(".env").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn background_descendants_do_not_keep_the_secret_environment() {
        let root = tempfile::tempdir().unwrap();
        apply(
            root.path(),
            &request(None, Some("sleep 30 & echo $! > child.pid")),
            Zeroizing::new("secret".into()),
        )
        .await
        .unwrap();
        let pid: i32 = std::fs::read_to_string(root.path().join("child.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let mut gone = false;
        for _ in 0..50 {
            // SAFETY: probing a pid with signal 0.
            if unsafe { libc::kill(pid, 0) } != 0
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            {
                gone = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(gone, "background secure command process {pid} survived");
    }

    #[test]
    fn a_malformed_submission_never_quotes_the_value() {
        let hub = SecureInputHub::default();
        let err = submit(
            &hub,
            serde_json::json!({ "chatId": 7, "requestId": "r", "secret": "hunter2-xyz" }),
        )
        .unwrap_err();
        assert!(!err.to_string().contains("hunter2-xyz"), "{err}");
        let err = submit(&hub, serde_json::json!({ "secret": "hunter2-xyz" })).unwrap_err();
        assert!(!err.to_string().contains("hunter2-xyz"), "{err}");
        let answered = submit(
            &hub,
            serde_json::json!({ "chatId": "c", "requestId": "r", "secret": "hunter2-xyz" }),
        )
        .unwrap();
        assert!(!answered, "nothing was pending");
    }
}

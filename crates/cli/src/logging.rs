//! Logging and process setup for `zeron`'s modes: stdout or stderr, a
//! bounded log file per long-running mode, panics into the log, and glibc's
//! arenas kept trimmed.

use crate::paths;

/// glibc gives threads their own arenas (up to 8 × cores) and on free returns
/// only the top of each heap, so churn freed mid-heap stays resident: a
/// headless engine held 6.6GB in 129 arenas after a day. `malloc_trim` also
/// releases the free pages inside every arena, so long-running modes call it
/// once a minute. Capping arenas instead (`M_ARENA_MAX=2`) reclaimed less and
/// cost ~6x the engine's CPU in arena-lock contention while chats streamed
/// (docs/memory-plan.md).
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn spawn_malloc_trimmer() {
    const PERIOD: std::time::Duration = std::time::Duration::from_secs(60);
    let spawned = std::thread::Builder::new()
        .name("malloc-trim".into())
        .spawn(|| {
            loop {
                std::thread::sleep(PERIOD);
                let started = std::time::Instant::now();
                // SAFETY: malloc_trim takes no pointers and locks each arena
                // itself, so it is safe to call from any thread at any time.
                let released = unsafe { libc::malloc_trim(0) } != 0;
                tracing::debug!(released, elapsed = ?started.elapsed(), "malloc_trim");
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "malloc trimmer not started");
    }
}

/// Logging for a process: stdout (stderr for `zeron mcp`, whose stdout is
/// the protocol), mirrored to `{data_dir}/logs/zeron-{mode}.log` for
/// long-running modes — a process launched from Finder or by the app has no
/// visible output. A long-running mode whose stdout is not a terminal logs
/// to that file only (see [`logs_to_stdout`]). Long-running modes log at
/// info, one-shot commands at warn (`RUST_LOG` overrides either).
pub fn init_logging(long_running: bool, mode: &str, stderr_only: bool) {
    use std::io::IsTerminal;
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    // loro's internal block-encode diagnostics log at info and flood
    // journald on every snapshot export — enough to fill a disk on a
    // long-running headless host. Quiet them by default (RUST_LOG still
    // overrides the whole filter).
    let default_filter = if long_running {
        "info,loro_internal=warn,loro=warn"
    } else {
        "warn"
    };
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| default_filter.into());
    if stderr_only {
        filtered(filter)
            .with(
                tracing_subscriber::fmt::layer()
                    .with_ansi(false)
                    .with_writer(std::io::stderr),
            )
            .init();
        return;
    }
    let log_file = long_running
        .then(|| open_log_file(mode))
        .flatten()
        .map(|(file, path)| RotatingLog::new(file, path, LOG_LIMIT));
    let stdout = logs_to_stdout(log_file.is_some(), std::io::stdout().is_terminal())
        .then(tracing_subscriber::fmt::layer);
    let registry = filtered(filter).with(stdout);
    match log_file {
        Some(file) => registry
            .with(
                tracing_subscriber::fmt::layer()
                    .with_ansi(false)
                    .with_writer(std::sync::Arc::new(file)),
            )
            .init(),
        None => registry.init(),
    }
}

/// Libraries that log what crosses a WebSocket. At trace, tungstenite prints
/// each message it receives and each frame it sends, whole, and the handshake
/// request with its headers: transcripts, bearer tokens, and the value of a
/// `secure_input` request in its one `SubmitSecureInput` call.
const WIRE_LOGGERS: [&str; 2] = ["tungstenite", "tokio_tungstenite"];

/// Whether an event may be logged at all. Checked apart from `RUST_LOG`, so
/// that no setting of it (a level, a target, a span) reaches a wire logger's
/// trace output.
fn loggable(metadata: &tracing::Metadata<'_>) -> bool {
    *metadata.level() <= tracing::Level::DEBUG
        || !WIRE_LOGGERS.iter().any(|logger| {
            metadata
                .target()
                .strip_prefix(logger)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))
        })
}

/// The registry every process logs through: `filter`, then [`loggable`].
fn filtered(
    filter: tracing_subscriber::EnvFilter,
) -> impl tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a> + Send + Sync {
    use tracing_subscriber::layer::SubscriberExt;
    tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::filter::filter_fn(loggable))
}

/// Whether events also go to stdout. With a log file they do only on a
/// terminal: launchd (`daemon.log`), `nohup` and `>>` send stdout to a file
/// nothing rotates, where every event would be written a second time.
fn logs_to_stdout(has_log_file: bool, stdout_is_terminal: bool) -> bool {
    !has_log_file || stdout_is_terminal
}

/// `zeron daemon install` on macOS points launchd's stdout and stderr at
/// `{data_dir}/daemon.log`, which nothing rotates. At `zeron headless` start,
/// empty it once it is past [`LOG_LIMIT`]: it holds raw stderr (panics, a
/// child's inherited output), and from older builds a copy of every event.
#[cfg(unix)]
pub fn trim_daemon_log() {
    let path = paths::data_dir().join("daemon.log");
    if let Some(bytes) = trim_appended_log(std::io::stderr(), &path, LOG_LIMIT) {
        tracing::info!(path = %path.display(), bytes, "emptied the oversized daemon.log");
    }
}

/// Empty `path` when it is the file `stream` writes to, is over `limit`
/// bytes and is open `O_APPEND` (launchd opens it so: `lsof +fg` shows
/// `R,W,AP` on fds 1 and 2). Without `O_APPEND` the next write would land
/// at the old offset and leave a sparse file of the old size, so such a
/// file is left alone. Returns the size emptied.
#[cfg(unix)]
fn trim_appended_log(
    stream: impl std::os::fd::AsFd,
    path: &std::path::Path,
    limit: u64,
) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::io::AsRawFd;
    let file = std::fs::File::from(stream.as_fd().try_clone_to_owned().ok()?);
    let (open, named) = (file.metadata().ok()?, std::fs::metadata(path).ok()?);
    let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
    let appends = flags != -1 && flags & libc::O_APPEND != 0;
    let same_file = (open.dev(), open.ino()) == (named.dev(), named.ino());
    (same_file && appends && open.len() > limit && file.set_len(0).is_ok()).then(|| open.len())
}

/// Long-running modes: mirror panics (location and backtrace) into the log,
/// and keep glibc's arenas trimmed.
pub fn long_running_setup() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!(panic = %info,
            backtrace = %std::backtrace::Backtrace::force_capture(),
            "application panic");
        // A new version on trial that dies of this: the old one says why.
        zeron_update::transaction::note_trial_panicked(&info.to_string());
        default_hook(info);
    }));
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    spawn_malloc_trimmer();
}

/// `{data_dir}/logs/zeron-{mode}.log`, earlier launches kept as `.old` (the
/// one before), `.old.2`, … up to [`KEEP_PREVIOUS`], within [`HISTORY_LIMIT`].
/// Headed and headless are separate files so an embedded-engine app and a
/// daemon on the same machine never interleave writes.
///
/// More than one: a Cloud machine starts its engine on every wake, and an update
/// on wake starts it twice more (the new version's trial, and the old one again
/// if the trial fails). Keeping only the last launch lost the log that said why a
/// trial failed by the time anyone looked.
///
/// The returned file holds an exclusive `flock` for the process lifetime:
/// rotate-on-launch is only safe when nothing is still WRITING the current
/// file. On 2026-08-04 a dev build launched twice next to the running
/// installed app — the first rename put the daemon's live log at `.old`, the
/// second unlinked it entirely, and the daemon spent the rest of the incident
/// logging to an orphaned inode (an entire day of sync diagnostics gone at
/// the exact moment they were needed). A launch that finds the canonical file
/// locked logs to `zeron-{mode}.{pid}.log` instead; the next lock-holding
/// launch sweeps pid-suffixed files older than a week.
pub fn open_log_file(mode: &str) -> Option<(std::fs::File, std::path::PathBuf)> {
    let dir = paths::data_dir().join("logs");
    open_log_file_in(&dir, mode)
}

/// How large a log grows before it moves to `.old`: the background engine
/// and `zeron headless` run for weeks, and rotating only at launch would let
/// their logs fill the disk.
const LOG_LIMIT: u64 = 64 * 1024 * 1024;

/// Earlier logs kept: `.old`, then `.old.2` … `.old.{KEEP_PREVIOUS}`.
const KEEP_PREVIOUS: usize = 10;

/// What the earlier logs may weigh together; the oldest go first. `.old` stays
/// whatever its size. A Cloud machine's disk is copied back in on every wake, so
/// this is no more than the one `.old` a log could already reach.
const HISTORY_LIMIT: u64 = LOG_LIMIT;

/// The earlier log `generation` launches (or rotations) back: 1 is `.old`.
fn previous_log(path: &std::path::Path, generation: usize) -> std::path::PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".old");
    if generation > 1 {
        name.push(format!(".{generation}"));
    }
    name.into()
}

/// Move the earlier logs back one place, dropping the oldest, then `path` to
/// `.old`. Renames and removals only: nothing is read, so a disk restoring itself
/// lazily (a woken Cloud machine) fetches none of it. `Err` when `path` couldn't
/// move (Windows, while it's open).
fn shift_logs(path: &std::path::Path, keep: usize, limit: u64) -> std::io::Result<()> {
    let _ = std::fs::remove_file(previous_log(path, keep));
    for generation in (1..keep).rev() {
        let _ = std::fs::rename(
            previous_log(path, generation),
            previous_log(path, generation + 1),
        );
    }
    let moved = if keep == 0 {
        std::fs::remove_file(path)
    } else {
        std::fs::rename(path, previous_log(path, 1))
    };
    // Within the limit, newest first; `.old` is always kept.
    let mut total = 0u64;
    let mut over = false;
    for generation in 1..=keep {
        let previous = previous_log(path, generation);
        if over {
            let _ = std::fs::remove_file(&previous);
            continue;
        }
        let Ok(meta) = std::fs::metadata(&previous) else {
            continue;
        };
        total = total.saturating_add(meta.len());
        if generation > 1 && total > limit {
            let _ = std::fs::remove_file(&previous);
            over = true;
        }
    }
    moved
}

/// A long-running process's log, kept to a bounded size: past `limit` bytes
/// the file moves to `.old` (replacing the previous one) and a fresh one
/// starts, locked as this process's like the first.
pub struct RotatingLog {
    state: std::sync::Mutex<LogState>,
    path: std::path::PathBuf,
    limit: u64,
}

struct LogState {
    file: std::fs::File,
    written: u64,
}

impl RotatingLog {
    pub fn new(file: std::fs::File, path: std::path::PathBuf, limit: u64) -> Self {
        let written = file.metadata().map(|meta| meta.len()).unwrap_or(0);
        Self {
            state: std::sync::Mutex::new(LogState { file, written }),
            path,
            limit,
        }
    }

    fn rotate(&self, state: &mut LogState) {
        use std::io::Write as _;
        let _ = state.file.flush();
        // Whatever happens, count afresh: a failed rotation is retried only
        // after another `limit` of writes, never on every line.
        state.written = 0;
        // Windows can't rename a file it holds open: keep writing to it then.
        if shift_logs(&self.path, KEEP_PREVIOUS, HISTORY_LIMIT).is_err() {
            return;
        }
        if let Ok(file) = std::fs::File::create(&self.path) {
            #[cfg(unix)]
            {
                use std::os::unix::io::AsRawFd;
                unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            }
            state.file = file;
        }
    }
}

impl std::io::Write for &RotatingLog {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.written >= self.limit {
            self.rotate(&mut state);
        }
        let written = state.file.write(buf)?;
        state.written += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .file
            .flush()
    }
}

/// Dir-parameterized body of [`open_log_file`] (unit-testable without env).
fn open_log_file_in(
    dir: &std::path::Path,
    mode: &str,
) -> Option<(std::fs::File, std::path::PathBuf)> {
    std::fs::create_dir_all(dir).ok()?;
    let path = dir.join(format!("zeron-{mode}.log"));
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        // Probe the CURRENT inode for a live writer before touching it.
        let preexisting = path.exists();
        let existing = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .ok()?;
        let rc = unsafe { libc::flock(existing.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            // A live process owns the canonical log — leave it alone.
            let overflow = dir.join(format!("zeron-{mode}.{}.log", std::process::id()));
            return std::fs::File::create(&overflow)
                .ok()
                .map(|file| (file, overflow));
        }
        // No live writer: rotate, create fresh, and lock it as ours. (The
        // probe's flock dies with `existing`; a first-ever launch has nothing
        // to rotate — the probe itself created the empty file.)
        drop(existing);
        if preexisting {
            let _ = shift_logs(&path, KEEP_PREVIOUS, HISTORY_LIMIT);
        }
        let file = std::fs::File::create(&path).ok()?;
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        sweep_stale_pid_logs(dir, mode);
        Some((file, path))
    }
    #[cfg(not(unix))]
    {
        let _ = shift_logs(&path, KEEP_PREVIOUS, HISTORY_LIMIT);
        std::fs::File::create(&path).ok().map(|file| (file, path))
    }
}

#[cfg(test)]
mod rotating_log_tests {
    use super::RotatingLog;
    use std::io::Write as _;

    #[test]
    fn a_log_past_its_limit_moves_to_old_and_starts_over() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("zeron-engine.log");
        let file = std::fs::File::create(&path).unwrap();
        let log = RotatingLog::new(file, path.clone(), 100);
        let mut writer = &log;
        writer.write_all(&[b'a'; 120]).unwrap();
        // Over the limit: the next write rotates first.
        writer.write_all(b"fresh\n").unwrap();
        writer.flush().unwrap();
        let old = dir.path().join("zeron-engine.log.old");
        assert_eq!(std::fs::metadata(&old).unwrap().len(), 120);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "fresh\n");
    }

    #[test]
    fn rotating_again_keeps_the_log_before_too() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("zeron-headless.log");
        let file = std::fs::File::create(&path).unwrap();
        let log = RotatingLog::new(file, path.clone(), 10);
        let mut writer = &log;
        writer.write_all(b"first-----\n").unwrap();
        writer.write_all(b"second----\n").unwrap();
        writer.write_all(b"third\n").unwrap();
        writer.flush().unwrap();
        let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).unwrap();
        assert_eq!(read("zeron-headless.log"), "third\n");
        assert_eq!(read("zeron-headless.log.old"), "second----\n");
        assert_eq!(read("zeron-headless.log.old.2"), "first-----\n");
    }
}

#[cfg(test)]
mod log_history_tests {
    use super::{previous_log, shift_logs};

    fn launch(path: &std::path::Path, text: &str, keep: usize, limit: u64) {
        if path.exists() {
            shift_logs(path, keep, limit).unwrap();
        }
        std::fs::write(path, text).unwrap();
    }

    fn read(path: &std::path::Path) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }

    /// A woken Cloud machine that updates starts three times (the wake, the new
    /// version's trial, the old version after a failed trial): the trial's log has
    /// to outlive the start after it, and the wake after that.
    #[test]
    fn several_launches_back_are_kept_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("zeron-headless.log");
        for n in 1..=5 {
            launch(&path, &format!("launch {n}\n"), 10, 1 << 20);
        }
        assert_eq!(read(&path).as_deref(), Some("launch 5\n"));
        assert_eq!(
            dir.path().join("zeron-headless.log.old"),
            previous_log(&path, 1)
        );
        for (generation, n) in [(1, 4), (2, 3), (3, 2), (4, 1)] {
            assert_eq!(
                read(&previous_log(&path, generation)),
                Some(format!("launch {n}\n")),
                "generation {generation}"
            );
        }
        assert!(!previous_log(&path, 5).exists());
    }

    #[test]
    fn only_so_many_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("zeron-headless.log");
        for n in 1..=7 {
            launch(&path, &format!("launch {n}\n"), 3, 1 << 20);
        }
        assert_eq!(read(&previous_log(&path, 1)).as_deref(), Some("launch 6\n"));
        assert_eq!(read(&previous_log(&path, 3)).as_deref(), Some("launch 4\n"));
        assert!(!previous_log(&path, 4).exists());
        let files = std::fs::read_dir(dir.path()).unwrap().count();
        assert_eq!(files, 4, "the log and three before it");
    }

    #[test]
    fn the_oldest_go_once_they_weigh_too_much_but_the_last_one_stays() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("zeron-headless.log");
        launch(&path, &"a".repeat(40), 10, 100);
        launch(&path, &"b".repeat(40), 10, 100);
        launch(&path, &"c".repeat(40), 10, 100);
        launch(&path, &"d".repeat(40), 10, 100);
        // .old (c) + .old.2 (b) = 80 fit; a would make 120.
        assert_eq!(read(&previous_log(&path, 1)), Some("c".repeat(40)));
        assert_eq!(read(&previous_log(&path, 2)), Some("b".repeat(40)));
        assert!(!previous_log(&path, 3).exists());
        // One log bigger than the whole limit is still the one before.
        launch(&path, &"e".repeat(500), 10, 100);
        launch(&path, "f", 10, 100);
        assert_eq!(read(&previous_log(&path, 1)), Some("e".repeat(500)));
        assert!(!previous_log(&path, 2).exists());
    }
}

#[cfg(test)]
mod stdout_tests {
    use super::logs_to_stdout;

    #[test]
    fn a_long_running_process_without_a_terminal_logs_to_its_file_only() {
        // launchd, nohup, `>> file`: the rotating file is the one copy.
        assert!(!logs_to_stdout(true, false));
        // In a terminal the events are still shown.
        assert!(logs_to_stdout(true, true));
        // One-shot commands, or a log file that would not open: stdout is
        // the only sink, piped or not.
        assert!(logs_to_stdout(false, false));
        assert!(logs_to_stdout(false, true));
    }
}

#[cfg(test)]
mod wire_logger_tests {
    use std::sync::{Arc, Mutex};
    use tracing_subscriber::layer::SubscriberExt;

    const PAYLOAD: &str = "zs-secure-input-value";

    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Capture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// What a process configured with `rust_log` writes for the events
    /// tungstenite emits around a message, and one of Zeron's own.
    fn logged(rust_log: &str) -> String {
        let sink = Arc::new(Mutex::new(Vec::new()));
        let writer = sink.clone();
        let subscriber = super::filtered(tracing_subscriber::EnvFilter::new(rust_log)).with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(move || Capture(writer.clone())),
        );
        tracing::subscriber::with_default(subscriber, || {
            let _relay = tracing::info_span!("relay").entered();
            tracing::trace!(target: "tungstenite::protocol", "Received message {PAYLOAD}");
            tracing::trace!(target: "tungstenite::protocol::frame", "received frame {PAYLOAD}");
            tracing::trace!(target: "tokio_tungstenite::compat", "Read.read {PAYLOAD}");
            tracing::debug!(target: "tungstenite::protocol", "Received close frame");
            tracing::trace!(target: "tungstenite_adjacent", "another crate");
            tracing::trace!("zeron's own trace");
        });
        let bytes = sink.lock().unwrap().clone();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn no_rust_log_setting_prints_what_crosses_a_websocket() {
        for rust_log in [
            "trace",
            "tungstenite=trace,tokio_tungstenite=trace",
            "tungstenite::protocol=trace,tungstenite::protocol::frame=trace,\
             tokio_tungstenite::compat=trace",
            "[relay]=trace",
        ] {
            let logged = logged(rust_log);
            assert!(!logged.contains(PAYLOAD), "{rust_log}: {logged}");
            // The cap is on trace alone.
            assert!(
                logged.contains("Received close frame"),
                "{rust_log}: {logged}"
            );
        }
        // Everything else still logs at the level asked for.
        let logged = logged("trace");
        assert!(logged.contains("zeron's own trace"), "{logged}");
        assert!(logged.contains("another crate"), "{logged}");
    }
}

#[cfg(all(test, unix))]
mod daemon_log_tests {
    use super::trim_appended_log;
    use std::io::Write as _;

    fn appending(path: &std::path::Path) -> std::fs::File {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap()
    }

    #[test]
    fn an_oversized_appended_log_is_emptied_and_writes_continue_from_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.log");
        // launchd's fd: opened O_APPEND before the process starts.
        let mut stderr = appending(&path);
        stderr.write_all(&[b'a'; 120]).unwrap();
        assert_eq!(trim_appended_log(&stderr, &path, 100), Some(120));
        stderr.write_all(b"panic\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "panic\n");
    }

    #[test]
    fn a_log_that_is_small_not_appended_or_not_this_stream_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.log");
        let mut stderr = appending(&path);
        stderr.write_all(&[b'a'; 120]).unwrap();
        // Under the limit.
        assert_eq!(trim_appended_log(&stderr, &path, 120), None);
        // Opened without O_APPEND: a write after truncating would land at
        // offset 120 and leave a hole.
        let mut plain = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        plain.write_all(&[b'b'; 120]).unwrap();
        assert_eq!(trim_appended_log(&plain, &path, 100), None);
        // stderr is some other file (a terminal, another redirect).
        let other = appending(&dir.path().join("other.log"));
        assert_eq!(trim_appended_log(&other, &path, 100), None);
        // No daemon.log at all.
        assert_eq!(
            trim_appended_log(&stderr, &dir.path().join("none"), 100),
            None
        );
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 120);
    }
}

#[cfg(all(test, unix))]
mod log_file_tests {
    use super::open_log_file_in;

    #[test]
    fn second_launch_never_rotates_a_live_processes_log() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        // First launch owns the canonical file and keeps writing.
        let first = open_log_file_in(dir, "headed").expect("first log");
        assert!(dir.join("zeron-headed.log").is_file());
        // Second launch while the first is alive: canonical file untouched,
        // pid-suffixed overflow file instead (the 2026-08-04 clobber).
        let second = open_log_file_in(dir, "headed").expect("second log");
        let pid_path = dir.join(format!("zeron-headed.{}.log", std::process::id()));
        assert!(pid_path.is_file(), "expected pid-suffixed overflow log");
        assert!(
            !dir.join("zeron-headed.log.old").exists(),
            "live canonical log must not be rotated away"
        );
        drop(second);
        // After the owner exits, a fresh launch rotates normally.
        drop(first);
        let third = open_log_file_in(dir, "headed").expect("third log");
        assert!(
            dir.join("zeron-headed.log.old").is_file(),
            "rotation resumes"
        );
        drop(third);
    }

    #[test]
    fn each_launch_keeps_the_ones_before() {
        use std::io::Write as _;
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        for n in 1..=3 {
            let (mut file, _) = open_log_file_in(dir, "headless").expect("log");
            writeln!(file, "launch {n}").unwrap();
        }
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
        assert_eq!(read("zeron-headless.log"), "launch 3\n");
        assert_eq!(read("zeron-headless.log.old"), "launch 2\n");
        assert_eq!(read("zeron-headless.log.old.2"), "launch 1\n");
    }
}

/// Delete `zeron-{mode}.{pid}.log` overflow files older than a week — they
/// only exist when a second instance raced a live one for the canonical log.
#[cfg(unix)]
fn sweep_stale_pid_logs(dir: &std::path::Path, mode: &str) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let prefix = format!("zeron-{mode}.");
    let week = std::time::Duration::from_secs(7 * 24 * 60 * 60);
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(middle) = name
            .strip_prefix(&prefix)
            .and_then(|rest| rest.strip_suffix(".log"))
        else {
            continue;
        };
        if !middle.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > week);
        if stale {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

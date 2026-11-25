//! Forge (device-daemon): the device's own engine comes first.
//!
//! `zeron daemon` installs a per-device engine (crates/cli/src/daemon.rs): a
//! launchd agent (`~/Library/LaunchAgents/sh.zeron.app.plist`) or a systemd
//! user unit (`~/.config/systemd/user/zeron.service`) running `zeron
//! headless` on a data dir. One engine owns a data dir and its connection to
//! the edge, so where that job is installed for this app's data dir, the app
//! works through it and never keeps an engine of its own there:
//!
//! - an engine an app started (`ZERON_MANAGED_ENGINE=1`) holding the data
//!   dir is stopped, even while it is the one serving the port: attaching
//!   would keep it, and the job would crash-loop behind it ("another zeron
//!   engine is already running");
//! - with nothing listening and the data dir free, the installed job is
//!   started, once per [`WAIT`];
//! - a device engine that already holds the data dir is left to come up;
//! - the app never starts its own ([`super::manager::Spawner`]), and a
//!   launch waits [`WAIT`] for the job's engine before saying it can't be
//!   reached ([`super::Engine::unreachable`]).
//!
//! A unit installed for another data dir doesn't count, so a development
//! build keeps its own engine beside an installed daemon. Only Zeron.app's
//! build (`beta`, a managed [`super::manager::Config`]) looks at all.
//!
//! (2026-11-02, personal-mac after a restart: the app came up first, its
//! managed engine took `engine.lock` and the port and never joined the
//! self-hosted edge, and launchd's `zeron headless` exited every 30 s behind
//! it. The GPUI app's `crates/ui/src/state.rs` `bootstrap_device_daemon`.)
//!
//! Everything this does outside the process is [`System`]'s: the unit file,
//! the lock, another process's environment, signals, `launchctl` and
//! `systemctl`. The real one ([`os`]) is not built into tests, which run on
//! machines whose `sh.zeron.app` is the engine every chat depends on.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The LaunchAgent `zeron daemon` installs (crates/cli/src/daemon.rs).
pub(crate) const LAUNCHD_LABEL: &str = "sh.zeron.app";
/// The systemd user unit `zeron daemon` and the curl|sh installer install.
pub(crate) const SYSTEMD_UNIT: &str = "zeron.service";
/// How long the job's engine is waited for. `KeepAlive` with a
/// `ThrottleInterval` of 30: a cold start has to cover more than one of
/// launchd's retries. Past it the app says the engine can't be reached, and
/// goes on dialling.
pub(crate) const WAIT: Duration = Duration::from_secs(90);
/// SIGTERM, then SIGKILL if the same managed pid still holds the lock.
const STOP_GRACE: Duration = Duration::from_secs(3);
const KILL_GRACE: Duration = Duration::from_secs(2);
const STOP_POLL: Duration = Duration::from_millis(50);
pub(crate) const SIGTERM: i32 = 15;
pub(crate) const SIGKILL: i32 = 9;

/// What the hand-off reads and does outside this process.
pub(crate) trait System: Send + Sync {
    /// The installed daemon's unit file (the launchd plist, the systemd
    /// unit), if there is one.
    fn unit(&self) -> Option<String>;
    /// The person's home, for a unit that says `~` and for the engine's
    /// default data dir.
    fn home(&self) -> Option<PathBuf>;
    /// What `engine.lock` in `data_dir` says while an engine holds it (its
    /// pid); none while nothing holds it.
    fn lock_stamp(&self, data_dir: &Path) -> Option<String>;
    /// `pid`'s environment, as far as this user can read it: NUL-separated
    /// (`/proc/<pid>/environ`, `KERN_PROCARGS2`) or `ps eww`'s line.
    fn environ(&self, pid: u32) -> Option<Vec<u8>>;
    fn signal(&self, pid: u32, signal: i32);
    /// Starts the installed job. Not a restart: a device engine already
    /// coming up must not be killed and started again.
    fn kickstart(&self);
    /// Whether something accepts connections on `127.0.0.1:port`.
    fn port_accepts(&self, port: u16) -> bool;
    fn now(&self) -> Instant;
    fn sleep(&self, wait: Duration);
}

/// Who holds `{data_dir}/engine.lock`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LockHolder {
    /// Nothing holds the lock.
    None,
    /// The stamped pid's environment contains `ZERON_MANAGED_ENGINE=1`.
    Managed,
    /// Another process, or a pid whose environment can't be proved managed.
    Other,
}

/// One step of finding this app's engine. An installed device daemon never
/// produces [`StartupStep::StartOwn`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StartupStep {
    /// The port is serving an engine. Connect to it.
    Attach,
    /// An app-started engine holds this data dir. Stop that pid, then look
    /// again.
    StopManaged,
    /// The device engine is mid-start and already holds the lock. Dial on.
    Wait,
    /// Nothing is listening and the lock is free. Start the installed job
    /// once.
    KickstartOnce,
    /// No device daemon: the app's own engine, by its own rules
    /// (`Spawner::start_if_due`).
    StartOwn,
}

/// Choose the next step.
pub(crate) fn startup_step(daemon_installed: bool, port_serves_engine: bool, holder: LockHolder) -> StartupStep {
    if daemon_installed {
        // The managed engine is the bug even when it is the process
        // listening: attaching would keep it, and the installed job would
        // keep crash-looping.
        if holder == LockHolder::Managed {
            return StartupStep::StopManaged;
        }
        if port_serves_engine {
            return StartupStep::Attach;
        }
        return if holder == LockHolder::Other { StartupStep::Wait } else { StartupStep::KickstartOnce };
    }
    if port_serves_engine { StartupStep::Attach } else { StartupStep::StartOwn }
}

/// `sh.zeron.app` on macOS, `zeron.service` on Linux.
fn daemon_name() -> &'static str {
    if cfg!(target_os = "macos") {
        LAUNCHD_LABEL
    } else if cfg!(target_os = "linux") {
        SYSTEMD_UNIT
    } else {
        "zeron"
    }
}

/// The engine's data directory when `ZERON_DATA_DIR` is unset. This must not
/// migrate or create anything; the `zeron` binary does that on its own path.
fn default_engine_data_dir(home: &Path) -> PathBuf {
    if cfg!(windows) { home.join("AppData").join("Local").join("Zeron") } else { home.join(".zeron") }
}

/// Where `zeron daemon` writes its unit for a person whose home is `home`
/// (`config`: `XDG_CONFIG_HOME`, for systemd); none where it installs none.
pub(crate) fn unit_path(home: &Path, config: Option<&Path>) -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        let _ = config;
        Some(home.join("Library/LaunchAgents").join(format!("{LAUNCHD_LABEL}.plist")))
    } else if cfg!(target_os = "linux") {
        let config = config.map(Path::to_path_buf).unwrap_or_else(|| home.join(".config"));
        Some(config.join("systemd/user").join(SYSTEMD_UNIT))
    } else {
        let _ = (home, config);
        None
    }
}

/// Whether the installed launchd plist or systemd user unit names this data
/// dir. A unit for a different directory does not count, so a development
/// checkout can still run its own engine beside an installed device daemon.
pub(crate) fn device_daemon_installed_for(system: &dyn System, data_dir: &Path) -> bool {
    let Some(text) = system.unit() else {
        return false;
    };
    let Some(home) = system.home().filter(|path| !path.as_os_str().is_empty()) else {
        return false;
    };
    daemon_unit_covers(&text, data_dir, &default_engine_data_dir(&home), &home)
}

/// Data dir declared by a daemon unit file. `DefaultOnly` means the file
/// exists but does not set `ZERON_DATA_DIR`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum DaemonDataDir {
    Explicit(String),
    DefaultOnly,
}

fn daemon_unit_data_dir(text: &str) -> DaemonDataDir {
    // A plist (launchd) and a systemd unit spell the variable differently.
    let value = if text.contains("<plist") || text.contains("<key>") {
        plist_string_value(text, "ZERON_DATA_DIR")
    } else {
        systemd_environment_value(text, "ZERON_DATA_DIR")
    };
    match value {
        Some(value) if !value.is_empty() => DaemonDataDir::Explicit(value),
        _ => DaemonDataDir::DefaultOnly,
    }
}

/// True when `text` is a unit installed for `data_dir`. `default_data_dir`
/// is where the engine stores data with `ZERON_DATA_DIR` unset. `home`
/// expands a leading `~`.
pub(crate) fn daemon_unit_covers(text: &str, data_dir: &Path, default_data_dir: &Path, home: &Path) -> bool {
    let named = match daemon_unit_data_dir(text) {
        DaemonDataDir::Explicit(raw) => expand_leading_tilde(&raw, home),
        DaemonDataDir::DefaultOnly => default_data_dir.to_path_buf(),
    };
    same_data_dir(&named, data_dir)
}

fn expand_leading_tilde(raw: &str, home: &Path) -> PathBuf {
    let raw = raw.trim();
    if raw == "~" {
        home.to_path_buf()
    } else if let Some(rest) = raw.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(raw)
    }
}

/// Compare two directories after canonicalizing. A missing leaf still
/// matches when the existing ancestors canonicalize to the same path (`/var`
/// and `/private/var` on macOS).
fn same_data_dir(a: &Path, b: &Path) -> bool {
    canonical_dir(a) == canonical_dir(b)
}

fn canonical_dir(path: &Path) -> PathBuf {
    if path.as_os_str().is_empty() {
        return PathBuf::new();
    }
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    let mut rest = Vec::new();
    let mut cursor = path.to_path_buf();
    while !cursor.as_os_str().is_empty() {
        let Some(name) = cursor.file_name().map(|name| name.to_os_string()) else {
            break;
        };
        rest.push(name);
        if !cursor.pop() {
            break;
        }
        if let Ok(canon) = std::fs::canonicalize(&cursor) {
            let mut out = canon;
            for part in rest.iter().rev() {
                out.push(part);
            }
            return out;
        }
    }
    path.to_path_buf()
}

pub(crate) fn plist_string_value(text: &str, key: &str) -> Option<String> {
    let needle = format!("<key>{key}</key>");
    let idx = text.find(&needle)?;
    let after = &text[idx + needle.len()..];
    let start = after.find("<string>")? + "<string>".len();
    let end = after[start..].find("</string>")?;
    Some(xml_unescape(after[start..start + end].trim()))
}

fn xml_unescape(input: &str) -> String {
    input
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

pub(crate) fn systemd_environment_value(text: &str, key: &str) -> Option<String> {
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let Some(rest) = line.strip_prefix("Environment=") else {
            continue;
        };
        if let Some(value) = systemd_assignment(rest, key) {
            return Some(value);
        }
    }
    None
}

fn systemd_assignment(mut rest: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    while !rest.is_empty() {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        let (token, next) = if rest.starts_with('"') {
            parse_systemd_quoted(rest)?
        } else {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            (systemd_unescape(&rest[..end]), &rest[end..])
        };
        if let Some(value) = token.strip_prefix(&prefix) {
            return Some(value.to_string());
        }
        rest = next;
    }
    None
}

/// `rest` starts at the opening quote. Returns the unescaped value and the
/// remainder after the closing quote.
fn parse_systemd_quoted(rest: &str) -> Option<(String, &str)> {
    let mut out = String::new();
    let mut chars = rest.char_indices().skip(1);
    while let Some((index, ch)) = chars.next() {
        match ch {
            '\\' => {
                if let Some((_, escaped)) = chars.next() {
                    out.push(escaped);
                }
            }
            '"' => return Some((out, &rest[index + ch.len_utf8()..])),
            _ => out.push(ch),
        }
    }
    None
}

fn systemd_unescape(input: &str) -> String {
    let mut out = String::new();
    let mut chars = input.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

pub(crate) fn classify_lock_holder(system: &dyn System, data_dir: &Path) -> LockHolder {
    let Some(stamp) = system.lock_stamp(data_dir) else {
        return LockHolder::None;
    };
    let Some(pid) = parse_lock_pid(&stamp) else {
        // The lock is held, but the stamp is missing or not a pid.
        return LockHolder::Other;
    };
    if process_environ_is_managed(system, pid) { LockHolder::Managed } else { LockHolder::Other }
}

fn parse_lock_pid(stamp: &str) -> Option<u32> {
    stamp.trim().parse::<u32>().ok().filter(|pid| *pid > 0)
}

fn managed_lock_pid(system: &dyn System, data_dir: &Path) -> Option<u32> {
    let pid = parse_lock_pid(&system.lock_stamp(data_dir)?)?;
    process_environ_is_managed(system, pid).then_some(pid)
}

/// True only when this pid's environment contains `ZERON_MANAGED_ENGINE=1`.
/// Anything that can't be read is false: the caller must not signal it.
pub(crate) fn process_environ_is_managed(system: &dyn System, pid: u32) -> bool {
    system.environ(pid).is_some_and(|bytes| environ_is_managed_engine(&bytes))
}

/// The envp section of a `KERN_PROCARGS2` buffer: native-endian argc, the
/// exec path, NUL padding, argc argument strings, then NUL-separated
/// `KEY=VALUE`.
#[cfg(any(test, target_os = "macos"))]
fn procargs2_environ(buffer: &[u8]) -> Option<Vec<u8>> {
    let argc = i32::from_ne_bytes(buffer.get(..4)?.try_into().ok()?);
    if !(0..=4096).contains(&argc) {
        return None;
    }
    let rest = buffer.get(4..)?;
    // To the exec path's terminating NUL, then past the padding before argv.
    let rest = &rest[rest.iter().position(|byte| *byte == 0)?..];
    let rest = &rest[rest.iter().position(|byte| *byte != 0).unwrap_or(rest.len())..];
    let mut entries = rest.split(|byte| *byte == 0);
    for _ in 0..argc {
        entries.next()?;
    }
    let mut environment = Vec::new();
    for entry in entries.take_while(|entry| !entry.is_empty()) {
        environment.extend_from_slice(entry);
        environment.push(0);
    }
    if environment.is_empty() {
        return None;
    }
    Some(environment)
}

/// Environment strings from `sysctl(KERN_PROCARGS2)`, NUL-separated like
/// Linux's `/proc/<pid>/environ`. None when the kernel does not expose them
/// (platform binaries, another user's process) or the pid is gone.
///
/// The buffer is `KERN_ARGMAX` long, the read `crates/preview` uses for `ps
/// -E`: the size query for `KERN_PROCARGS2` can come back short of the
/// environment. (`ps eww` reads the same buffer and, on current macOS, then
/// leaves the environment out, so it isn't asked.)
#[cfg(target_os = "macos")]
pub(crate) fn macos_procargs_environ(pid: u32) -> Option<Vec<u8>> {
    let mut argmax: libc::c_int = 0;
    let mut size = std::mem::size_of::<libc::c_int>();
    let mut mib = [libc::CTL_KERN, libc::KERN_ARGMAX];
    // SAFETY: `mib` names a c_int, and `argmax` and `size` are that long.
    let read = unsafe {
        libc::sysctl(mib.as_mut_ptr(), 2, (&raw mut argmax).cast(), &mut size, std::ptr::null_mut(), 0)
    };
    if read != 0 || argmax <= 0 {
        return None;
    }
    let mut buffer = vec![0u8; argmax as usize];
    let mut size = buffer.len();
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as libc::c_int];
    // SAFETY: the kernel writes at most `size` bytes into `buffer`, and says
    // in `size` how many it wrote.
    let read = unsafe { libc::sysctl(mib.as_mut_ptr(), 3, buffer.as_mut_ptr().cast(), &mut size, std::ptr::null_mut(), 0) };
    if read != 0 {
        return None;
    }
    buffer.truncate(size);
    procargs2_environ(&buffer)
}

/// True when `environ` sets `ZERON_MANAGED_ENGINE=1`.
///
/// Accepts either form a reader produces: NUL-separated `/proc/<pid>/environ`
/// (and the KERN_PROCARGS2 region) or the whitespace-separated environment
/// tail of `ps eww`. A token has to be exactly that assignment, so `=10` and
/// a longer name do not count.
fn environ_is_managed_engine(environ: &[u8]) -> bool {
    const MARKER: &[u8] = b"ZERON_MANAGED_ENGINE=1";
    debug_assert!(MARKER.starts_with(zeron_launch::MANAGED_ENV.as_bytes()));
    environ.split(|byte| *byte == 0 || byte.is_ascii_whitespace()).any(|token| token == MARKER)
}

/// `Some(true)` when this pid still holds the lock, `Some(false)` when the
/// holder is someone else, None when nothing holds it.
fn lock_still_held_by(system: &dyn System, data_dir: &Path, pid: u32) -> Option<bool> {
    let stamp = system.lock_stamp(data_dir)?;
    Some(parse_lock_pid(&stamp) == Some(pid))
}

/// SIGTERM the managed engine, then SIGKILL if that same pid is still the
/// lock holder after a few seconds. Never signals a pid that hasn't just
/// been proved to be the managed engine.
fn stop_managed_engine(system: &dyn System, data_dir: &Path, pid: u32) {
    if managed_lock_pid(system, data_dir) != Some(pid) {
        return;
    }
    eprintln!(
        "zeron-zgx: engine: stopping the app's own engine (pid {pid}) so the device engine can take {}",
        data_dir.display()
    );
    system.signal(pid, SIGTERM);
    if gone_within(system, data_dir, pid, STOP_GRACE) {
        return;
    }
    // The file can still name this pid after it has been reused. Kill only
    // when the environment still proves it is the managed engine.
    if managed_lock_pid(system, data_dir) == Some(pid) {
        eprintln!("zeron-zgx: engine: the app's own engine (pid {pid}) didn't stop when asked; killing it");
        system.signal(pid, SIGKILL);
        gone_within(system, data_dir, pid, KILL_GRACE);
    }
}

/// Whether `pid` let go of the lock within `wait`.
fn gone_within(system: &dyn System, data_dir: &Path, pid: u32, wait: Duration) -> bool {
    let until = system.now() + wait;
    loop {
        if lock_still_held_by(system, data_dir, pid) != Some(true) {
            return true;
        }
        if system.now() >= until {
            return false;
        }
        system.sleep(STOP_POLL);
    }
}

/// What a look at the device's engine came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Look {
    /// The device engine's port can be dialled: it's serving, or on its way.
    Dial,
    /// An app-started engine still holds the data dir. It isn't dialled (it
    /// would be attached to and kept); looked at again shortly.
    Hold,
}

#[derive(Default)]
struct State {
    /// When the installed job was last started from here.
    kickstarted: Option<Instant>,
    /// Since when its engine has been waited for (none while it serves).
    waiting: Option<Instant>,
    said_timeout: bool,
}

/// The hand-off to an installed device daemon, for one app.
#[derive(Clone)]
pub(crate) struct Handoff {
    system: Arc<dyn System>,
    /// One look at a time: the launch's and the supervisor's never start
    /// the job, or signal an engine, twice.
    state: Arc<Mutex<State>>,
}

impl Handoff {
    pub(crate) fn new(system: Arc<dyn System>) -> Self {
        Self { system, state: Arc::default() }
    }

    /// Whether `zeron daemon` is installed for `data_dir`. Reads the unit
    /// file, nothing more.
    pub(crate) fn installed(&self, data_dir: &Path) -> bool {
        device_daemon_installed_for(&*self.system, data_dir)
    }

    /// One look at an installed daemon's engine, acting on what it finds
    /// (see the module). It waits for an engine it stops (a few seconds), so
    /// it is not for the interface's thread.
    pub(crate) fn look(&self, data_dir: &Path, port: u16) -> Look {
        let system = &*self.system;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut stopped = false;
        loop {
            let holder = classify_lock_holder(system, data_dir);
            let serving = system.port_accepts(port);
            match startup_step(true, serving, holder) {
                // (Stopped once a look: one that holds on is left for the
                // next, and meanwhile isn't dialled.)
                StartupStep::StopManaged if stopped => return Look::Hold,
                StartupStep::StopManaged => {
                    stopped = true;
                    if let Some(pid) = managed_lock_pid(system, data_dir) {
                        stop_managed_engine(system, data_dir, pid);
                    }
                }
                StartupStep::Attach => {
                    *state = State { kickstarted: state.kickstarted, ..State::default() };
                    return Look::Dial;
                }
                StartupStep::KickstartOnce => {
                    self.awaited(&mut state, data_dir);
                    let now = system.now();
                    if state.kickstarted.is_none_or(|at| now.saturating_duration_since(at) >= WAIT) {
                        state.kickstarted = Some(now);
                        system.kickstart();
                    }
                    return Look::Dial;
                }
                StartupStep::Wait => {
                    self.awaited(&mut state, data_dir);
                    return Look::Dial;
                }
                // (`startup_step` never says it while a device daemon is
                // installed; the app's own engine isn't this module's to
                // start either way.)
                StartupStep::StartOwn => return Look::Dial,
            }
        }
    }

    /// The device engine isn't serving: said once as the wait starts, and
    /// once more when it has gone on past [`WAIT`].
    fn awaited(&self, state: &mut State, data_dir: &Path) {
        let now = self.system.now();
        match state.waiting {
            None => {
                state.waiting = Some(now);
                eprintln!("zeron-zgx: engine: waiting for the device engine ({}) on {}", daemon_name(), data_dir.display());
            }
            Some(since) if !state.said_timeout && now.saturating_duration_since(since) >= WAIT => {
                state.said_timeout = true;
                eprintln!(
                    "zeron-zgx: engine: timed out waiting for the device engine {} on {}; still trying",
                    daemon_name(),
                    data_dir.display()
                );
            }
            Some(_) => {}
        }
    }
}

/// This machine, for the app. Tests get one that finds no daemon and
/// refuses to act ([`tests::Untouched`]): they run beside a real
/// `sh.zeron.app`.
#[cfg(not(test))]
pub(crate) fn os() -> Arc<dyn System> {
    Arc::new(Os)
}

#[cfg(test)]
pub(crate) fn os() -> Arc<dyn System> {
    Arc::new(tests::Untouched)
}

#[cfg(not(test))]
struct Os;

#[cfg(not(test))]
impl System for Os {
    fn unit(&self) -> Option<String> {
        let home = self.home()?;
        let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
        std::fs::read_to_string(unit_path(&home, config.as_deref())?).ok()
    }

    fn home(&self) -> Option<PathBuf> {
        std::env::var_os("HOME").map(PathBuf::from)
    }

    fn lock_stamp(&self, data_dir: &Path) -> Option<String> {
        lock_stamp(data_dir)
    }

    fn environ(&self, pid: u32) -> Option<Vec<u8>> {
        #[cfg(target_os = "macos")]
        {
            macos_procargs_environ(pid)
        }
        #[cfg(target_os = "linux")]
        {
            std::fs::read(format!("/proc/{pid}/environ")).ok()
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = pid;
            None
        }
    }

    fn signal(&self, pid: u32, signal: i32) {
        #[cfg(unix)]
        if let Ok(pid) = libc::pid_t::try_from(pid)
            && pid > 0
        {
            // SAFETY: a plain kill(2) of one pid (never 0 or a group).
            unsafe { libc::kill(pid, signal) };
        }
        #[cfg(not(unix))]
        let _ = (pid, signal);
    }

    fn kickstart(&self) {
        let ran = |program: &str, args: &[&str]| {
            let what = format!("{program} {}", args.join(" "));
            match std::process::Command::new(program).args(args).stdin(std::process::Stdio::null()).output() {
                Ok(output) if output.status.success() => eprintln!("zeron-zgx: engine: started the device engine ({what})"),
                Ok(output) => eprintln!(
                    "zeron-zgx: engine: `{what}` failed ({}): {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr).trim()
                ),
                Err(error) => eprintln!("zeron-zgx: engine: couldn't run `{what}`: {error}"),
            }
        };
        #[cfg(target_os = "macos")]
        {
            // SAFETY: getuid has no failure mode.
            let uid = unsafe { libc::getuid() };
            // No `-k`: an engine already coming up isn't killed.
            ran("launchctl", &["kickstart", &format!("gui/{uid}/{LAUNCHD_LABEL}")]);
        }
        #[cfg(target_os = "linux")]
        ran("systemctl", &["--user", "start", SYSTEMD_UNIT]);
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let _ = ran;
    }

    fn port_accepts(&self, port: u16) -> bool {
        port != 0
            && std::net::TcpStream::connect_timeout(&std::net::SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_millis(500))
                .is_ok()
    }

    fn now(&self) -> Instant {
        Instant::now()
    }

    fn sleep(&self, wait: Duration) {
        std::thread::sleep(wait);
    }
}

/// What `engine.lock` in `data_dir` says, while an engine holds it
/// (crates/engine's `InstanceLock::holder`, which this app doesn't link):
/// the holder's pid, or "unknown".
pub(crate) fn lock_stamp(data_dir: &Path) -> Option<String> {
    if !zeron_launch::data_dir_held(data_dir) {
        return None;
    }
    let stamp = std::fs::read_to_string(data_dir.join("engine.lock")).unwrap_or_default();
    let stamp = stamp.trim();
    Some(if stamp.is_empty() { "unknown".to_owned() } else { stamp.to_owned() })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::HashMap;

    /// The app's own in tests: no daemon found, and nothing acted on. A test
    /// that wants a daemon gives its own [`Fake`].
    pub(crate) struct Untouched;

    impl System for Untouched {
        fn unit(&self) -> Option<String> {
            None
        }
        fn home(&self) -> Option<PathBuf> {
            None
        }
        fn lock_stamp(&self, _: &Path) -> Option<String> {
            None
        }
        fn environ(&self, _: u32) -> Option<Vec<u8>> {
            None
        }
        fn signal(&self, pid: u32, signal: i32) {
            panic!("a test signalled a real process ({pid}, {signal})");
        }
        fn kickstart(&self) {
            panic!("a test started the real device daemon");
        }
        fn port_accepts(&self, _: u16) -> bool {
            false
        }
        fn now(&self) -> Instant {
            Instant::now()
        }
        fn sleep(&self, _: Duration) {}
    }

    /// A machine made up for a test: its unit file, who holds the lock,
    /// what each pid's environment says, and what was done to it.
    #[derive(Default)]
    pub(crate) struct Machine {
        pub unit: Option<String>,
        pub home: PathBuf,
        /// The lock's stamp, while held.
        pub lock: Option<String>,
        pub environ: HashMap<u32, Vec<u8>>,
        pub serving: bool,
        /// Which signal makes a pid let go of the lock (and the port).
        pub dies_on: HashMap<u32, i32>,
        pub signals: Vec<(u32, i32)>,
        pub kickstarts: usize,
        /// What starting the job brings up: a pid with this environment,
        /// holding the lock (not serving until a test says so).
        pub job: Option<(u32, Vec<u8>)>,
        pub slept: Duration,
    }

    pub(crate) struct Fake {
        pub machine: Mutex<Machine>,
        started: Instant,
    }

    pub(crate) const MANAGED: &[u8] = b"ZERON_DATA_DIR=/Users/x/.zeron\0ZERON_MANAGED_ENGINE=1\0";
    pub(crate) const HEADLESS: &[u8] = b"ZERON_DATA_DIR=/Users/x/.zeron\0ZERON_EDGE_URL=https://zeron.example.dev\0";

    impl Fake {
        pub(crate) fn new(machine: Machine) -> Arc<Self> {
            Arc::new(Self { machine: Mutex::new(machine), started: Instant::now() })
        }

        /// A machine whose daemon is installed for `data_dir`.
        pub(crate) fn installed_for(data_dir: &Path) -> Arc<Self> {
            Self::new(Machine {
                unit: Some(format!("[Service]\nEnvironment=\"ZERON_DATA_DIR={}\"\nExecStart=/usr/bin/zeron headless\n", data_dir.display())),
                home: PathBuf::from("/Users/x"),
                ..Machine::default()
            })
        }

        pub(crate) fn with<R>(&self, change: impl FnOnce(&mut Machine) -> R) -> R {
            change(&mut self.machine.lock().unwrap())
        }

        /// A pid holding the lock with `environ`, serving or not.
        pub(crate) fn holds(&self, pid: u32, environ: &[u8], serving: bool) {
            self.with(|m| {
                m.lock = Some(pid.to_string());
                m.environ.insert(pid, environ.to_vec());
                m.serving = serving;
            });
        }
    }

    impl System for Fake {
        fn unit(&self) -> Option<String> {
            self.with(|m| m.unit.clone())
        }
        fn home(&self) -> Option<PathBuf> {
            Some(self.with(|m| m.home.clone()))
        }
        fn lock_stamp(&self, _: &Path) -> Option<String> {
            self.with(|m| m.lock.clone())
        }
        fn environ(&self, pid: u32) -> Option<Vec<u8>> {
            self.with(|m| m.environ.get(&pid).cloned())
        }
        fn signal(&self, pid: u32, signal: i32) {
            self.with(|m| {
                m.signals.push((pid, signal));
                if m.dies_on.get(&pid) == Some(&signal) && m.lock.as_deref() == Some(pid.to_string().as_str()) {
                    m.lock = None;
                    m.serving = false;
                    m.environ.remove(&pid);
                }
            });
        }
        fn kickstart(&self) {
            self.with(|m| {
                m.kickstarts += 1;
                if let Some((pid, environ)) = m.job.clone() {
                    m.lock = Some(pid.to_string());
                    m.environ.insert(pid, environ);
                }
            });
        }
        fn port_accepts(&self, _: u16) -> bool {
            self.with(|m| m.serving)
        }
        fn now(&self) -> Instant {
            self.started + self.with(|m| m.slept)
        }
        fn sleep(&self, wait: Duration) {
            self.with(|m| m.slept += wait);
        }
    }

    #[test]
    fn device_engine_wins() {
        use LockHolder::{Managed, None, Other};
        use StartupStep::{Attach, KickstartOnce, StartOwn, StopManaged, Wait};

        // Every installed-daemon input stays off the app's own engine.
        for holder in [None, Managed, Other] {
            for port_serves_engine in [false, true] {
                let step = startup_step(true, port_serves_engine, holder);
                assert_ne!(step, StartOwn, "installed daemon returned {step:?} (port={port_serves_engine}, holder={holder:?})");
            }
        }

        assert_eq!(startup_step(true, true, Managed), StopManaged, "a managed holder is stopped even when its port is open");
        assert_eq!(startup_step(true, false, Managed), StopManaged, "a managed holder is stopped when nothing is listening");
        assert_eq!(startup_step(true, true, Other), Attach, "a non-managed holder with the port up attaches");
        assert_eq!(startup_step(true, true, None), Attach);
        assert_eq!(startup_step(true, false, Other), Wait, "a device engine that already holds the lock is left alone");
        assert_eq!(startup_step(true, false, None), KickstartOnce);

        // No daemon: an engine serving is used as it is, whoever started it;
        // otherwise the app's own, by its own rules.
        assert_eq!(startup_step(false, true, Other), Attach);
        assert_eq!(startup_step(false, true, Managed), Attach);
        assert_eq!(startup_step(false, false, None), StartOwn);
        assert_eq!(startup_step(false, false, Other), StartOwn);
        assert_eq!(startup_step(false, false, Managed), StartOwn);
    }

    #[test]
    fn device_engine_wins_unit_data_dir_matches_only_this_directory() {
        let home = tempfile::tempdir().unwrap();
        let data = home.path().join(".zeron");
        let other = home.path().join("dev-data");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let missing = home.path().join("not-yet");

        let plist = |dir: &str| {
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>EnvironmentVariables</key>
	<dict>
		<key>ZERON_EDGE_URL</key>
		<string>https://zeron.example.dev</string>
		<key>ZERON_DATA_DIR</key>
		<string>{dir}</string>
	</dict>
	<key>Label</key><string>sh.zeron.app</string>
</dict>
</plist>
"#
            )
        };
        let plist_omitted = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>EnvironmentVariables</key><dict>
<key>ZERON_EDGE_URL</key><string>https://zeron.example.dev</string>
</dict>
</dict></plist>"#;

        assert!(daemon_unit_covers(&plist(&data.display().to_string()), &data, &data, home.path()));
        assert!(
            !daemon_unit_covers(&plist(&other.display().to_string()), &data, &data, home.path()),
            "a unit for a different data dir must not capture a dev checkout"
        );
        assert!(
            daemon_unit_covers(plist_omitted, &data, &data, home.path()),
            "an omitted ZERON_DATA_DIR applies to the default data dir"
        );
        assert!(!daemon_unit_covers(plist_omitted, &other, &data, home.path()));
        assert!(daemon_unit_covers(&plist("~/.zeron"), &data, &data, home.path()));
        assert!(!daemon_unit_covers(&plist("~/dev-data"), &data, &data, home.path()));
        assert!(daemon_unit_covers(&plist("~/dev-data"), &other, &data, home.path()));
        assert!(daemon_unit_covers(&plist("~/not-yet"), &missing, &data, home.path()));

        let unit = |dir: &str| {
            format!(
                "[Service]\nEnvironment=\"ZERON_EDGE_URL=https://zeron.example.dev\"\nEnvironment=\"ZERON_DATA_DIR={dir}\"\nExecStart=/usr/bin/zeron headless\n"
            )
        };
        let unit_omitted = "[Service]\nEnvironment=\"ZERON_EDGE_URL=https://zeron.example.dev\"\nExecStart=/usr/bin/zeron headless\n";
        assert!(daemon_unit_covers(&unit(&data.display().to_string()), &data, &data, home.path()));
        assert!(!daemon_unit_covers(&unit(&other.display().to_string()), &data, &data, home.path()));
        assert!(daemon_unit_covers(unit_omitted, &data, &data, home.path()));
        assert!(!daemon_unit_covers(unit_omitted, &other, &data, home.path()));
        assert!(daemon_unit_covers(&unit("~/.zeron"), &data, &data, home.path()));
        assert!(daemon_unit_covers(&unit("~/dev-data"), &other, &data, home.path()));
        // An escaped value round-trips, and a second assignment on the line counts.
        let escaped = format!(
            "[Service]\nEnvironment=\"ZERON_EDGE_URL=https://zeron.example.dev\" \"ZERON_DATA_DIR={}\"\n",
            data.display().to_string().replace('\\', "\\\\")
        );
        assert!(daemon_unit_covers(&escaped, &data, &data, home.path()));
    }

    #[test]
    fn a_unit_s_values_read_as_launchd_and_systemd_write_them() {
        let plist = "<dict><key>ZERON_EDGE_URL</key>\n\t<string>https://a.example/?x=1&amp;y=&lt;2&gt;</string><key>ZERON_DATA_DIR</key><string> /srv/zeron </string></dict>";
        assert_eq!(plist_string_value(plist, "ZERON_EDGE_URL").as_deref(), Some("https://a.example/?x=1&y=<2>"));
        assert_eq!(plist_string_value(plist, "ZERON_DATA_DIR").as_deref(), Some("/srv/zeron"));
        assert_eq!(plist_string_value(plist, "ZERON_IPC_PORT"), None);

        let unit = "[Service]\n# Environment=ZERON_DATA_DIR=/commented\n; Environment=ZERON_DATA_DIR=/also\nEnvironment=A=1 ZERON_DATA_DIR=/plain\nEnvironment=\"ZERON_EDGE_URL=https://b.example/a b\" \"Q=say \\\"hi\\\"\"\n";
        assert_eq!(systemd_environment_value(unit, "ZERON_DATA_DIR").as_deref(), Some("/plain"));
        assert_eq!(systemd_environment_value(unit, "ZERON_EDGE_URL").as_deref(), Some("https://b.example/a b"));
        assert_eq!(systemd_environment_value(unit, "Q").as_deref(), Some("say \"hi\""));
        assert_eq!(systemd_environment_value(unit, "DATA_DIR"), None);
    }

    #[test]
    fn device_engine_wins_environ_parser_accepts_only_the_managed_engine() {
        let managed_proc = b"ZERON_DATA_DIR=/home/x/.zeron\0ZERON_EDGE_URL=https://zeron.example.dev\0ZERON_MANAGED_ENGINE=1\0";
        assert!(environ_is_managed_engine(managed_proc));
        let managed_ps = b"  PID COMMAND\n42 /Applications/Zeron.app/Contents/MacOS/Zeron Engine ZERON_DATA_DIR=/Users/x/.zeron ZERON_MANAGED_ENGINE=1 ZERON_EDGE_URL=https://zeron.example.dev\n";
        assert!(environ_is_managed_engine(managed_ps));

        let headless = b"ZERON_DATA_DIR=/home/x/.zeron\0ZERON_EDGE_URL=https://zeron.example.dev\0";
        assert!(!environ_is_managed_engine(headless), "a headless engine with only ZERON_DATA_DIR and ZERON_EDGE_URL is not managed");
        let headless_ps = b"  PID COMMAND\n7 /usr/bin/zeron headless ZERON_DATA_DIR=/home/x/.zeron ZERON_EDGE_URL=https://zeron.example.dev\n";
        assert!(!environ_is_managed_engine(headless_ps));
        assert!(!environ_is_managed_engine(b"ZERON_MANAGED_ENGINE=10\0"));
        assert!(!environ_is_managed_engine(b"NOT_ZERON_MANAGED_ENGINE=1\0"));
        assert!(!environ_is_managed_engine(b""));
    }

    #[test]
    fn device_engine_wins_procargs_environ_keeps_the_managed_marker() {
        fn procargs(argc: i32, args: &[&[u8]], env: &[&[u8]]) -> Vec<u8> {
            let mut buf = Vec::new();
            buf.extend(argc.to_ne_bytes());
            buf.extend(b"/Applications/Zeron.app/Contents/MacOS/Zeron Engine\0\0\0");
            for arg in args {
                buf.extend_from_slice(arg);
                buf.push(0);
            }
            for entry in env {
                buf.extend_from_slice(entry);
                buf.push(0);
            }
            buf
        }

        let managed = procargs2_environ(&procargs(
            1,
            &[b"/Applications/Zeron.app/Contents/MacOS/Zeron Engine"],
            &[b"ZERON_MANAGED_ENGINE=1", b"ZERON_DATA_DIR=/tmp/z"],
        ))
        .expect("managed procargs");
        assert!(environ_is_managed_engine(&managed));

        let headless = procargs2_environ(&procargs(
            2,
            &[b"/usr/local/bin/zeron", b"headless"],
            &[b"ZERON_DATA_DIR=/home/x/.zeron", b"ZERON_EDGE_URL=https://zeron.example.dev"],
        ))
        .expect("headless procargs");
        assert!(!environ_is_managed_engine(&headless));
        assert!(procargs2_environ(&[]).is_none());
    }

    /// The kernel's own answer, for this test's process: the reader the app
    /// uses on a Mac gives its environment as `KEY=VALUE` entries, and says
    /// nothing of a pid that isn't there.
    #[cfg(target_os = "macos")]
    #[test]
    fn this_process_s_environment_reads_from_the_kernel() {
        let environ = macos_procargs_environ(std::process::id()).expect("this process's environment");
        assert!(environ.split(|b| *b == 0).any(|entry| entry.contains(&b'=')), "no KEY=VALUE in the kernel's copy");
        assert!(macos_procargs_environ(u32::MAX >> 1).is_none());
    }

    #[test]
    fn a_lock_holder_is_managed_only_when_its_environment_proves_it() {
        let dir = Path::new("/data");
        let fake = Fake::new(Machine::default());
        assert_eq!(classify_lock_holder(&*fake, dir), LockHolder::None);
        fake.holds(819, MANAGED, true);
        assert_eq!(classify_lock_holder(&*fake, dir), LockHolder::Managed);
        assert!(process_environ_is_managed(&*fake, 819));
        fake.holds(77, HEADLESS, true);
        assert_eq!(classify_lock_holder(&*fake, dir), LockHolder::Other);
        // Held by a pid whose environment can't be read, or by no pid at all.
        fake.with(|m| m.lock = Some("4242".into()));
        assert_eq!(classify_lock_holder(&*fake, dir), LockHolder::Other);
        assert!(!process_environ_is_managed(&*fake, 4242));
        for stamp in ["unknown", "", "0", "-3"] {
            fake.with(|m| m.lock = Some(stamp.into()));
            assert_eq!(classify_lock_holder(&*fake, dir), LockHolder::Other, "{stamp:?}");
        }
    }

    #[test]
    fn a_daemon_counts_only_where_its_unit_names_this_data_dir() {
        let home = tempfile::tempdir().unwrap();
        let data = home.path().join(".zeron");
        std::fs::create_dir_all(&data).unwrap();
        let fake = Fake::new(Machine { home: home.path().to_path_buf(), ..Machine::default() });
        let handoff = Handoff::new(fake.clone());
        assert!(!handoff.installed(&data), "no unit, no daemon");
        // A unit that names no data dir is the default one's.
        fake.with(|m| m.unit = Some("[Service]\nExecStart=/usr/bin/zeron headless\n".into()));
        assert!(handoff.installed(&data));
        assert!(!handoff.installed(&home.path().join(".zeron-staging")));
        fake.with(|m| m.unit = Some("[Service]\nEnvironment=ZERON_DATA_DIR=~/elsewhere\n".into()));
        assert!(!handoff.installed(&data));
        assert!(handoff.installed(&home.path().join("elsewhere")));
    }

    /// The unit is read from where `zeron daemon` writes it, under the home
    /// it's given (a made-up one here: never this machine's own).
    #[test]
    fn the_unit_is_looked_for_where_zeron_daemon_installs_it() {
        let home = Path::new("/Users/x");
        let path = unit_path(home, None);
        if cfg!(target_os = "macos") {
            assert_eq!(path, Some(home.join("Library/LaunchAgents/sh.zeron.app.plist")));
        } else if cfg!(target_os = "linux") {
            assert_eq!(path, Some(home.join(".config/systemd/user/zeron.service")));
            assert_eq!(unit_path(home, Some(Path::new("/etc/xdg"))), Some(PathBuf::from("/etc/xdg/systemd/user/zeron.service")));
        } else {
            assert_eq!(path, None);
        }
    }

    /// 2026-11-02: the app's own engine had the data dir and the port, and
    /// the device's exited behind it every 30 s. It is stopped (though it
    /// answers), the installed job is started once, and the port is dialled
    /// for the device's.
    #[test]
    fn an_app_started_engine_is_stopped_and_the_installed_job_started() {
        let dir = Path::new("/Users/x/.zeron");
        let fake = Fake::installed_for(dir);
        fake.holds(819, MANAGED, true);
        fake.with(|m| {
            m.dies_on.insert(819, SIGTERM);
            m.job = Some((900, HEADLESS.to_vec()));
        });
        let handoff = Handoff::new(fake.clone());
        assert!(handoff.installed(dir));

        assert_eq!(handoff.look(dir, 27654), Look::Dial);
        assert_eq!(fake.with(|m| m.signals.clone()), [(819, SIGTERM)]);
        assert_eq!(fake.with(|m| m.kickstarts), 1);
        // The device's engine holds the dir and isn't serving yet: left to
        // come up, not started again, never signalled.
        assert_eq!(handoff.look(dir, 27654), Look::Dial);
        assert_eq!(handoff.look(dir, 27654), Look::Dial);
        fake.with(|m| m.serving = true);
        assert_eq!(handoff.look(dir, 27654), Look::Dial);
        assert_eq!(fake.with(|m| m.signals.clone()), [(819, SIGTERM)]);
        assert_eq!(fake.with(|m| m.kickstarts), 1);
    }

    #[test]
    fn an_app_started_engine_that_stays_is_killed() {
        let dir = Path::new("/Users/x/.zeron");
        let fake = Fake::installed_for(dir);
        fake.holds(819, MANAGED, false);
        fake.with(|m| {
            m.dies_on.insert(819, SIGKILL);
        });
        let handoff = Handoff::new(fake.clone());
        assert_eq!(handoff.look(dir, 27654), Look::Dial);
        assert_eq!(fake.with(|m| m.signals.clone()), [(819, SIGTERM), (819, SIGKILL)]);
        assert!(fake.with(|m| m.slept) >= STOP_GRACE, "asked, and given its time, before it's killed");
        assert_eq!(fake.with(|m| m.kickstarts), 1, "then the installed job is started");
    }

    /// One that survives both isn't dialled (it would be kept): held, and
    /// looked at again.
    #[test]
    fn an_app_started_engine_that_survives_is_not_attached_to() {
        let dir = Path::new("/Users/x/.zeron");
        let fake = Fake::installed_for(dir);
        fake.holds(819, MANAGED, true);
        let handoff = Handoff::new(fake.clone());
        assert_eq!(handoff.look(dir, 27654), Look::Hold);
        assert_eq!(fake.with(|m| m.kickstarts), 0);
        assert!(fake.with(|m| m.signals.iter().all(|(pid, _)| *pid == 819)));
    }

    /// The lock's file can still name a pid after it's gone and its number
    /// reused: only one whose environment still says it's the app's engine
    /// is killed.
    #[test]
    fn a_pid_that_stops_being_the_app_s_engine_is_not_killed() {
        let dir = Path::new("/Users/x/.zeron");
        let fake = Fake::installed_for(dir);
        fake.holds(819, MANAGED, false);
        struct Reused(Arc<Fake>);
        impl System for Reused {
            fn unit(&self) -> Option<String> {
                self.0.unit()
            }
            fn home(&self) -> Option<PathBuf> {
                self.0.home()
            }
            fn lock_stamp(&self, dir: &Path) -> Option<String> {
                self.0.lock_stamp(dir)
            }
            fn environ(&self, pid: u32) -> Option<Vec<u8>> {
                self.0.environ(pid)
            }
            fn signal(&self, pid: u32, signal: i32) {
                self.0.signal(pid, signal);
                // Asked to stop, it went; its pid is someone else's now.
                self.0.with(|m| m.environ.insert(pid, HEADLESS.to_vec()));
            }
            fn kickstart(&self) {
                self.0.kickstart();
            }
            fn port_accepts(&self, port: u16) -> bool {
                self.0.port_accepts(port)
            }
            fn now(&self) -> Instant {
                self.0.now()
            }
            fn sleep(&self, wait: Duration) {
                self.0.sleep(wait);
            }
        }
        let handoff = Handoff::new(Arc::new(Reused(fake.clone())));
        assert_eq!(handoff.look(dir, 27654), Look::Dial);
        assert_eq!(fake.with(|m| m.signals.clone()), [(819, SIGTERM)], "no SIGKILL for a pid no longer proved managed");
    }

    /// The device's own engine, or anything not proved to be the app's, is
    /// never signalled, and the job isn't started over it.
    #[test]
    fn nothing_but_an_app_started_engine_is_ever_signalled() {
        let dir = Path::new("/Users/x/.zeron");
        for (stamp, environ) in [("77", Some(HEADLESS)), ("78", None), ("unknown", None)] {
            for serving in [false, true] {
                let fake = Fake::installed_for(dir);
                fake.with(|m| {
                    m.lock = Some(stamp.into());
                    if let (Ok(pid), Some(environ)) = (stamp.parse(), environ) {
                        m.environ.insert(pid, environ.to_vec());
                    }
                    m.serving = serving;
                });
                let handoff = Handoff::new(fake.clone());
                assert_eq!(handoff.look(dir, 27654), Look::Dial);
                assert!(fake.with(|m| m.signals.is_empty()), "{stamp} signalled");
                assert_eq!(fake.with(|m| m.kickstarts), 0, "{stamp}: the job started over a holder");
            }
        }
    }

    /// Nothing listening and the dir free: the job is started once, and
    /// again only once a whole wait has gone by with nothing there.
    #[test]
    fn the_installed_job_is_started_once_per_wait() {
        let dir = Path::new("/Users/x/.zeron");
        let fake = Fake::installed_for(dir);
        let handoff = Handoff::new(fake.clone());
        for _ in 0..5 {
            assert_eq!(handoff.look(dir, 27654), Look::Dial);
            fake.sleep(Duration::from_secs(10));
        }
        assert_eq!(fake.with(|m| m.kickstarts), 1);
        fake.sleep(WAIT);
        assert_eq!(handoff.look(dir, 27654), Look::Dial);
        assert_eq!(fake.with(|m| m.kickstarts), 2);
        assert!(fake.with(|m| m.signals.is_empty()));
    }

    /// Looks from two threads (the launch's and the supervisor's) are one
    /// at a time: one start between them.
    #[test]
    fn two_looks_at_once_start_the_job_once() {
        let dir = Path::new("/Users/x/.zeron");
        let fake = Fake::installed_for(dir);
        let handoff = Handoff::new(fake.clone());
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let handoff = handoff.clone();
                std::thread::spawn(move || handoff.look(dir, 27654))
            })
            .collect();
        for thread in threads {
            assert_eq!(thread.join().unwrap(), Look::Dial);
        }
        assert_eq!(fake.with(|m| m.kickstarts), 1);
    }

    /// The lock's stamp, read from a data dir of the test's own: none while
    /// nothing holds it, the holder's pid while something does.
    #[cfg(unix)]
    #[test]
    fn the_lock_s_stamp_is_read_only_while_it_is_held() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(lock_stamp(dir.path()), None, "no lock file");
        let path = dir.path().join("engine.lock");
        std::fs::write(&path, "819").unwrap();
        assert_eq!(lock_stamp(dir.path()), None, "a stamp left behind by an engine that's gone");
        let lock = std::fs::File::options().read(true).write(true).open(&path).unwrap();
        lock.try_lock().unwrap();
        assert_eq!(lock_stamp(dir.path()).as_deref(), Some("819"));
        std::fs::write(&path, "").unwrap();
        assert_eq!(lock_stamp(dir.path()).as_deref(), Some("unknown"));
        lock.unlock().unwrap();
        assert_eq!(lock_stamp(dir.path()), None);
    }

    /// The app's own machine in tests finds no daemon anywhere, so nothing
    /// in a test run looks at, starts or signals the real one.
    #[test]
    fn tests_never_see_this_machine_s_daemon() {
        let handoff = Handoff::new(os());
        for dir in ["/Users/x/.zeron", "/tmp/z"] {
            assert!(!handoff.installed(Path::new(dir)));
        }
        if let Some(home) = std::env::var_os("HOME") {
            assert!(!handoff.installed(&Path::new(&home).join(".zeron")));
        }
    }
}

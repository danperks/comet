//! `CGConfigureDisplayMirrorOfDisplay`, for the login session.
//!
//! Observed on macOS 26 with a virtual display as the master:
//!
//! - The monitor becomes a hardware mirror and switches to the master's mode
//!   (a 640 x 1244 pt display at 2x puts a 3440 x 1440 monitor at 1280 x 2488,
//!   letterboxed). The master becomes the main display, with the menu bar and
//!   Dock, and the active display list holds only it.
//! - Mirroring and reverting each settle within about a second, and the
//!   monitor comes back in its own mode.
//! - If the process that owns the virtual display configures the mirror
//!   itself, the window server keeps that display after it is released, until
//!   the process exits, and no new virtual display comes online meanwhile. A
//!   run loop on any thread does not help. Configured from another process,
//!   the display goes as soon as it is released. So the configuration is
//!   applied by a short-lived `osascript` (JXA calls the same public
//!   functions), and only read back here.
//! - When the owning process dies mid-mirror its display goes with it, and
//!   the monitor is back in its own mode within half a second.

use std::{
    io::Read,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use core_graphics::display::{CGDisplay, kCGNullDirectDisplayID};

use super::macos_virtual_display::is_zeron_display;
use super::{CaptureError, Result};

const OSASCRIPT: &str = "/usr/bin/osascript";
/// `run(physical, master)`: `physical` mirrors `master`, or nothing for 0,
/// with `kCGConfigureForSession` (1). A refused step cancels the whole
/// configuration.
const CONFIGURE_SCRIPT: &str = "ObjC.import('CoreGraphics');\
    function run(argv) {\
      var config = Ref();\
      var err = $.CGBeginDisplayConfiguration(config);\
      if (err !== 0) throw new Error('begin a display configuration (error ' + err + ')');\
      err = $.CGConfigureDisplayMirrorOfDisplay(config[0], parseInt(argv[0], 10), parseInt(argv[1], 10));\
      if (err !== 0) {\
        $.CGCancelDisplayConfiguration(config[0]);\
        throw new Error('configure the mirror (error ' + err + ')');\
      }\
      err = $.CGCompleteDisplayConfiguration(config[0], 1);\
      if (err !== 0) throw new Error('apply the mirror (error ' + err + ')');\
    }";
const HELPER_TIMEOUT: Duration = Duration::from_secs(10);
const SETTLE_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(20);
const MAX_DISPLAYS: u32 = 32;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGGetOnlineDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
}

/// Every display attached, mirrored or not. Active-only lists drop the
/// monitors that mirror.
fn online_displays() -> Vec<u32> {
    let mut ids = vec![0_u32; MAX_DISPLAYS as usize];
    let mut count = 0_u32;
    // SAFETY: the buffer holds `MAX_DISPLAYS` ids and the call writes at most
    // that many, reporting how many in `count`.
    let status = unsafe { CGGetOnlineDisplayList(MAX_DISPLAYS, ids.as_mut_ptr(), &raw mut count) };
    if status != 0 {
        return Vec::new();
    }
    ids.truncate(count as usize);
    ids
}

pub(super) fn mirror_target_display(requested: Option<u32>) -> Option<u32> {
    let monitors: Vec<u32> = online_displays()
        .into_iter()
        .filter(|&id| !is_zeron_display(id))
        .collect();
    if let Some(requested) = requested.filter(|id| monitors.contains(id)) {
        return Some(requested);
    }
    // While a monitor mirrors a share's display, that display is the main one.
    let main = CGDisplay::main().id;
    monitors
        .iter()
        .copied()
        .find(|&id| id == main || CGDisplay::new(id).mirrors_display() == main)
        .or_else(|| monitors.first().copied())
}

pub(super) fn mirror_display(physical: u32, master: u32) -> Result<()> {
    configure(physical, master)?;
    if wait_until(|| mirrored_display(physical) == Some(master)) {
        Ok(())
    } else {
        Err(CaptureError::Capture(format!(
            "display {physical} did not start mirroring display {master}"
        )))
    }
}

pub(super) fn unmirror_display(physical: u32) -> Result<()> {
    if mirrored_display(physical).is_none() {
        return Ok(());
    }
    configure(physical, kCGNullDirectDisplayID)?;
    if wait_until(|| mirrored_display(physical).is_none()) {
        Ok(())
    } else {
        Err(CaptureError::Capture(format!(
            "display {physical} is still mirroring"
        )))
    }
}

pub(super) fn mirrored_display(physical: u32) -> Option<u32> {
    let master = CGDisplay::new(physical).mirrors_display();
    (master != kCGNullDirectDisplayID).then_some(master)
}

/// One configuration: `physical` mirrors `master` (or nothing, for the null
/// display), until the user logs out at the latest. Applied from a helper
/// process; see the module docs.
fn configure(physical: u32, master: u32) -> Result<()> {
    let mut helper = Command::new(OSASCRIPT)
        .args(["-l", "JavaScript", "-e", CONFIGURE_SCRIPT])
        .arg(physical.to_string())
        .arg(master.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| CaptureError::Capture(format!("could not run {OSASCRIPT}: {err}")))?;
    let deadline = Instant::now() + HELPER_TIMEOUT;
    let status = loop {
        match helper.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(POLL_INTERVAL),
            Ok(None) => {
                let _ = helper.kill();
                let _ = helper.wait();
                return Err(CaptureError::Capture(
                    "the display configuration timed out".to_owned(),
                ));
            }
            Err(err) => return Err(CaptureError::Capture(err.to_string())),
        }
    };
    if status.success() {
        return Ok(());
    }
    let mut stderr = String::new();
    if let Some(mut pipe) = helper.stderr.take() {
        let _ = pipe.read_to_string(&mut stderr);
    }
    Err(CaptureError::Capture(format!(
        "the window server would not mirror display {physical}: {}",
        stderr.trim()
    )))
}

fn wait_until(mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + SETTLE_TIMEOUT;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(POLL_INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    use super::*;
    use crate::macos_virtual_display::PlatformVirtualDisplay;
    use crate::virtual_display::VirtualDisplaySpec;

    /// What a monitor looks like when nothing has touched it.
    #[derive(Debug, PartialEq)]
    struct Monitor {
        main: u32,
        active: Vec<u32>,
        online: Vec<u32>,
        mirrors: u32,
        bounds: (i64, i64, i64, i64),
        pixels: (u64, u64),
    }

    // Display bounds are whole points.
    #[allow(clippy::cast_possible_truncation)]
    fn monitor(physical: u32) -> Monitor {
        let display = CGDisplay::new(physical);
        let bounds = display.bounds();
        Monitor {
            main: CGDisplay::main().id,
            active: CGDisplay::active_displays().expect("active displays"),
            online: online_displays(),
            mirrors: display.mirrors_display(),
            bounds: (
                bounds.origin.x as i64,
                bounds.origin.y as i64,
                bounds.size.width as i64,
                bounds.size.height as i64,
            ),
            pixels: (display.pixels_wide(), display.pixels_high()),
        }
    }

    /// Reverts the monitor however the test ends, panics included.
    struct Revert(u32);

    impl Drop for Revert {
        fn drop(&mut self) {
            if let Err(err) = unmirror_display(self.0) {
                eprintln!("revert of display {} failed: {err}", self.0);
            }
        }
    }

    fn assert_back_to(physical: u32, before: &Monitor) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let now = monitor(physical);
            if &now == before {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "display {physical} is {now:?}, was {before:?}"
            );
            thread::sleep(Duration::from_millis(100));
        }
    }

    /// Points this Mac's main monitor at a phone-shaped display, follows a
    /// rotation, and puts it back. Run only when asked:
    /// `cargo test -p zeron-capture fitted_mirror -- --ignored --nocapture`.
    #[test]
    #[ignore = "mirrors this machine's monitor onto a virtual display"]
    fn fitted_mirror_takes_over_the_monitor_and_gives_it_back() {
        let physical = mirror_target_display(None).expect("a monitor to mirror");
        let before = monitor(physical);
        println!("before: {before:?}");
        assert_eq!(before.mirrors, 0, "the monitor already mirrors something");
        let _revert = Revert(physical);

        for (view_width, view_height) in [(402, 781), (750, 381)] {
            let spec = VirtualDisplaySpec::for_view(view_width, view_height);
            let display = PlatformVirtualDisplay::create(spec).expect("virtual display");
            let id = display.display_id();
            let started = Instant::now();
            mirror_display(physical, id).expect("mirror");
            println!(
                "view {view_width}x{view_height}: display {id} mirrored after {:?}; {:?}; display bounds {:?}",
                started.elapsed(),
                monitor(physical),
                CGDisplay::new(id).bounds(),
            );
            assert_eq!(mirrored_display(physical), Some(id));
            assert_eq!(mirror_target_display(None), Some(physical));
            thread::sleep(Duration::from_secs(2));

            let started = Instant::now();
            unmirror_display(physical).expect("unmirror");
            println!("  reverted after {:?}", started.elapsed());
            assert_eq!(mirrored_display(physical), None);
            drop(display);
        }
        assert_back_to(physical, &before);
        assert!(
            online_displays().iter().all(|&id| !is_zeron_display(id)),
            "a virtual display was left behind"
        );
    }

    const CHILD: &str = "ZERON_FITTED_MIRROR_CHILD";

    /// A process that dies (SIGKILL) while its display is mirrored leaves the
    /// monitor as it found it. Run only when asked:
    /// `cargo test -p zeron-capture fitted_mirror -- --ignored --nocapture`.
    #[test]
    #[ignore = "mirrors this machine's monitor onto a virtual display"]
    fn fitted_mirror_reverts_when_the_process_dies() {
        let physical = mirror_target_display(None).expect("a monitor to mirror");
        if std::env::var_os(CHILD).is_some() {
            let display = PlatformVirtualDisplay::create(VirtualDisplaySpec::for_view(402, 781))
                .expect("virtual display");
            mirror_display(physical, display.display_id()).expect("mirror");
            println!("MIRRORED {}", display.display_id());
            thread::sleep(Duration::from_secs(30));
            // Never reached when the parent does its job.
            let _ = unmirror_display(physical);
            return;
        }

        let before = monitor(physical);
        println!("before: {before:?}");
        assert_eq!(before.mirrors, 0, "the monitor already mirrors something");
        let _revert = Revert(physical);
        let mut child = Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "macos_display_mirror::tests::fitted_mirror_reverts_when_the_process_dies",
                "--exact",
                "--ignored",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .stdout(Stdio::piped())
            .spawn()
            .expect("child");
        let stdout = child.stdout.take().expect("stdout");
        let line = BufReader::new(stdout)
            .lines()
            .map_while(std::result::Result::ok)
            .find(|line| line.starts_with("MIRRORED"))
            .expect("the child mirrored");
        let id: u32 = line["MIRRORED ".len()..].parse().expect("display id");
        assert_eq!(mirrored_display(physical), Some(id));
        println!("child mirrored display {id}: {:?}", monitor(physical));

        child.kill().expect("SIGKILL the child");
        let killed = Instant::now();
        child.wait().expect("reap the child");
        let deadline = killed + Duration::from_secs(5);
        while (mirrored_display(physical).is_some() || online_displays().contains(&id))
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(20));
        }
        println!(
            "after the kill ({:?}): {:?}",
            killed.elapsed(),
            monitor(physical)
        );
        assert_eq!(
            mirrored_display(physical),
            None,
            "the monitor still mirrors a dead display"
        );
        assert!(
            !online_displays().contains(&id),
            "the display outlived its process"
        );
        assert_back_to(physical, &before);
    }
}

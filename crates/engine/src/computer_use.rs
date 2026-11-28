//! Computer use: look at the desktop, then act on what was seen.
//!
//! The hub owns the one thing neither the capture nor the input crate can
//! know on its own — that a coordinate an agent read off a screenshot has to
//! become a point in the global Quartz plane before macOS will click it. Every
//! action is mapped through the same geometry the screenshot was produced
//! with, so "click the button I can see" means the same thing in both crates.
//!
//! Whether an agent may use any of this is decided per chat by the user, in
//! the host's desktop UI ([`approval`]); the RPC layer
//! (`agent_rpc::computer`) checks that before every call.

pub mod approval;
pub mod desktop_socket;
mod ruler;

pub use approval::{
    ComputerApprovals, approve_from_desktop, deny_from_desktop, revoke_from_desktop,
};

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::sync::{Mutex, Notify};
use zeron_capture::{DesktopGeometry, STILL_MAX_EDGE};
use zeron_computer::{Modifier, MouseButton, keys::parse_chord};
use zeron_proto::computer_use::{
    ComputerAction, ComputerActionOutcome, ComputerActionRequest, ComputerApp, ComputerHolder,
    ComputerPermissions, ComputerRegion, ComputerShot, ComputerUnlockStatus, ComputerWaitResult,
    ComputerWindow,
};

/// How long a screenshot stays on disk before the next capture sweeps it away.
/// Long enough to open one by hand while debugging, short enough that a day of
/// clicking does not fill the disk.
const SHOT_RETENTION: Duration = Duration::from_secs(30 * 60);

/// Time for the screen to settle before the closing screenshot. Menus animate,
/// and a picture taken mid-animation shows a state that no longer exists by
/// the time the agent reads it.
const DEFAULT_SETTLE: Duration = Duration::from_millis(400);

/// How long an untouched lease keeps the desktop. Long enough to survive the
/// thinking gap between two batches of a slow model; short enough that an
/// agent that finished and never said so does not lock everyone else out for
/// the rest of the session. Every acting batch renews it.
const LEASE_IDLE_MS: i64 = 60_000;

/// How often a waiter re-checks the lease while parked. Release and expiry by
/// replacement kick the [`Notify`], but idle *lapse* is passive — nothing
/// fires when a holder simply stops acting — so the wait also polls.
const WAIT_POLL: Duration = Duration::from_millis(500);

/// Who holds the pointer and keyboard right now.
///
/// The pointer is one shared resource across every agent and the user, so
/// acting takes an advisory lease: acting again renews it, going quiet for
/// [`LEASE_IDLE_MS`] lapses it, and the MCP server that took it releases it
/// when its agent's session ends.
struct DesktopLease {
    holder: String,
    chat_id: Option<String>,
    acquired_at_ms: i64,
    last_act_ms: i64,
}

impl DesktopLease {
    fn is_live(&self, now: i64) -> bool {
        now - self.last_act_ms < LEASE_IDLE_MS
    }

    fn describe(&self, now: i64) -> ComputerHolder {
        ComputerHolder {
            holder_id: self.holder.clone(),
            chat_id: self.chat_id.clone(),
            held_for_ms: (now - self.acquired_at_ms).max(0),
            idle_for_ms: (now - self.last_act_ms).max(0),
        }
    }
}

/// Desktop control, shared by every surface that can reach the engine.
pub struct ComputerUse {
    dir: PathBuf,
    /// The display the last *full* screenshot came from, and the mapping it
    /// used. Crops do not replace this: they are a closer look at the same
    /// picture, and every action is still named in that picture's pixels.
    last: Mutex<Option<(u32, DesktopGeometry)>>,
    /// The advisory lease on the shared pointer and keyboard.
    lease: StdMutex<Option<DesktopLease>>,
    /// Kicked when a lease is released or replaced, so waiters wake promptly.
    freed: Notify,
}

impl ComputerUse {
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            dir: std::env::temp_dir().join("zeron-computer-use"),
            last: Mutex::new(None),
            lease: StdMutex::new(None),
            freed: Notify::new(),
        })
    }

    /// The reply to an approved unlock: granted, plus who else is already
    /// driving so the agent is warned up front.
    pub fn unlock(&self, holder: Option<&str>) -> ComputerUnlockStatus {
        ComputerUnlockStatus {
            granted: true,
            reason: None,
            other: self.current_holder(holder),
        }
    }

    /// The live lease holder, if it is someone other than `exclude`.
    #[must_use]
    pub fn current_holder(&self, exclude: Option<&str>) -> Option<ComputerHolder> {
        let now = crate::now_ms();
        let lease = self.lock_lease();
        lease
            .as_ref()
            .filter(|lease| lease.is_live(now))
            .filter(|lease| exclude.is_none_or(|id| id != lease.holder))
            .map(|lease| lease.describe(now))
    }

    /// Hands the desktop back. A holder releasing what it does not hold is a
    /// no-op — the desktop is already in the state it wanted.
    pub fn release(&self, holder: &str) {
        let released = {
            let mut lease = self.lock_lease();
            match lease.as_ref() {
                Some(current) if current.holder == holder => {
                    *lease = None;
                    true
                }
                _ => false,
            }
        };
        if released {
            tracing::info!(holder = %holder, "desktop lease released");
            self.freed.notify_waiters();
        }
    }

    /// Parks until the desktop is free for `holder`, or the timeout passes.
    ///
    /// The wait is advisory like the lease itself: being told `free` does not
    /// reserve anything, it means the next acting batch will take the lease.
    pub async fn wait_free(&self, holder: Option<&str>, timeout_ms: i64) -> ComputerWaitResult {
        let started = crate::now_ms();
        loop {
            let other = self.current_holder(holder);
            let waited_ms = crate::now_ms() - started;
            let Some(other) = other else {
                return ComputerWaitResult {
                    free: true,
                    waited_ms,
                    other: None,
                };
            };
            if waited_ms >= timeout_ms {
                return ComputerWaitResult {
                    free: false,
                    waited_ms,
                    other: Some(other),
                };
            }
            tokio::select! {
                () = self.freed.notified() => {}
                () = tokio::time::sleep(WAIT_POLL) => {}
            }
        }
    }

    /// Takes or renews the acting lease for `holder`, refusing while another
    /// agent's lease is live. `None` skips the lease entirely — a caller with
    /// no identity (tests, the UI) behaves as before.
    fn claim(&self, claimant: Option<&ComputerClaim>) -> Result<(), String> {
        let Some(claimant) = claimant else {
            return Ok(());
        };
        let now = crate::now_ms();
        let mut lease = self.lock_lease();
        if let Some(current) = lease.as_ref()
            && current.holder != claimant.holder
            && current.is_live(now)
        {
            return Err(busy_message(&current.describe(now)));
        }
        let replaced_lapsed = lease
            .as_ref()
            .is_some_and(|current| current.holder != claimant.holder);
        let acquired_at_ms = match lease.as_ref() {
            Some(current) if current.holder == claimant.holder => current.acquired_at_ms,
            _ => now,
        };
        *lease = Some(DesktopLease {
            holder: claimant.holder.clone(),
            chat_id: claimant.chat_id.clone(),
            acquired_at_ms,
            last_act_ms: now,
        });
        if replaced_lapsed {
            // The old holder's wait (if any) should learn its lease is gone.
            self.freed.notify_waiters();
        }
        Ok(())
    }

    fn lock_lease(&self) -> std::sync::MutexGuard<'_, Option<DesktopLease>> {
        self.lease.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the machine will let us see the screen and move the pointer.
    ///
    /// Checked before every batch: both grants can be revoked mid-session, and
    /// without accessibility macOS discards synthetic input in silence, which
    /// looks to an agent exactly like a click that missed.
    #[must_use]
    pub fn permissions(&self) -> ComputerPermissions {
        ComputerPermissions {
            screen_recording: screen_recording_granted(),
            accessibility: zeron_computer::accessibility_permission().is_granted(),
        }
    }

    /// Takes a picture of a display and writes it as a PNG.
    ///
    /// # Errors
    ///
    /// Returns a message naming the missing permission, or describing why the
    /// capture failed.
    pub async fn screenshot(&self, display_id: Option<u32>) -> Result<ComputerShot, String> {
        self.capture(display_id, None).await
    }

    /// Takes a picture, optionally of one part of the screen.
    ///
    /// A region is given in the pixels of the last picture the caller was
    /// shown, and comes back filling the frame — which is what makes small
    /// text readable, since the whole screen is deliberately delivered small
    /// enough that nothing downstream resizes it. The close-up is labelled
    /// with the same coordinates as the full screen.
    ///
    /// # Errors
    ///
    /// Returns a message naming the missing permission, or describing why the
    /// capture failed.
    pub async fn capture(
        &self,
        display_id: Option<u32>,
        region: Option<ComputerRegion>,
    ) -> Result<ComputerShot, String> {
        self.require_screen_recording()?;

        let Some(region) = region else {
            let still = zeron_capture::capture_still(display_id, STILL_MAX_EDGE)
                .await
                .map_err(|error| format!("could not capture the screen: {error}"))?;
            let image = to_rgba(&still.frame.bgra, still.geometry.output_size())?;
            return self
                .finish(still.display_id, still.geometry, image, None)
                .await;
        };

        // The region is expressed against whatever was last shown, so it has
        // to be turned into display points before it means anything on screen.
        let (display_id, base) = self.geometry_for(display_id).await?;
        let (left, top) = base.output_to_display(region.x, region.y);
        let (right, bottom) =
            base.output_to_display(region.x + region.width, region.y + region.height);
        let (width, height) = (right - left, bottom - top);
        if width <= 0.0 || height <= 0.0 {
            return Err(
                "that region is empty once mapped onto the display; take a screenshot and read \
                 the coordinates off it again"
                    .to_owned(),
            );
        }

        // Grab the display at its own scale and cut the region out of that:
        // cropping preserves detail that shrinking the whole screen destroys.
        let still = zeron_capture::capture_still(Some(display_id), zeron_capture::NATIVE_MAX_EDGE)
            .await
            .map_err(|error| format!("could not capture the screen: {error}"))?;
        let native = still.geometry;
        let full = to_rgba(&still.frame.bgra, native.output_size())?;

        let (crop_x, crop_y) = native
            .display_to_output(left, top)
            .ok_or_else(|| "that region starts outside the display".to_owned())?;
        let (crop_right, crop_bottom) = native
            .display_to_output(right, bottom)
            .ok_or_else(|| "that region ends outside the display".to_owned())?;
        let cropped = crop(
            &full,
            crop_x,
            crop_y,
            crop_right - crop_x,
            crop_bottom - crop_y,
        )?;
        let cropped = shrink_to_fit(cropped, STILL_MAX_EDGE);

        // Report the crop's place on the full screen. The crop is magnified
        // for reading; it is not a new coordinate space.
        let placed = zeron_capture::still_geometry(Some(display_id), STILL_MAX_EDGE)
            .ok()
            .and_then(|full| {
                let (x, y) = full.display_to_output(left, top)?;
                let (right, bottom) = full.display_to_output(right, bottom)?;
                Some(ComputerRegion {
                    x,
                    y,
                    width: right - x,
                    height: bottom - y,
                })
            });

        self.finish(display_id, base, cropped, placed).await
    }

    /// Writes the PNG and describes it. A full-screen shot also becomes the
    /// mapping later actions use; a crop does not, because it is the same
    /// space seen closer up.
    async fn finish(
        &self,
        display_id: u32,
        geometry: DesktopGeometry,
        mut image: image::RgbaImage,
        region: Option<ComputerRegion>,
    ) -> Result<ComputerShot, String> {
        let (width, height) = image.dimensions();
        ruler::draw(&mut image, ruler_frame(region, (width, height)));
        let png = encode_png(&image)?;
        let path = self.write_shot(&png)?;
        let (cursor_x, cursor_y) = cursor_on_screen(geometry, region);

        if region.is_none() {
            *self.last.lock().await = Some((display_id, geometry));
        }

        Ok(ComputerShot {
            display_id,
            path: path.to_string_lossy().into_owned(),
            width,
            height,
            region,
            cursor_x,
            cursor_y,
            front_app: front_app_label(),
            png_base64: Some(base64(&png)),
        })
    }

    /// Runs a batch of actions, then looks at what they did.
    ///
    /// The closing screenshot is the point: an agent that acts without seeing
    /// the result compounds one bad coordinate into a sequence of them.
    ///
    /// A batch that touches the shared pointer or keyboard takes the desktop
    /// lease for `claimant` first; a purely looking batch (screenshots,
    /// waits, moves) runs regardless, because looking collides with nobody.
    ///
    /// # Errors
    ///
    /// Returns a message naming the step that failed, so a retry can start
    /// from a known place rather than from the top — or, before anything
    /// runs, naming the agent that already holds the desktop.
    pub async fn run(
        &self,
        request: &ComputerActionRequest,
        claimant: Option<&ComputerClaim>,
    ) -> Result<ComputerActionOutcome, String> {
        let permissions = self.permissions();
        if let Some(message) = permissions.blocking_message() {
            return Err(message);
        }
        if request.actions.iter().any(ComputerAction::is_mutating) {
            self.claim(claimant)?;
        }

        let (display_id, geometry) = self.geometry_for(request.display_id).await?;
        let mut performed = Vec::with_capacity(request.actions.len());
        let mut acted = false;
        let mut aimed_at = None;
        let mut region = None;

        for (index, action) in request.actions.iter().enumerate() {
            if let ComputerAction::Screenshot { region: wanted } = action {
                // A screenshot mid-batch is a no-op: the batch ends with one
                // anyway, and an extra capture only costs a second. A region
                // is worth carrying, though — it says what to show at the end.
                region = *wanted;
                performed.push(action.summary());
                continue;
            }
            acted |= action.is_mutating();
            perform(action, geometry)
                .await
                .map_err(|error| step_error(index, action, &performed, &error))?;
            if let Some(target) = action.pointer_target() {
                aimed_at = Some(target);
            }
            performed.push(action.summary());
        }

        let settle = request
            .settle_ms
            .map_or(DEFAULT_SETTLE, Duration::from_millis);
        if acted && !settle.is_zero() {
            tokio::time::sleep(settle).await;
        }

        let shot = self.capture(Some(display_id), region).await.ok();
        // Drift is only readable on a full-screen closing shot: a crop may
        // not even contain the pointer, and a missing cursor is not a miss.
        let warning = region
            .is_none()
            .then(|| aimed_at.and_then(|target| pointer_drift(target, shot.as_ref())))
            .flatten();

        Ok(ComputerActionOutcome {
            performed,
            shot,
            warning,
        })
    }

    /// Lists running applications and their on-screen windows, in the pixel
    /// space of a screenshot so a window can be clicked without hunting.
    ///
    /// # Errors
    ///
    /// Returns a message when the window list cannot be read.
    pub async fn apps(&self, display_id: Option<u32>) -> Result<Vec<ComputerApp>, String> {
        let (_, geometry) = self.geometry_for(display_id).await?;
        let windows = zeron_computer::windows()
            .map_err(|error| format!("could not list windows: {error}"))?;

        let mut apps: Vec<ComputerApp> = Vec::new();
        for window in windows
            .into_iter()
            .filter(zeron_computer::WindowInfo::is_ordinary)
        {
            let Some((x, y)) = geometry.display_to_output(window.x, window.y) else {
                // On another display: listing it would invite a click at
                // coordinates that mean something else here.
                continue;
            };
            let (scale_x, scale_y) = output_scale(geometry);
            let entry = match apps.iter_mut().find(|app| app.pid == window.pid) {
                Some(entry) => entry,
                None => {
                    apps.push(ComputerApp {
                        name: window.app.clone(),
                        pid: window.pid,
                        windows: Vec::new(),
                    });
                    apps.last_mut().expect("just pushed")
                }
            };
            entry.windows.push(ComputerWindow {
                title: window.title,
                x,
                y,
                width: window.width * scale_x,
                height: window.height * scale_y,
            });
        }
        Ok(apps)
    }

    /// The mapping to interpret coordinates against: the last full-screen
    /// screenshot when there was one, and the display's own otherwise.
    async fn geometry_for(&self, requested: Option<u32>) -> Result<(u32, DesktopGeometry), String> {
        if let Some((display_id, geometry)) = *self.last.lock().await
            && requested.is_none_or(|id| id == display_id)
        {
            return Ok((display_id, geometry));
        }
        let display_id = zeron_capture::resolve_capture_display(requested)
            .map_err(|error| format!("could not find a display to use: {error}"))?;
        let geometry = zeron_capture::still_geometry(Some(display_id), STILL_MAX_EDGE)
            .map_err(|error| format!("could not read the display's geometry: {error}"))?;
        Ok((display_id, geometry))
    }

    fn require_screen_recording(&self) -> Result<(), String> {
        if screen_recording_granted() {
            return Ok(());
        }
        Err(ComputerPermissions {
            screen_recording: false,
            accessibility: true,
        }
        .blocking_message()
        .unwrap_or_default())
    }

    /// Writes a PNG under a unique name, sweeping stale ones as it goes.
    fn write_shot(&self, png: &[u8]) -> Result<PathBuf, String> {
        std::fs::create_dir_all(&self.dir)
            .map_err(|error| format!("could not create {}: {error}", self.dir.display()))?;
        prune(&self.dir);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let path = self.dir.join(format!("screen-{stamp}.png"));
        std::fs::write(&path, png)
            .map_err(|error| format!("could not write {}: {error}", path.display()))?;
        Ok(path)
    }
}

/// Who is asking to act: the MCP server process behind one agent, plus the
/// chat it serves when it knows it. Subagents share their parent's chat id
/// but arrive as separate processes, so the holder id is what tells them apart.
#[derive(Debug, Clone)]
pub struct ComputerClaim {
    pub holder: String,
    pub chat_id: Option<String>,
}

/// The refusal handed to an agent whose click would land on someone else's
/// session. It has to teach the alternatives, because the model reading it
/// cannot see this file: look without touching, drive the app by command, or
/// wait for the desktop to free.
fn busy_message(other: &ComputerHolder) -> String {
    let who = match &other.chat_id {
        Some(chat) => format!("another agent (chat {chat})"),
        None => "another agent".to_owned(),
    };
    format!(
        "The desktop is in use: {who} is driving the pointer and keyboard right now (active {}s \
         ago, holding for {}s). There is one shared pointer, so clicking or typing now would land \
         inside its session. Instead: (1) screenshots are always allowed — use computer_apps to \
         find your window and pass its rectangle as `region` to computer_screenshot, so you watch \
         only what matters to you; (2) drive your app or site by command instead of by pointer — \
         shell commands, `osascript`, the app's own CLI or HTTP API, curl, or a headless browser \
         need no clicks and collide with nobody; (3) if it genuinely takes the pointer, call \
         computer_wait to pause until the desktop frees, then act. Leases lapse after {}s idle, \
         so a quiet holder frees itself.",
        other.idle_for_ms / 1000,
        other.held_for_ms / 1000,
        LEASE_IDLE_MS / 1000,
    )
}

/// Turns one action's screenshot coordinates into display points and performs
/// it, off the async runtime because every one of these blocks.
async fn perform(action: &ComputerAction, geometry: DesktopGeometry) -> Result<(), String> {
    if let ComputerAction::Wait { ms } = action {
        tokio::time::sleep(Duration::from_millis(*ms)).await;
        return Ok(());
    }

    let action = action.clone();
    tokio::task::spawn_blocking(move || perform_blocking(&action, geometry))
        .await
        .map_err(|error| format!("the action could not be run: {error}"))?
}

fn perform_blocking(action: &ComputerAction, geometry: DesktopGeometry) -> Result<(), String> {
    match action {
        ComputerAction::Screenshot { .. } | ComputerAction::Wait { .. } => Ok(()),
        ComputerAction::Move { x, y } => {
            let (px, py) = geometry.output_to_display(*x, *y);
            zeron_computer::move_cursor(px, py).map_err(|error| error.to_string())
        }
        ComputerAction::Click {
            x,
            y,
            button,
            count,
            modifiers,
        } => {
            let (px, py) = geometry.output_to_display(*x, *y);
            let button = parse_button(button)?;
            let modifiers = parse_modifiers(modifiers)?;
            let count = if *count == 0 { 1 } else { *count };
            zeron_computer::click(px, py, button, count, &modifiers)
                .map_err(|error| error.to_string())
        }
        ComputerAction::Drag {
            x,
            y,
            to_x,
            to_y,
            button,
            modifiers,
        } => {
            let from = geometry.output_to_display(*x, *y);
            let to = geometry.output_to_display(*to_x, *to_y);
            let button = parse_button(button)?;
            let modifiers = parse_modifiers(modifiers)?;
            zeron_computer::drag(from, to, button, &modifiers).map_err(|error| error.to_string())
        }
        ComputerAction::Scroll { x, y, dx, dy } => {
            let (px, py) = geometry.output_to_display(*x, *y);
            zeron_computer::scroll(px, py, *dx, *dy).map_err(|error| error.to_string())
        }
        ComputerAction::Type { text } => {
            zeron_computer::type_text(text).map_err(|error| error.to_string())
        }
        ComputerAction::Key { key, count } => {
            let chord = parse_chord(key).map_err(|error| error.to_string())?;
            let count = if *count == 0 { 1 } else { *count };
            zeron_computer::press_chord(&chord, count).map_err(|error| error.to_string())
        }
        ComputerAction::Launch { app } => {
            zeron_computer::launch_app(app).map_err(|error| error.to_string())
        }
        ComputerAction::Open { url } => {
            zeron_computer::open_url(url).map_err(|error| error.to_string())
        }
    }
}

/// Screen recording, without prompting: a prompt here would block a batch on a
/// dialog nobody is looking at.
fn screen_recording_granted() -> bool {
    matches!(
        zeron_capture::preflight_screen_capture_permission(),
        Ok(zeron_capture::ScreenCapturePermission::Granted)
    )
}

fn parse_button(raw: &str) -> Result<MouseButton, String> {
    if raw.is_empty() {
        return Ok(MouseButton::Left);
    }
    MouseButton::parse(raw).map_err(|error| error.to_string())
}

fn parse_modifiers(raw: &[String]) -> Result<Vec<Modifier>, String> {
    raw.iter()
        .map(|name| {
            Modifier::parse(name).ok_or_else(|| {
                format!("{name:?} is not a modifier; expected cmd, shift, option, or control")
            })
        })
        .collect()
}

/// A failure mid-batch has to say what already happened, or a retry repeats
/// keystrokes that landed the first time.
fn step_error(index: usize, action: &ComputerAction, done: &[String], error: &str) -> String {
    let mut message = format!("step {index} ({}) failed: {error}", action.summary());
    if !done.is_empty() {
        message.push_str(&format!(
            ". Already done: {}. Take a screenshot before retrying",
            done.join(", ")
        ));
    }
    message
}

/// Where the pointer is in the labelled screen space, when it is on this
/// display at all. A crop reports the same numbers as the full screen, or
/// nothing if the pointer sits outside what the crop shows.
fn cursor_on_screen(
    geometry: DesktopGeometry,
    region: Option<ComputerRegion>,
) -> (Option<u32>, Option<u32>) {
    let (x, y) = cursor_in_image(geometry);
    match (region, x, y) {
        (None, x, y) => (x, y),
        (Some(region), Some(x), Some(y))
            if f64::from(x) >= region.x
                && f64::from(y) >= region.y
                && f64::from(x) < region.x + region.width
                && f64::from(y) < region.y + region.height =>
        {
            (Some(x), Some(y))
        }
        _ => (None, None),
    }
}

/// Where the pointer is inside the image, when it is on this display at all.
fn cursor_in_image(geometry: DesktopGeometry) -> (Option<u32>, Option<u32>) {
    let Ok((x, y)) = zeron_computer::cursor_position() else {
        return (None, None);
    };
    geometry
        .display_to_output(x, y)
        .map_or((None, None), |(x, y)| {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            (
                Some(x.round().max(0.0) as u32),
                Some(y.round().max(0.0) as u32),
            )
        })
}

/// How a picture sits in the coordinate space its ruler names.
///
/// A full shot is that space. A crop is magnified, so the same screen
/// numbers land further apart on the image — which is why a crop can be
/// read, and why those numbers can still be clicked.
fn ruler_frame(region: Option<ComputerRegion>, (width, height): (u32, u32)) -> ruler::Frame {
    let Some(region) = region else {
        return ruler::Frame::FULL;
    };
    if region.width <= 0.0 || region.height <= 0.0 {
        return ruler::Frame::FULL;
    }
    let scale_x = f64::from(width) / region.width;
    let scale_y = f64::from(height) / region.height;
    ruler::Frame {
        origin: (region.x, region.y),
        scale: scale_x.min(scale_y),
    }
}

/// Image pixels per display point, per axis.
fn output_scale(geometry: DesktopGeometry) -> (f64, f64) {
    let (display_width, display_height) = geometry.display_size();
    let (output_width, output_height) = geometry.output_size();
    (
        f64::from(output_width) / display_width,
        f64::from(output_height) / display_height,
    )
}

/// How far the pointer may sit from where it was sent before it counts as
/// evidence of a broken mapping, in pixels. A point and a pixel do not divide
/// evenly, so a little rounding is expected; a click landing tens of pixels
/// away is not.
const POINTER_TOLERANCE: f64 = 3.0;

/// Who holds focus right now, as `App — Window title`. Keystrokes go to this
/// window, so it travels with every shot: a caller that types without reading
/// it is guessing.
fn front_app_label() -> Option<String> {
    let window = zeron_computer::frontmost_window().ok().flatten()?;
    Some(if window.title.is_empty() {
        window.app
    } else {
        format!("{} — {}", window.app, window.title)
    })
}

/// Says so when the pointer did not arrive where the batch sent it.
///
/// This is the failure worth catching early: a coordinate space that has
/// drifted misses by the same margin on every later click, so an agent that
/// takes silence for success spends the rest of the session clicking beside
/// things and reasoning about why the screen never changes.
fn pointer_drift(target: (f64, f64), shot: Option<&ComputerShot>) -> Option<String> {
    let shot = shot?;
    let (x, y) = (shot.cursor_x?, shot.cursor_y?);
    let off_by = (f64::from(x) - target.0).hypot(f64::from(y) - target.1);
    (off_by > POINTER_TOLERANCE).then(|| {
        format!(
            "The pointer was sent to {:.0},{:.0} but ended up at {x},{y}, {off_by:.0}px away. \
             Coordinates are being read against a different picture than the one they are \
             applied to — take a fresh screenshot and use only coordinates measured on it.",
            target.0, target.1
        )
    })
}

/// Unpacks a captured frame into an image, swapping BGRA into RGBA.
fn to_rgba(bgra: &[u8], (width, height): (u32, u32)) -> Result<image::RgbaImage, String> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| "the frame is too large to decode".to_owned())?;
    if bgra.len() < expected {
        return Err(format!(
            "the frame holds {} bytes but {width}x{height} needs {expected}",
            bgra.len()
        ));
    }

    let mut rgba = Vec::with_capacity(expected);
    for pixel in bgra[..expected].chunks_exact(4) {
        rgba.extend_from_slice(&[pixel[2], pixel[1], pixel[0], 0xff]);
    }
    image::RgbaImage::from_raw(width, height, rgba)
        .ok_or_else(|| "the frame did not fit its dimensions".to_owned())
}

/// Cuts a rectangle out of an image, clamped to what actually exists.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn crop(
    image: &image::RgbaImage,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> Result<image::RgbaImage, String> {
    let x = x.max(0.0).round() as u32;
    let y = y.max(0.0).round() as u32;
    let width = width.round().max(1.0) as u32;
    let height = height.round().max(1.0) as u32;
    if x >= image.width() || y >= image.height() {
        return Err("that region starts past the edge of the screen".to_owned());
    }
    let width = width.min(image.width() - x);
    let height = height.min(image.height() - y);
    Ok(image::imageops::crop_imm(image, x, y, width, height).to_image())
}

/// Shrinks an image to fit a long edge, leaving anything smaller alone. Never
/// enlarges: an upscaled crop invents detail that is not on the screen.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn shrink_to_fit(image: image::RgbaImage, max_edge: u32) -> image::RgbaImage {
    let edge = image.width().max(image.height());
    if edge <= max_edge {
        return image;
    }
    let scale = f64::from(max_edge) / f64::from(edge);
    let width = (f64::from(image.width()) * scale).round().max(1.0) as u32;
    let height = (f64::from(image.height()) * scale).round().max(1.0) as u32;
    image::imageops::resize(
        &image,
        width,
        height,
        image::imageops::FilterType::CatmullRom,
    )
}

fn encode_png(image: &image::RgbaImage) -> Result<Vec<u8>, String> {
    let mut png = std::io::Cursor::new(Vec::new());
    image
        .write_to(&mut png, image::ImageFormat::Png)
        .map_err(|error| format!("could not encode the screenshot: {error}"))?;
    Ok(png.into_inner())
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(ALPHABET[(n >> 18 & 63) as usize] as char);
        out.push(ALPHABET[(n >> 12 & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6 & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Deletes screenshots older than [`SHOT_RETENTION`]. Best effort: a file we
/// cannot remove is not worth failing a capture over.
fn prune(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let cutoff = SystemTime::now() - SHOT_RETENTION;
    for entry in entries.flatten() {
        let stale = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .is_ok_and(|modified| modified < cutoff);
        if stale {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn geometry() -> DesktopGeometry {
        // A 1000x500pt display captured at 2000x1000px, offset to the right of
        // the primary display: the case where a naive mapping goes wrong.
        DesktopGeometry::new(1000.0, 0.0, 1000.0, 500.0, 2000, 1000).expect("geometry")
    }

    #[test]
    fn image_pixels_map_back_to_display_points() {
        let geometry = geometry();
        assert_eq!(geometry.output_to_display(0.0, 0.0), (1000.0, 0.0));
        assert_eq!(geometry.output_to_display(2000.0, 1000.0), (2000.0, 500.0));
        assert_eq!(geometry.output_to_display(1000.0, 500.0), (1500.0, 250.0));
    }

    #[test]
    fn window_frames_are_scaled_into_image_pixels() {
        let (scale_x, scale_y) = output_scale(geometry());
        assert!((scale_x - 2.0).abs() < f64::EPSILON);
        assert!((scale_y - 2.0).abs() < f64::EPSILON);
    }

    #[test]
    fn button_and_modifier_names_are_forgiving_but_not_silent() {
        assert_eq!(parse_button("").expect("default"), MouseButton::Left);
        assert_eq!(parse_button("RIGHT").expect("right"), MouseButton::Right);
        assert!(parse_button("elbow").is_err());

        assert_eq!(
            parse_modifiers(&["cmd".to_owned(), "Shift".to_owned()]).expect("modifiers"),
            vec![Modifier::Command, Modifier::Shift]
        );
        let error = parse_modifiers(&["return".to_owned()]).expect_err("not a modifier");
        assert!(error.contains("cmd"), "{error}");
    }

    #[test]
    fn a_failed_step_says_what_already_happened() {
        let message = step_error(
            2,
            &ComputerAction::Key {
                key: "cmd+s".into(),
                count: 1,
            },
            &["left click x1 at 10,20".to_owned()],
            "accessibility permission is missing",
        );
        assert!(message.contains("step 2"), "{message}");
        assert!(message.contains("press cmd+s"), "{message}");
        assert!(message.contains("Already done"), "{message}");
        assert!(message.contains("screenshot"), "{message}");
    }

    #[test]
    fn png_encoding_reorders_channels_and_checks_the_size() {
        // One blue pixel in BGRA becomes a blue pixel in the PNG, not a red one.
        let frame = to_rgba(&[0xff, 0x00, 0x00, 0xff], (1, 1)).expect("frame");
        let png = encode_png(&frame).expect("png");
        assert_eq!(&png[1..4], b"PNG");
        let decoded = image::load_from_memory(&png).expect("decodes").to_rgba8();
        assert_eq!(decoded.get_pixel(0, 0).0, [0x00, 0x00, 0xff, 0xff]);

        assert!(to_rgba(&[0, 0, 0, 0], (8, 8)).is_err());
    }

    #[test]
    fn a_region_is_cut_at_native_scale_and_never_enlarged() {
        let full = image::RgbaImage::from_pixel(200, 100, image::Rgba([1, 2, 3, 255]));

        let cut = crop(&full, 20.0, 10.0, 60.0, 40.0).expect("crop");
        assert_eq!(cut.dimensions(), (60, 40));

        // A region that runs off the edge keeps what is there rather than failing.
        let clamped = crop(&full, 180.0, 90.0, 60.0, 40.0).expect("clamped");
        assert_eq!(clamped.dimensions(), (20, 10));

        // Starting past the edge is a caller mistake, not something to clamp.
        assert!(crop(&full, 400.0, 0.0, 10.0, 10.0).is_err());

        // Small crops arrive at native size: upscaling would invent detail that
        // is not on the screen, which is the opposite of why regions exist.
        assert_eq!(shrink_to_fit(cut, 1024).dimensions(), (60, 40));
        assert_eq!(shrink_to_fit(full, 100).dimensions(), (100, 50));
    }

    #[test]
    fn a_pointer_that_landed_elsewhere_is_called_out() {
        let shot = |x, y| ComputerShot {
            display_id: 1,
            width: 1024,
            height: 640,
            png_base64: None,
            path: String::new(),
            cursor_x: Some(x),
            cursor_y: Some(y),
            front_app: None,
            region: None,
        };

        assert!(pointer_drift((400.0, 300.0), Some(&shot(401, 299))).is_none());
        assert!(pointer_drift((400.0, 300.0), None).is_none());

        let drifted = pointer_drift((400.0, 300.0), Some(&shot(625, 469))).expect("drift");
        assert!(drifted.contains("400,300"), "{drifted}");
        assert!(drifted.contains("625,469"), "{drifted}");
        assert!(drifted.contains("fresh screenshot"), "{drifted}");
    }

    #[test]
    fn a_crop_is_labelled_in_the_screen_it_came_from() {
        let region = ComputerRegion {
            x: 620.0,
            y: 310.0,
            width: 60.0,
            height: 40.0,
        };
        let frame = ruler_frame(Some(region), (480, 320));
        assert!((frame.origin.0 - 620.0).abs() < f64::EPSILON);
        assert!((frame.origin.1 - 310.0).abs() < f64::EPSILON);
        assert!((frame.scale - 8.0).abs() < f64::EPSILON);
        assert_eq!(ruler_frame(None, (1024, 640)).scale, 1.0);
    }

    fn claim(holder: &str, chat: Option<&str>) -> ComputerClaim {
        ComputerClaim {
            holder: holder.to_owned(),
            chat_id: chat.map(str::to_owned),
        }
    }

    #[test]
    fn the_lease_is_exclusive_renewable_and_released() {
        let computer = ComputerUse::new();
        let a = claim("a", Some("chat-a"));
        let b = claim("b", None);

        computer.claim(Some(&a)).expect("a takes the desktop");
        computer.claim(Some(&a)).expect("a renews its own lease");
        let refusal = computer
            .claim(Some(&b))
            .expect_err("b is refused while a is live");
        // The refusal is the only channel to the refused model, so it must
        // teach every alternative: watch a window, drive by command, or wait.
        assert!(refusal.contains("chat-a"), "{refusal}");
        assert!(refusal.contains("computer_apps"), "{refusal}");
        assert!(refusal.contains("region"), "{refusal}");
        assert!(refusal.contains("osascript"), "{refusal}");
        assert!(refusal.contains("computer_wait"), "{refusal}");

        computer
            .claim(None)
            .expect("a caller with no identity bypasses the lease");

        computer.release("b");
        assert!(
            computer.current_holder(None).is_some(),
            "a stranger's release changes nothing"
        );
        computer.release("a");
        assert!(computer.current_holder(None).is_none());
        computer.claim(Some(&b)).expect("free after release");
    }

    #[test]
    fn a_lapsed_lease_neither_blocks_nor_reports() {
        let computer = ComputerUse::new();
        computer.claim(Some(&claim("a", None))).expect("a takes it");
        computer
            .lock_lease()
            .as_mut()
            .expect("lease exists")
            .last_act_ms -= LEASE_IDLE_MS + 1;
        assert!(
            computer.current_holder(None).is_none(),
            "an idle lease is not a holder"
        );
        computer
            .claim(Some(&claim("b", None)))
            .expect("a lapsed lease does not block");
    }

    #[test]
    fn unlock_names_only_other_holders() {
        let computer = ComputerUse::new();

        let unlocked = computer.unlock(Some("a"));
        assert!(unlocked.granted);
        assert!(unlocked.other.is_none());

        computer
            .claim(Some(&claim("a", Some("chat-a"))))
            .expect("a acts");
        let seen_by_b = computer.unlock(Some("b")).other.expect("a is reported");
        assert_eq!(seen_by_b.holder_id, "a");
        assert_eq!(seen_by_b.chat_id.as_deref(), Some("chat-a"));
        assert!(
            computer.unlock(Some("a")).other.is_none(),
            "a holder's own lease is not an obstacle"
        );
    }

    #[tokio::test]
    async fn waiting_parks_until_the_release_and_reports_a_timeout() {
        let computer = ComputerUse::new();
        computer.claim(Some(&claim("a", None))).expect("a acts");

        let timed_out = computer.wait_free(Some("b"), 0).await;
        assert!(!timed_out.free);
        assert_eq!(timed_out.other.expect("still held").holder_id, "a");

        let own = computer.wait_free(Some("a"), 0).await;
        assert!(own.free, "your own lease is not a wait");

        let waiter = {
            let computer = computer.clone();
            tokio::spawn(async move { computer.wait_free(Some("b"), 10_000).await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        computer.release("a");
        let outcome = tokio::time::timeout(Duration::from_secs(5), waiter)
            .await
            .expect("the release must wake the waiter")
            .expect("join");
        assert!(outcome.free);
        assert!(outcome.other.is_none());
    }

    #[test]
    fn base64_matches_the_reference_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64(&[0xff, 0xfe, 0xfd]), "//79");
    }
}

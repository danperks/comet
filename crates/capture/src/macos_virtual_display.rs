//! `CGVirtualDisplay`: the private `CoreGraphics` classes `DeskPad` and
//! `BetterDisplay` build on. Nothing here is in a public header; the selectors
//! and argument types were read off the Objective-C runtime (macOS 26).
//!
//! What the window server does with one, observed rather than documented:
//!
//! - The display exists for as long as the `CGVirtualDisplay` object does.
//!   Releasing the object removes it within ~100 ms, and so does the owning
//!   process exiting, however it exits.
//! - A mode of `W × H` with `hiDPI` set offers both `W × H` at 2x and
//!   `2W × 2H` at 1x. Which one the display starts in is the window server's
//!   choice, made from the physical size the descriptor claims: at about
//!   170 ppi and at least ~170 mm wide it picks 2x; at "monitor" densities, or
//!   narrower, it picks 1x and the desktop comes up huge with tiny text.
//! - The choice is remembered per vendor/product/serial and reapplied to the
//!   next display with that identity, even when its mode list no longer
//!   contains the remembered mode. So the serial encodes the size: a size
//!   always meets its own history, never another size's.
//! - Once a display is rendering at 2x, `applySettings:` with a different mode
//!   returns `YES` and changes nothing, and selecting the new mode through
//!   `CGConfigureDisplayWithDisplayMode` fails with 1001. Hence no resize.

use std::{
    ffi::c_void,
    thread,
    time::{Duration, Instant},
};

use core_graphics::display::CGDisplay;
use objc2::{
    msg_send,
    rc::{Allocated, Retained},
    runtime::{AnyClass, AnyObject},
};
use objc2_core_foundation::CGSize;
use objc2_foundation::{NSArray, NSString};

use super::virtual_display::VirtualDisplaySpec;
use super::{CaptureError, Result};

/// "ZR" / "VD". Any stable pair: the window server keys what it remembers
/// about a display (arrangement, mode) on vendor, product and serial.
const VENDOR_ID: u32 = 0x5A52;
const PRODUCT_ID: u32 = 0x5644;
const DISPLAY_NAME: &str = "Zeron Display";
const REFRESH_RATE: f64 = 60.0;
/// The density the descriptor claims, in pixels per inch. See the module docs:
/// this is what makes the display start at 2x.
const CLAIMED_PIXELS_PER_INCH: f64 = 170.0;
const MILLIMETERS_PER_INCH: f64 = 25.4;
/// A new display is online about 600 ms after `applySettings:`.
const ONLINE_TIMEOUT: Duration = Duration::from_secs(5);
const OFFLINE_TIMEOUT: Duration = Duration::from_secs(2);
const POLL_INTERVAL: Duration = Duration::from_millis(20);

#[link(name = "System", kind = "dylib")]
unsafe extern "C" {
    fn dispatch_get_global_queue(identifier: isize, flags: usize) -> *mut c_void;
}

pub(super) fn virtual_displays_supported() -> bool {
    classes().is_some()
}

/// A display some Zeron process made, by the identity every one is given.
pub(super) fn is_zeron_display(display_id: u32) -> bool {
    let display = CGDisplay::new(display_id);
    display.vendor_number() == VENDOR_ID && display.model_number() == PRODUCT_ID
}

struct Classes {
    descriptor: &'static AnyClass,
    settings: &'static AnyClass,
    mode: &'static AnyClass,
    display: &'static AnyClass,
}

fn classes() -> Option<Classes> {
    Some(Classes {
        descriptor: AnyClass::get(c"CGVirtualDisplayDescriptor")?,
        settings: AnyClass::get(c"CGVirtualDisplaySettings")?,
        mode: AnyClass::get(c"CGVirtualDisplayMode")?,
        display: AnyClass::get(c"CGVirtualDisplay")?,
    })
}

#[derive(Debug)]
pub(super) struct PlatformVirtualDisplay {
    /// The `CGVirtualDisplay`. `None` only once `drop` has released it.
    display: Option<Retained<AnyObject>>,
    display_id: u32,
}

// SAFETY: the object is only messaged while it is created, on one thread, and
// then released, possibly on another. `CGVirtualDisplay` does its work on the
// dispatch queue it was given and has no thread affinity of its own.
unsafe impl Send for PlatformVirtualDisplay {}
// SAFETY: a shared reference only reads `display_id`.
unsafe impl Sync for PlatformVirtualDisplay {}

impl PlatformVirtualDisplay {
    pub(super) fn create(spec: VirtualDisplaySpec) -> Result<Self> {
        let classes = classes().ok_or(CaptureError::Unsupported)?;
        let display = new_display(&classes, spec)?;
        // SAFETY: `displayID` takes no arguments and returns a `CGDirectDisplayID`.
        let display_id: u32 = unsafe { msg_send![&*display, displayID] };
        // From here on, dropping `created` removes the display again.
        let created = Self {
            display: Some(display),
            display_id,
        };
        if display_id == 0 {
            return Err(CaptureError::Capture(
                "the window server did not give the virtual display an id".to_owned(),
            ));
        }
        let Some(points) = wait_for(ONLINE_TIMEOUT, || online_size(display_id)) else {
            return Err(CaptureError::Capture(
                "the virtual display did not come online".to_owned(),
            ));
        };
        if points != (spec.width, spec.height) {
            // The window server chose the 1x mode (or one it remembered). The
            // share still works; everything on it is just drawn too small.
            tracing::warn!(
                display_id,
                wanted = ?(spec.width, spec.height),
                got = ?points,
                "virtual display did not come up in its 2x mode"
            );
        }
        Ok(created)
    }

    pub(super) const fn display_id(&self) -> u32 {
        self.display_id
    }
}

impl Drop for PlatformVirtualDisplay {
    fn drop(&mut self) {
        drop(self.display.take());
        // Wait for it to really be gone, so the caller can list displays, or
        // create the replacement, without racing the removal.
        let display_id = self.display_id;
        let gone = || online_size(display_id).is_none().then_some(());
        if wait_for(OFFLINE_TIMEOUT, gone).is_none() {
            tracing::warn!(display_id, "virtual display still online after release");
        }
    }
}

fn new_display(classes: &Classes, spec: VirtualDisplaySpec) -> Result<Retained<AnyObject>> {
    let pixel_width = spec.pixel_width();
    let pixel_height = spec.pixel_height();
    let name = NSString::from_str(DISPLAY_NAME);
    let size = CGSize {
        width: f64::from(pixel_width) / CLAIMED_PIXELS_PER_INCH * MILLIMETERS_PER_INCH,
        height: f64::from(pixel_height) / CLAIMED_PIXELS_PER_INCH * MILLIMETERS_PER_INCH,
    };
    // SAFETY: every selector and argument type below matches what the runtime
    // reports for these classes (and `objc2` re-checks the encodings in debug
    // builds). The queue is a global queue, which is never released.
    unsafe {
        let descriptor: Retained<AnyObject> = msg_send![classes.descriptor, new];
        let queue = dispatch_get_global_queue(0, 0).cast::<AnyObject>();
        let _: () = msg_send![&*descriptor, setQueue: queue];
        let _: () = msg_send![&*descriptor, setName: &*name];
        let _: () = msg_send![&*descriptor, setMaxPixelsWide: pixel_width];
        let _: () = msg_send![&*descriptor, setMaxPixelsHigh: pixel_height];
        let _: () = msg_send![&*descriptor, setSizeInMillimeters: size];
        let _: () = msg_send![&*descriptor, setVendorID: VENDOR_ID];
        let _: () = msg_send![&*descriptor, setProductID: PRODUCT_ID];
        let _: () = msg_send![&*descriptor, setSerialNum: serial_number(spec)];

        let display: Allocated<AnyObject> = msg_send![classes.display, alloc];
        let display: Option<Retained<AnyObject>> =
            msg_send![display, initWithDescriptor: &*descriptor];
        let display = display.ok_or_else(|| {
            CaptureError::Capture("the window server refused a virtual display".to_owned())
        })?;

        let mode: Allocated<AnyObject> = msg_send![classes.mode, alloc];
        let mode: Option<Retained<AnyObject>> = msg_send![
            mode,
            initWithWidth: spec.width,
            height: spec.height,
            refreshRate: REFRESH_RATE,
        ];
        let mode = mode.ok_or_else(|| {
            CaptureError::Capture("could not describe the virtual display's mode".to_owned())
        })?;
        let modes = NSArray::from_retained_slice(&[mode]);
        let settings: Retained<AnyObject> = msg_send![classes.settings, new];
        let _: () = msg_send![&*settings, setHiDPI: 1_u32];
        let _: () = msg_send![&*settings, setModes: &*modes];
        let applied: bool = msg_send![&*display, applySettings: &*settings];
        if !applied {
            return Err(CaptureError::Capture(format!(
                "the window server refused a {}x{} virtual display",
                spec.width, spec.height
            )));
        }
        Ok(display)
    }
}

/// One identity per size, so the mode the window server remembers for an
/// identity is always the one this size wants. Sides are at most 2048.
const fn serial_number(spec: VirtualDisplaySpec) -> u32 {
    (spec.width << 16) | spec.height
}

/// The display's size in points, once the window server lists it as active.
// A display's bounds are whole points that fit a u32 many times over.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn online_size(display_id: u32) -> Option<(u32, u32)> {
    let active = CGDisplay::active_displays().ok()?;
    if !active.contains(&display_id) {
        return None;
    }
    let bounds = CGDisplay::new(display_id).bounds();
    (bounds.size.width >= 1.0 && bounds.size.height >= 1.0)
        .then_some((bounds.size.width as u32, bounds.size.height as u32))
}

fn wait_for<T>(timeout: Duration, mut check: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = check() {
            return Some(value);
        }
        if Instant::now() >= deadline {
            return None;
        }
        thread::sleep(POLL_INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_screen_size_has_its_own_serial_number() {
        let portrait = serial_number(VirtualDisplaySpec {
            width: 640,
            height: 1244,
        });
        let landscape = serial_number(VirtualDisplaySpec {
            width: 1244,
            height: 640,
        });
        assert_ne!(portrait, landscape);
        assert_eq!(portrait, (640 << 16) | 1244);
    }

    /// Creates real displays on this machine, so it only runs when asked:
    /// `cargo test -p zeron-capture virtual_display -- --ignored --nocapture`.
    #[test]
    #[ignore = "creates virtual displays on this machine"]
    fn virtual_display_is_created_at_2x_replaced_and_removed() {
        assert!(virtual_displays_supported());
        let before = CGDisplay::active_displays().expect("list displays");

        let mut seen = Vec::new();
        // A phone in portrait, the same phone in landscape, a tablet, and the
        // first size again, as a fold/unfold/fold would ask for.
        for (view_width, view_height) in [(402, 781), (750, 381), (820, 1180), (402, 781)] {
            let spec = VirtualDisplaySpec::for_view(view_width, view_height);
            let started = Instant::now();
            let display = PlatformVirtualDisplay::create(spec).expect("create virtual display");
            let took = started.elapsed();
            let id = display.display_id();
            let size = online_size(id).expect("display is online");
            let bounds = CGDisplay::new(id).bounds();
            println!(
                "view {view_width}x{view_height} -> display {id}: {}x{} points at ({}, {}), online after {took:?}",
                size.0, size.1, bounds.origin.x, bounds.origin.y
            );
            assert_eq!(size, (spec.width, spec.height), "display came up at 1x");
            assert!(!before.contains(&id));
            assert!(!seen.contains(&id), "display ids are not reused");
            seen.push(id);

            let started = Instant::now();
            drop(display);
            println!("  removed after {:?}", started.elapsed());
            assert!(online_size(id).is_none(), "display {id} leaked");
        }

        assert_eq!(
            CGDisplay::active_displays().expect("list displays"),
            before,
            "the display list is back to what it was"
        );
    }
}

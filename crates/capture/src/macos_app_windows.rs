//! macOS running GUI app discovery and `AXUIElement` single-window staging
//! onto a virtual display.

use std::{
    collections::{HashMap, HashSet},
    ffi::c_void,
    ptr,
    sync::{Mutex, OnceLock},
    thread,
    time::Duration,
};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use core_foundation::{
    array::CFArray,
    base::{CFRelease, CFType, CFTypeRef, TCFType, kCFAllocatorDefault},
    boolean::CFBoolean,
    data::{CFDataCreateMutable, CFDataGetBytePtr, CFDataGetLength, CFMutableDataRef},
    dictionary::CFDictionary,
    number::CFNumber,
    string::{CFString, CFStringRef},
};
use core_graphics::{
    display::CGDisplay,
    window::{
        copy_window_info, kCGNullWindowID, kCGWindowBounds, kCGWindowLayer,
        kCGWindowListExcludeDesktopElements, kCGWindowListOptionAll, kCGWindowName,
        kCGWindowNumber, kCGWindowOwnerPID,
    },
};
use objc2::{
    encode::{Encoding, RefEncode},
    msg_send,
    rc::{Retained, autoreleasepool},
    runtime::{AnyClass, AnyObject},
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSArray, NSString};

use super::app_windows::{AppWindow, RunningApp, RunningAppsSnapshot, StagedWindow};
use super::{CaptureError, Result};

/// Regular GUI application policy (`NSApplicationActivationPolicyRegular`).
const ACTIVATION_POLICY_REGULAR: isize = 0;
/// `NSApplicationActivateIgnoringOtherApps` (`1 << 1`).
const ACTIVATE_IGNORING_OTHER_APPS: usize = 1 << 1;
/// Icon rasterization size in pixels (64×64 PNG).
const ICON_SIZE_PX: usize = 64;
/// Bound in-memory icon cache so long-running daemons stay flat.
const ICON_CACHE_MAX: usize = 256;
/// Minimum standard window edge (points) to keep in app listings.
const MIN_WINDOW_EDGE: f64 = 50.0;
/// Menu bar fallback inset when `NSScreen` is unavailable for a display.
const MENU_BAR_FALLBACK_PT: f64 = 28.0;
/// Short AX IPC timeout during app enumeration so one hung app cannot stall
/// the dock listing.
const AX_LIST_TIMEOUT_SECS: f32 = 0.25;
/// AX IPC timeout during staging / refitting / restoration.
const AX_STAGE_TIMEOUT_SECS: f32 = 1.5;
/// Brief pause after unminimizing so the window server releases the Dock frame
/// before we reposition it onto the virtual display.
const UNMINIMIZE_SETTLE: Duration = Duration::from_millis(80);

type AXUIElementRef = *mut c_void;
type AXValueRef = *mut c_void;
type AXError = i32;
type AXValueType = u32;

const K_AX_ERROR_SUCCESS: AXError = 0;
const K_AX_VALUE_CGPOINT_TYPE: AXValueType = 1;
const K_AX_VALUE_CGSIZE_TYPE: AXValueType = 2;

/// `kCGImageAlphaPremultipliedLast` (1) | `kCGBitmapByteOrder32Big` (4 << 12).
const BITMAP_INFO_RGBA8: u32 = 1 | (4 << 12);
/// `kCGInterpolationHigh`.
const INTERPOLATION_HIGH: i32 = 3;

#[repr(C)]
struct CGImage {
    _private: [u8; 0],
}

// SAFETY: `CGImageRef` is `struct CGImage *` with ObjC encoding `^{CGImage=}`.
unsafe impl RefEncode for CGImage {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGImage", &[]));
}

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    fn AXUIElementSetMessagingTimeout(element: AXUIElementRef, timeout_in_seconds: f32) -> AXError;
    fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> AXError;
    fn AXUIElementSetAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: CFTypeRef,
    ) -> AXError;
    fn AXUIElementPerformAction(element: AXUIElementRef, action: CFStringRef) -> AXError;
    fn AXValueCreate(the_type: AXValueType, value_ptr: *const c_void) -> AXValueRef;
    fn AXValueGetValue(value: AXValueRef, the_type: AXValueType, value_ptr: *mut c_void) -> bool;
    fn _AXUIElementGetWindow(element: AXUIElementRef, out: *mut u32) -> AXError;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
    fn CGColorSpaceRelease(space: *mut c_void);
    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: *mut c_void,
        bitmap_info: u32,
    ) -> *mut c_void;
    fn CGContextSetInterpolationQuality(context: *mut c_void, quality: i32);
    fn CGContextDrawImage(context: *mut c_void, rect: CGRect, image: *const CGImage);
    fn CGBitmapContextCreateImage(context: *mut c_void) -> *const CGImage;
    fn CGContextRelease(context: *mut c_void);
    fn CGImageRelease(image: *const CGImage);
}

#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C" {
    fn CGImageDestinationCreateWithData(
        data: CFMutableDataRef,
        utype: CFStringRef,
        count: usize,
        options: *const c_void,
    ) -> *mut c_void;
    fn CGImageDestinationAddImage(
        dest: *mut c_void,
        image: *const CGImage,
        properties: *const c_void,
    );
    fn CGImageDestinationFinalize(dest: *mut c_void) -> bool;
}

/// Owned CoreFoundation handle that always calls `CFRelease` on drop.
struct OwnedCF(CFTypeRef);

impl OwnedCF {
    fn new(ptr: CFTypeRef) -> Option<Self> {
        (!ptr.is_null()).then_some(Self(ptr))
    }

    fn as_ptr(&self) -> CFTypeRef {
        self.0
    }

    fn as_ax(&self) -> AXUIElementRef {
        self.0.cast_mut()
    }
}

impl Drop for OwnedCF {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an owned CF object created/copied under the Create/Copy rule.
            unsafe { CFRelease(self.0) };
        }
    }
}

fn icon_cache() -> &'static Mutex<HashMap<String, String>> {
    static CACHE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_key(bundle_id: Option<&str>, pid: i32) -> String {
    bundle_id
        .filter(|id| !id.is_empty())
        .map_or_else(|| format!("pid:{pid}"), str::to_owned)
}

fn cached_or_render_icon(bundle_id: Option<&str>, pid: i32, app: &AnyObject) -> Option<String> {
    let key = cache_key(bundle_id, pid);
    if let Ok(cache) = icon_cache().lock()
        && let Some(hit) = cache.get(&key)
    {
        return Some(hit.clone());
    }
    // SAFETY: `icon` returns an `NSImage *` (nullable).
    let icon: Option<Retained<AnyObject>> = unsafe { msg_send![app, icon] };
    let png_b64 = icon.as_deref().and_then(ns_image_to_png_base64)?;
    if let Ok(mut cache) = icon_cache().lock() {
        if cache.len() >= ICON_CACHE_MAX {
            cache.clear();
        }
        cache.insert(key, png_b64.clone());
    }
    Some(png_b64)
}

fn ns_image_to_png_base64(ns_image: &AnyObject) -> Option<String> {
    let mut proposed = CGRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size: CGSize {
            width: ICON_SIZE_PX as f64,
            height: ICON_SIZE_PX as f64,
        },
    };
    // SAFETY: `CGImageForProposedRect:context:hints:` takes `(NSRect *, NSGraphicsContext *, NSDictionary *)`
    // and returns a `CGImageRef` owned/autoreleased by the `NSImage`.
    let source_cg: *const CGImage = unsafe {
        msg_send![
            ns_image,
            CGImageForProposedRect: &mut proposed,
            context: ptr::null::<AnyObject>(),
            hints: ptr::null::<AnyObject>(),
        ]
    };
    if source_cg.is_null() {
        return None;
    }

    let png_bytes = rasterize_cg_image_to_png(source_cg, ICON_SIZE_PX)?;
    Some(BASE64.encode(png_bytes))
}

fn rasterize_cg_image_to_png(source: *const CGImage, size: usize) -> Option<Vec<u8>> {
    struct SpaceGuard(*mut c_void);
    impl Drop for SpaceGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CGColorSpaceRelease(self.0) };
            }
        }
    }
    struct ContextGuard(*mut c_void);
    impl Drop for ContextGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CGContextRelease(self.0) };
            }
        }
    }
    struct ImageGuard(*const CGImage);
    impl Drop for ImageGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CGImageRelease(self.0) };
            }
        }
    }

    unsafe {
        let space = SpaceGuard(CGColorSpaceCreateDeviceRGB());
        if space.0.is_null() {
            return None;
        }
        let ctx = ContextGuard(CGBitmapContextCreate(
            ptr::null_mut(),
            size,
            size,
            8,
            size * 4,
            space.0,
            BITMAP_INFO_RGBA8,
        ));
        if ctx.0.is_null() {
            return None;
        }
        CGContextSetInterpolationQuality(ctx.0, INTERPOLATION_HIGH);
        let target_rect = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize {
                width: size as f64,
                height: size as f64,
            },
        };
        CGContextDrawImage(ctx.0, target_rect, source);
        let scaled = ImageGuard(CGBitmapContextCreateImage(ctx.0));
        if scaled.0.is_null() {
            return None;
        }

        let mutable_data = CFDataCreateMutable(kCFAllocatorDefault, 0);
        let _data_guard = OwnedCF::new(mutable_data.cast())?;
        let png_uti = CFString::from_static_string("public.png");
        let dest = CGImageDestinationCreateWithData(
            mutable_data,
            png_uti.as_concrete_TypeRef(),
            1,
            ptr::null(),
        );
        let _dest_guard = OwnedCF::new(dest.cast())?;
        CGImageDestinationAddImage(dest, scaled.0, ptr::null());
        if !CGImageDestinationFinalize(dest) {
            return None;
        }
        let len = CFDataGetLength(mutable_data.cast());
        if len <= 0 {
            return None;
        }
        let bytes_ptr = CFDataGetBytePtr(mutable_data.cast());
        if bytes_ptr.is_null() {
            return None;
        }
        let slice = std::slice::from_raw_parts(bytes_ptr, usize::try_from(len).ok()?);
        Some(slice.to_vec())
    }
}

pub(super) fn list_running_apps() -> Result<RunningAppsSnapshot> {
    let accessibility_granted = unsafe { AXIsProcessTrusted() };

    let mut apps = autoreleasepool(|_| query_regular_apps())?;
    let pids: HashSet<i32> = apps.iter().map(|app| app.pid).collect();
    let mut cg_windows = enumerate_cg_windows(&pids);

    for app in &mut apps {
        let mut windows = cg_windows.remove(&app.pid).unwrap_or_default();
        if accessibility_granted {
            augment_windows_with_ax(app.pid, &mut windows);
        }
        app.windows = windows;
    }

    Ok(RunningAppsSnapshot {
        apps,
        accessibility_granted,
    })
}

fn query_regular_apps() -> Result<Vec<RunningApp>> {
    let workspace_cls = AnyClass::get(c"NSWorkspace")
        .ok_or_else(|| CaptureError::Capture("NSWorkspace class is unavailable".to_owned()))?;
    // SAFETY: `sharedWorkspace` and `runningApplications` are standard AppKit selectors.
    let apps_array: Retained<NSArray<AnyObject>> = unsafe {
        let workspace: *mut AnyObject = msg_send![workspace_cls, sharedWorkspace];
        if workspace.is_null() {
            return Err(CaptureError::Capture(
                "NSWorkspace.sharedWorkspace returned nil".to_owned(),
            ));
        }
        msg_send![workspace, runningApplications]
    };

    let mut out = Vec::new();
    for index in 0..apps_array.count() {
        let app = apps_array.objectAtIndex(index);
        // SAFETY: standard `NSRunningApplication` property getters.
        let (policy, terminated, pid, active, name, bundle_id): (
            isize,
            bool,
            i32,
            bool,
            Option<Retained<NSString>>,
            Option<Retained<NSString>>,
        ) = unsafe {
            (
                msg_send![&*app, activationPolicy],
                msg_send![&*app, isTerminated],
                msg_send![&*app, processIdentifier],
                msg_send![&*app, isActive],
                msg_send![&*app, localizedName],
                msg_send![&*app, bundleIdentifier],
            )
        };
        if policy != ACTIVATION_POLICY_REGULAR || terminated || pid <= 0 {
            continue;
        }
        let name = name.map(|s| s.to_string()).unwrap_or_default();
        if name.trim().is_empty() {
            continue;
        }
        let bundle_id = bundle_id
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty());
        let icon_png = cached_or_render_icon(bundle_id.as_deref(), pid, &app);
        out.push(RunningApp {
            pid,
            bundle_id,
            name,
            active,
            icon_png,
            windows: Vec::new(),
        });
    }
    Ok(out)
}

type CFDict = CFDictionary<CFString, CFType>;

fn enumerate_cg_windows(pids: &HashSet<i32>) -> HashMap<i32, Vec<AppWindow>> {
    let mut by_pid: HashMap<i32, Vec<AppWindow>> = HashMap::new();
    let options = kCGWindowListOptionAll | kCGWindowListExcludeDesktopElements;
    let Some(array) = copy_window_info(options, kCGNullWindowID) else {
        return by_pid;
    };

    for item in array.iter() {
        let dict: CFDict =
            unsafe { CFDictionary::wrap_under_get_rule((*item).cast::<c_void>().cast()) };
        let Some(pid) = cf_int_value(&dict, &cf_key(unsafe { kCGWindowOwnerPID })) else {
            continue;
        };
        if !pids.contains(&pid) {
            continue;
        }
        let layer = cf_int_value(&dict, &cf_key(unsafe { kCGWindowLayer })).unwrap_or(-1);
        if layer != 0 {
            continue;
        }
        let Some(window_id) = cf_u32_value(&dict, &cf_key(unsafe { kCGWindowNumber })) else {
            continue;
        };
        if window_id == 0 {
            continue;
        }
        let Some(bounds) = cf_sub_dictionary(&dict, &cf_key(unsafe { kCGWindowBounds })) else {
            continue;
        };
        let Some(width) = cf_number_value(&bounds, &CFString::new("Width")) else {
            continue;
        };
        let Some(height) = cf_number_value(&bounds, &CFString::new("Height")) else {
            continue;
        };
        if width < MIN_WINDOW_EDGE || height < MIN_WINDOW_EDGE {
            continue;
        }
        let title = cf_string_value(&dict, &cf_key(unsafe { kCGWindowName })).unwrap_or_default();
        by_pid.entry(pid).or_default().push(AppWindow {
            window_id,
            title,
            width,
            height,
            minimized: false,
        });
    }
    by_pid
}

fn augment_windows_with_ax(pid: i32, windows: &mut Vec<AppWindow>) {
    let Some(ax_app) = create_ax_app(pid, AX_LIST_TIMEOUT_SECS) else {
        return;
    };
    let Some(ax_windows) = ax_copy_windows(ax_app.as_ax()) else {
        return;
    };

    for ax_win in ax_windows {
        let Some(wid) = ax_window_id(ax_win.as_ax()) else {
            continue;
        };
        let ax_title = ax_copy_string(ax_win.as_ax(), "AXTitle").unwrap_or_default();
        let minimized = ax_copy_bool(ax_win.as_ax(), "AXMinimized").unwrap_or(false);
        if let Some(existing) = windows.iter_mut().find(|w| w.window_id == wid) {
            if !ax_title.is_empty() {
                existing.title = ax_title;
            }
            existing.minimized = minimized;
        } else if let Some(size) = ax_copy_size(ax_win.as_ax())
            && size.width >= MIN_WINDOW_EDGE
            && size.height >= MIN_WINDOW_EDGE
        {
            let subrole = ax_copy_string(ax_win.as_ax(), "AXSubrole");
            if subrole.as_deref().is_none_or(|s| s == "AXStandardWindow") {
                windows.push(AppWindow {
                    window_id: wid,
                    title: ax_title,
                    width: size.width,
                    height: size.height,
                    minimized,
                });
            }
        }
    }
}

/// Converts a Cocoa bottom-left rect (`NSScreen.visibleFrame`) into Quartz/AX
/// top-left coordinates given the primary display's height in points.
fn cocoa_rect_to_quartz(rect: CGRect, primary_height: f64) -> CGRect {
    CGRect {
        origin: CGPoint {
            x: rect.origin.x,
            y: primary_height - (rect.origin.y + rect.size.height),
        },
        size: rect.size,
    }
}

/// Usable work area (excluding menu bar / Dock) of `display_id` in top-left
/// Quartz/AX points.
fn display_usable_rect(display_id: u32) -> Result<CGRect> {
    let from_nsscreen = autoreleasepool(|_| nsscreen_usable_rect(display_id));
    if let Some(rect) = from_nsscreen {
        return Ok(rect);
    }

    let bounds = CGDisplay::new(display_id).bounds();
    if bounds.size.width <= 0.0 || bounds.size.height <= 0.0 {
        return Err(CaptureError::DisplayNotFound(display_id));
    }
    let inset = MENU_BAR_FALLBACK_PT.min((bounds.size.height - 1.0).max(0.0));
    Ok(CGRect {
        origin: CGPoint {
            x: bounds.origin.x,
            y: bounds.origin.y + inset,
        },
        size: CGSize {
            width: bounds.size.width,
            height: (bounds.size.height - inset).max(1.0),
        },
    })
}

fn nsscreen_usable_rect(display_id: u32) -> Option<CGRect> {
    let screen_cls = AnyClass::get(c"NSScreen")?;
    let screens: Retained<NSArray<AnyObject>> = unsafe { msg_send![screen_cls, screens] };
    let count = screens.count();
    if count == 0 {
        return None;
    }
    let primary = screens.objectAtIndex(0);
    let primary_frame: CGRect = unsafe { msg_send![&*primary, frame] };
    let primary_height = primary_frame.size.height;
    if primary_height <= 0.0 {
        return None;
    }
    let screen_number_key = NSString::from_str("NSScreenNumber");
    for index in 0..count {
        let screen = screens.objectAtIndex(index);
        let desc: Option<Retained<AnyObject>> = unsafe { msg_send![&*screen, deviceDescription] };
        let Some(desc) = desc else { continue };
        let num: Option<Retained<AnyObject>> =
            unsafe { msg_send![&*desc, objectForKey: &*screen_number_key] };
        let Some(num) = num else { continue };
        let sid: u32 = unsafe { msg_send![&*num, unsignedIntValue] };
        if sid == display_id {
            let visible: CGRect = unsafe { msg_send![&*screen, visibleFrame] };
            if visible.size.width > 0.0 && visible.size.height > 0.0 {
                return Some(cocoa_rect_to_quartz(visible, primary_height));
            }
        }
    }
    None
}

fn ensure_accessibility() -> Result<()> {
    if unsafe { AXIsProcessTrusted() } {
        Ok(())
    } else {
        Err(CaptureError::Capture(
            "accessibility permission is not granted; enable Accessibility for Zeron in System Settings"
                .to_owned(),
        ))
    }
}

pub(super) fn stage_window_on_display(
    pid: i32,
    window_id: Option<u32>,
    display_id: u32,
) -> Result<StagedWindow> {
    ensure_accessibility()?;
    let target = display_usable_rect(display_id)?;

    let ax_app = create_ax_app(pid, AX_STAGE_TIMEOUT_SECS)
        .ok_or_else(|| CaptureError::Capture(format!("could not access app pid {pid}")))?;
    let ax_win = find_target_window(ax_app.as_ax(), pid, window_id)?;

    let resolved_wid = ax_window_id(ax_win.as_ax()).or(window_id);
    let title = ax_copy_string(ax_win.as_ax(), "AXTitle").filter(|s| !s.is_empty());
    let app_name = app_localized_name(pid)
        .or_else(|| ax_copy_string(ax_app.as_ax(), "AXTitle").filter(|s| !s.is_empty()));
    let was_minimized = ax_copy_bool(ax_win.as_ax(), "AXMinimized").unwrap_or(false);

    let mut original_pos = ax_copy_position(ax_win.as_ax());
    let mut original_size = ax_copy_size(ax_win.as_ax());

    if was_minimized {
        let _ = ax_set_bool(ax_win.as_ax(), "AXMinimized", false);
        thread::sleep(UNMINIMIZE_SETTLE);
        if original_pos.is_none() {
            original_pos = ax_copy_position(ax_win.as_ax());
        }
        if original_size.is_none() {
            original_size = ax_copy_size(ax_win.as_ax());
        }
    }

    let orig_pos = original_pos.unwrap_or(CGPoint { x: 100.0, y: 100.0 });
    let orig_size = original_size.unwrap_or(CGSize {
        width: 800.0,
        height: 600.0,
    });

    // Apply position → size twice to defeat cross-display size clamping when
    // moving from a larger or smaller monitor onto the virtual display.
    apply_window_frame(ax_win.as_ax(), target)?;

    let _ = ax_perform_action(ax_win.as_ax(), "AXRaise");
    activate_app(pid);

    Ok(StagedWindow {
        pid,
        window_id: resolved_wid,
        title,
        app_name,
        original_x: orig_pos.x,
        original_y: orig_pos.y,
        original_width: orig_size.width,
        original_height: orig_size.height,
        was_minimized,
    })
}

pub(super) fn refit_staged_window(staged: &StagedWindow, display_id: u32) -> Result<()> {
    ensure_accessibility()?;
    let target = display_usable_rect(display_id)?;
    let ax_app = create_ax_app(staged.pid, AX_STAGE_TIMEOUT_SECS)
        .ok_or_else(|| CaptureError::Capture(format!("could not access app pid {}", staged.pid)))?;
    let ax_win = find_target_window(ax_app.as_ax(), staged.pid, staged.window_id)?;
    apply_window_frame(ax_win.as_ax(), target)?;
    let _ = ax_perform_action(ax_win.as_ax(), "AXRaise");
    Ok(())
}

pub(super) fn restore_staged_window(staged: &StagedWindow) -> Result<()> {
    if !unsafe { AXIsProcessTrusted() } {
        return Ok(());
    }
    let Some(ax_app) = create_ax_app(staged.pid, AX_STAGE_TIMEOUT_SECS) else {
        return Ok(());
    };
    let Ok(ax_win) = find_target_window(ax_app.as_ax(), staged.pid, staged.window_id) else {
        // Window closed or app exited while staged: nothing left to restore.
        tracing::debug!(
            pid = staged.pid,
            window_id = ?staged.window_id,
            "staged window no longer present on restore"
        );
        return Ok(());
    };
    let saved = CGRect {
        origin: CGPoint {
            x: staged.original_x,
            y: staged.original_y,
        },
        size: CGSize {
            width: staged.original_width,
            height: staged.original_height,
        },
    };
    if let Err(err) = apply_window_frame(ax_win.as_ax(), saved) {
        tracing::debug!(
            pid = staged.pid,
            window_id = ?staged.window_id,
            error = %err,
            "could not restore staged window frame (window may have closed)"
        );
    }
    if staged.was_minimized {
        let _ = ax_set_bool(ax_win.as_ax(), "AXMinimized", true);
    }
    Ok(())
}

fn apply_window_frame(ax_win: AXUIElementRef, rect: CGRect) -> Result<()> {
    let pos_err = ax_set_position(ax_win, rect.origin);
    let size_err = ax_set_size(ax_win, rect.size);
    let _ = ax_set_position(ax_win, rect.origin);
    let _ = ax_set_size(ax_win, rect.size);
    if pos_err != K_AX_ERROR_SUCCESS && size_err != K_AX_ERROR_SUCCESS {
        return Err(CaptureError::Capture(format!(
            "failed to position/resize window (AXError pos={pos_err}, size={size_err})"
        )));
    }
    Ok(())
}

fn create_ax_app(pid: i32, timeout_secs: f32) -> Option<OwnedCF> {
    let elem = unsafe { AXUIElementCreateApplication(pid) };
    let owned = OwnedCF::new(elem.cast())?;
    unsafe {
        let _ = AXUIElementSetMessagingTimeout(owned.as_ax(), timeout_secs);
    }
    Some(owned)
}

fn find_target_window(
    ax_app: AXUIElementRef,
    pid: i32,
    window_id: Option<u32>,
) -> Result<OwnedCF> {
    let windows = ax_copy_windows(ax_app).unwrap_or_default();

    if let Some(target_wid) = window_id {
        for win in windows {
            if ax_window_id(win.as_ax()) == Some(target_wid) {
                return Ok(win);
            }
        }
        return Err(CaptureError::Capture(format!(
            "window {target_wid} was not found for application pid {pid}"
        )));
    }

    // Prefer an AXStandardWindow (non-minimized first), else AXMainWindow, else first window.
    let mut first_standard: Option<usize> = None;
    let mut first_non_minimized_standard: Option<usize> = None;
    for (idx, win) in windows.iter().enumerate() {
        let is_standard =
            ax_copy_string(win.as_ax(), "AXSubrole").as_deref() == Some("AXStandardWindow");
        if is_standard {
            if first_standard.is_none() {
                first_standard = Some(idx);
            }
            let minimized = ax_copy_bool(win.as_ax(), "AXMinimized").unwrap_or(false);
            if !minimized && first_non_minimized_standard.is_none() {
                first_non_minimized_standard = Some(idx);
                break;
            }
        }
    }
    if let Some(idx) = first_non_minimized_standard.or(first_standard) {
        return Ok(windows.into_iter().nth(idx).unwrap());
    }
    if let Some(main_win) = ax_copy_attribute(ax_app, "AXMainWindow") {
        return Ok(main_win);
    }
    windows.into_iter().next().ok_or_else(|| {
        CaptureError::Capture(format!("application pid {pid} has no stageable windows"))
    })
}

fn ax_copy_attribute(elem: AXUIElementRef, attr: &str) -> Option<OwnedCF> {
    let key = CFString::new(attr);
    let mut out: CFTypeRef = ptr::null();
    let err = unsafe { AXUIElementCopyAttributeValue(elem, key.as_concrete_TypeRef(), &mut out) };
    if err != K_AX_ERROR_SUCCESS {
        return None;
    }
    OwnedCF::new(out)
}

fn ax_copy_windows(ax_app: AXUIElementRef) -> Option<Vec<OwnedCF>> {
    let raw = ax_copy_attribute(ax_app, "AXWindows")?;
    let array: CFArray<CFType> =
        unsafe { CFArray::wrap_under_get_rule(raw.as_ptr().cast()) };
    let mut out = Vec::with_capacity(array.len() as usize);
    for item in array.iter() {
        // Retain each element so it outlives `raw`.
        let retained = item.clone();
        let ptr = retained.as_CFTypeRef();
        std::mem::forget(retained);
        if let Some(owned) = OwnedCF::new(ptr) {
            out.push(owned);
        }
    }
    Some(out)
}

fn ax_window_id(ax_win: AXUIElementRef) -> Option<u32> {
    let mut wid: u32 = 0;
    let err = unsafe { _AXUIElementGetWindow(ax_win, &mut wid) };
    (err == K_AX_ERROR_SUCCESS && wid != 0).then_some(wid)
}

fn ax_copy_string(elem: AXUIElementRef, attr: &str) -> Option<String> {
    let raw = ax_copy_attribute(elem, attr)?;
    let cf_type = unsafe { CFType::wrap_under_get_rule(raw.as_ptr()) };
    cf_type.downcast::<CFString>().map(|s| s.to_string())
}

fn ax_copy_bool(elem: AXUIElementRef, attr: &str) -> Option<bool> {
    let raw = ax_copy_attribute(elem, attr)?;
    let cf_type = unsafe { CFType::wrap_under_get_rule(raw.as_ptr()) };
    cf_type.downcast::<CFBoolean>().map(bool::from)
}

fn ax_set_bool(elem: AXUIElementRef, attr: &str, value: bool) -> AXError {
    let key = CFString::new(attr);
    let cf_bool = if value {
        CFBoolean::true_value()
    } else {
        CFBoolean::false_value()
    };
    unsafe {
        AXUIElementSetAttributeValue(
            elem,
            key.as_concrete_TypeRef(),
            cf_bool.as_CFTypeRef(),
        )
    }
}

fn ax_copy_position(elem: AXUIElementRef) -> Option<CGPoint> {
    let raw = ax_copy_attribute(elem, "AXPosition")?;
    let mut point = CGPoint { x: 0.0, y: 0.0 };
    let ok = unsafe {
        AXValueGetValue(
            raw.as_ax(),
            K_AX_VALUE_CGPOINT_TYPE,
            (&mut point as *mut CGPoint).cast(),
        )
    };
    ok.then_some(point)
}

fn ax_copy_size(elem: AXUIElementRef) -> Option<CGSize> {
    let raw = ax_copy_attribute(elem, "AXSize")?;
    let mut size = CGSize {
        width: 0.0,
        height: 0.0,
    };
    let ok = unsafe {
        AXValueGetValue(
            raw.as_ax(),
            K_AX_VALUE_CGSIZE_TYPE,
            (&mut size as *mut CGSize).cast(),
        )
    };
    ok.then_some(size)
}

fn ax_set_position(elem: AXUIElementRef, point: CGPoint) -> AXError {
    let value = unsafe {
        AXValueCreate(
            K_AX_VALUE_CGPOINT_TYPE,
            (&point as *const CGPoint).cast(),
        )
    };
    let Some(owned) = OwnedCF::new(value.cast()) else {
        return -1;
    };
    let key = CFString::new("AXPosition");
    unsafe { AXUIElementSetAttributeValue(elem, key.as_concrete_TypeRef(), owned.as_ptr()) }
}

fn ax_set_size(elem: AXUIElementRef, size: CGSize) -> AXError {
    let value = unsafe {
        AXValueCreate(K_AX_VALUE_CGSIZE_TYPE, (&size as *const CGSize).cast())
    };
    let Some(owned) = OwnedCF::new(value.cast()) else {
        return -1;
    };
    let key = CFString::new("AXSize");
    unsafe { AXUIElementSetAttributeValue(elem, key.as_concrete_TypeRef(), owned.as_ptr()) }
}

fn ax_perform_action(elem: AXUIElementRef, action: &str) -> AXError {
    let action = CFString::new(action);
    unsafe { AXUIElementPerformAction(elem, action.as_concrete_TypeRef()) }
}

fn app_localized_name(pid: i32) -> Option<String> {
    autoreleasepool(|_| {
        let cls = AnyClass::get(c"NSRunningApplication")?;
        let app: Option<Retained<AnyObject>> =
            unsafe { msg_send![cls, runningApplicationWithProcessIdentifier: pid] };
        let app = app?;
        let name: Option<Retained<NSString>> = unsafe { msg_send![&*app, localizedName] };
        name.map(|s| s.to_string()).filter(|s| !s.is_empty())
    })
}

fn activate_app(pid: i32) {
    autoreleasepool(|_| {
        let Some(cls) = AnyClass::get(c"NSRunningApplication") else {
            return;
        };
        let app: Option<Retained<AnyObject>> =
            unsafe { msg_send![cls, runningApplicationWithProcessIdentifier: pid] };
        if let Some(app) = app {
            let _: bool = unsafe { msg_send![&*app, activateWithOptions: ACTIVATE_IGNORING_OTHER_APPS] };
        }
    });
}

fn cf_key(key: CFStringRef) -> CFString {
    unsafe { CFString::wrap_under_get_rule(key) }
}

fn cf_string_value(dict: &CFDict, key: &CFString) -> Option<String> {
    dict.find(key)
        .and_then(|v| v.downcast::<CFString>())
        .map(|s| s.to_string())
}

fn cf_number_value(dict: &CFDict, key: &CFString) -> Option<f64> {
    dict.find(key)
        .and_then(|v| v.downcast::<CFNumber>())
        .and_then(|n| n.to_f64())
}

fn cf_int_value(dict: &CFDict, key: &CFString) -> Option<i32> {
    dict.find(key)
        .and_then(|v| v.downcast::<CFNumber>())
        .and_then(|n| n.to_i64())
        .and_then(|n| i32::try_from(n).ok())
}

fn cf_u32_value(dict: &CFDict, key: &CFString) -> Option<u32> {
    dict.find(key)
        .and_then(|v| v.downcast::<CFNumber>())
        .and_then(|n| n.to_i64())
        .and_then(|n| u32::try_from(n).ok())
}

fn cf_sub_dictionary(dict: &CFDict, key: &CFString) -> Option<CFDict> {
    let nested = dict
        .find(key)
        .and_then(|v| v.downcast::<CFDictionary<*const c_void, *const c_void>>())?;
    Some(unsafe { CFDictionary::wrap_under_get_rule(nested.as_concrete_TypeRef()) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cocoa_visible_frame_converts_to_quartz_top_left() {
        // Primary 1920x1080 with 28pt menu bar and 70pt dock.
        let primary = cocoa_rect_to_quartz(
            CGRect {
                origin: CGPoint { x: 0.0, y: 70.0 },
                size: CGSize {
                    width: 1920.0,
                    height: 982.0,
                },
            },
            1080.0,
        );
        assert_eq!(primary.origin.x, 0.0);
        assert_eq!(primary.origin.y, 28.0);
        assert_eq!(primary.size.width, 1920.0);
        assert_eq!(primary.size.height, 982.0);

        // Secondary virtual display to the right of primary, taller (640x1244),
        // top-aligned with primary, 28pt menu bar, no dock.
        let secondary = cocoa_rect_to_quartz(
            CGRect {
                origin: CGPoint {
                    x: 1920.0,
                    y: -164.0,
                },
                size: CGSize {
                    width: 640.0,
                    height: 1216.0,
                },
            },
            1080.0,
        );
        assert_eq!(secondary.origin.x, 1920.0);
        assert_eq!(secondary.origin.y, 28.0);
        assert_eq!(secondary.size.width, 640.0);
        assert_eq!(secondary.size.height, 1216.0);
    }

    #[test]
    fn list_running_apps_returns_regular_apps_with_png_icons() {
        let snapshot = list_running_apps().expect("list_running_apps");
        // On a live macOS desktop at least Finder is always running, and if an
        // icon was rendered it must decode as valid PNG bytes.
        for app in &snapshot.apps {
            assert!(app.pid > 0);
            assert!(!app.name.trim().is_empty());
            if let Some(ref b64) = app.icon_png {
                let bytes = BASE64.decode(b64).expect("valid base64 icon");
                assert!(
                    bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
                    "icon for {} is not PNG",
                    app.name
                );
            }
        }
    }

    #[test]
    fn display_usable_rect_resolves_main_display() {
        let main_id = CGDisplay::main().id;
        let rect = display_usable_rect(main_id).expect("usable rect for main display");
        assert!(rect.size.width > 0.0);
        assert!(rect.size.height > 0.0);
    }
}

//! Pictures of a single window, and clicks at a spot in one.

use anyhow::{Context, Result, anyhow};
use core_foundation::{
    base::{CFType, TCFType},
    dictionary::CFDictionary,
    number::CFNumber,
    string::CFString,
};
use core_graphics::{
    display::CGDisplay,
    event::{CGEvent, CGEventTapLocation, CGEventType, CGMouseButton},
    event_source::{CGEventSource, CGEventSourceStateID},
    geometry::{CGPoint, CGRect},
    window::{
        copy_window_info, kCGNullWindowID, kCGWindowListExcludeDesktopElements,
        kCGWindowListOptionOnScreenOnly,
    },
};
use objc2::AnyThread;
use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep};
use objc2_core_graphics as cg;
use objc2_foundation::{NSDataBase64EncodingOptions, NSDictionary};
use std::{sync::Once, thread::sleep, time::Duration};

/// Smaller windows are tooltips and the like.
const SMALLEST: f64 = 120.0;

/// Kept in memory only.
pub struct Picture {
    /// A JPEG.
    pub base64: String,
    bounds: CGRect,
}

/// The front window of an app. `None` without the Screen Recording permission,
/// which macOS asks the user for the first time.
pub fn picture(pid: i32) -> Option<Picture> {
    if !cg::CGPreflightScreenCaptureAccess() {
        static ASK: Once = Once::new();
        ASK.call_once(|| {
            tracing::info!("no picture: Screen Recording isn't allowed yet");
            cg::CGRequestScreenCaptureAccess();
        });
        return None;
    }
    let (id, bounds) = front_window(pid)?;
    // Null, for all of the window.
    let all = objc2_foundation::NSRect::new(
        objc2_foundation::NSPoint::new(f64::INFINITY, f64::INFINITY),
        objc2_foundation::NSSize::new(0.0, 0.0),
    );
    #[allow(deprecated)]
    let image = cg::CGWindowListCreateImage(
        all,
        cg::CGWindowListOption::OptionIncludingWindow,
        id,
        cg::CGWindowImageOption::BoundsIgnoreFraming | cg::CGWindowImageOption::NominalResolution,
    )?;
    let bitmap = NSBitmapImageRep::initWithCGImage(NSBitmapImageRep::alloc(), &image);
    // SAFETY: no properties, so none of a wrong type.
    let jpeg = unsafe {
        bitmap.representationUsingType_properties(NSBitmapImageFileType::JPEG, &NSDictionary::new())
    }?;
    let base64 = jpeg.base64EncodedStringWithOptions(NSDataBase64EncodingOptions::empty());
    Some(Picture {
        base64: base64.to_string(),
        bounds,
    })
}

fn front_window(pid: i32) -> Option<(u32, CGRect)> {
    let options = kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements;
    // Front to back.
    let windows = copy_window_info(options, kCGNullWindowID)?;
    windows.iter().find_map(|window| {
        // SAFETY: the list holds dictionaries with string keys, alive as long as it.
        let window: CFDictionary<CFString, CFType> =
            unsafe { CFDictionary::wrap_under_get_rule(*window as *const _) };
        let number = |key: &str| {
            let value = window.find(CFString::new(key))?;
            value.downcast::<CFNumber>()?.to_i64()
        };
        if number("kCGWindowOwnerPID")? != i64::from(pid) || number("kCGWindowLayer")? != 0 {
            return None;
        }
        let bounds = window.find(CFString::new("kCGWindowBounds"))?;
        let bounds = CGRect::from_dict_representation(&bounds.downcast::<CFDictionary>()?)?;
        let is_large = bounds.size.width >= SMALLEST && bounds.size.height >= SMALLEST;
        let id = u32::try_from(number("kCGWindowNumber")?).ok()?;
        is_large.then_some((id, bounds))
    })
}

impl Picture {
    /// The place on screen of a point given as fractions of the picture.
    pub fn spot(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        let is_inside = (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y);
        is_inside.then_some((
            self.bounds.origin.x + x * self.bounds.size.width,
            self.bounds.origin.y + y * self.bounds.size.height,
        ))
    }
}

/// Moves the pointer there, to show where a click would go.
pub fn point_at((x, y): (f64, f64)) {
    let _ = CGDisplay::warp_mouse_cursor_position(CGPoint::new(x, y));
}

/// Clicks there, if the app with `pid` is still in front.
pub fn click(pid: i32, (x, y): (f64, f64)) -> Result<()> {
    anyhow::ensure!(
        super::ax::is_front(pid),
        "the window isn't in front any more"
    );
    let event = |kind| {
        let source = CGEventSource::new(CGEventSourceStateID::Private).ok()?;
        CGEvent::new_mouse_event(source, kind, CGPoint::new(x, y), CGMouseButton::Left).ok()
    };
    // Build both first, so the button never goes down without coming up.
    let (down, up) = event(CGEventType::LeftMouseDown)
        .zip(event(CGEventType::LeftMouseUp))
        .context("macOS refused to create a click")
        .map_err(|e| anyhow!(e))?;
    down.post(CGEventTapLocation::HID);
    sleep(Duration::from_millis(40));
    up.post(CGEventTapLocation::HID);
    Ok(())
}

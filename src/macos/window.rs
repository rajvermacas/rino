//! Running apps, their stacking order, and bringing a target to the front.

use super::ax::{Element, Target};
use core_foundation::{
    base::{CFType, TCFType},
    dictionary::CFDictionary,
    number::CFNumber,
    string::CFString,
};
use core_graphics::window::{
    copy_window_info, kCGNullWindowID, kCGWindowLayer, kCGWindowListExcludeDesktopElements,
    kCGWindowListOptionOnScreenOnly, kCGWindowOwnerPID,
};
use objc2_app_kit::{NSApplicationActivationPolicy, NSRunningApplication, NSWorkspace};
use std::{
    thread::sleep,
    time::{Duration, Instant},
};

pub struct App {
    pub pid: i32,
    pub name: String,
    pub bundle_id: String,
}

pub fn running_apps() -> Vec<App> {
    let me = std::process::id() as i32;
    NSWorkspace::sharedWorkspace()
        .runningApplications()
        .iter()
        .filter(|app| app.activationPolicy() == NSApplicationActivationPolicy::Regular)
        .map(|app| App {
            pid: app.processIdentifier(),
            name: name(&app),
            bundle_id: app
                .bundleIdentifier()
                .map(|s| s.to_string())
                .unwrap_or_default(),
        })
        .filter(|app| app.pid != me)
        .collect()
}

/// The name on disk, which is what people say: VS Code calls itself "Code" but
/// is installed as "Visual Studio Code".
fn name(app: &NSRunningApplication) -> String {
    let file = app.bundleURL().and_then(|url| url.lastPathComponent());
    let name = file.or_else(|| app.localizedName());
    let name = name.map(|s| s.to_string()).unwrap_or_default();
    name.trim_end_matches(".app").to_owned()
}

/// Process IDs of on-screen windows, frontmost first.
pub fn front_to_back() -> Vec<i32> {
    let options = kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements;
    let Some(windows) = copy_window_info(options, kCGNullWindowID) else {
        return Vec::new();
    };
    let mut pids = Vec::new();
    for window in windows.iter() {
        // SAFETY: the array holds dictionaries with string keys, and the two
        // keys are constants exported by CoreGraphics.
        let (layer, pid) = unsafe {
            let window = CFDictionary::<CFString, CFType>::wrap_under_get_rule(*window as *const _);
            let number = |key| {
                window
                    .find(CFString::wrap_under_get_rule(key))
                    .and_then(|v| v.downcast::<CFNumber>())
                    .and_then(|n| n.to_i32())
            };
            (number(kCGWindowLayer), number(kCGWindowOwnerPID))
        };
        if let (Some(0), Some(pid)) = (layer, pid)
            && !pids.contains(&pid)
        {
            pids.push(pid);
        }
    }
    pids
}

/// Focuses the target and reports whether it really has the keyboard.
pub fn activate(target: &Target) -> bool {
    if target.has_focus() {
        return true;
    }
    let app = Element::app(target.pid);
    if target.window.flag("AXMinimized") == Some(true) {
        target.window.set_flag("AXMinimized", false);
    }
    target.window.raise();
    target.window.set_flag("AXMain", true);
    app.set_flag("AXFrontmost", true);
    let deadline = Instant::now() + Duration::from_millis(1000);
    while Instant::now() < deadline {
        if let Some(input) = &target.input {
            input.set_flag("AXFocused", true);
        }
        sleep(Duration::from_millis(50));
        if target.has_focus() {
            return true;
        }
    }
    false
}

/// Brings an app back to the front.
pub fn restore(pid: i32) {
    Element::app(pid).set_flag("AXFrontmost", true);
}

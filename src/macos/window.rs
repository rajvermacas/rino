//! Running apps, their stacking order, and bringing a target to the front.

use super::ax::{Element, Target};
use anyhow::{Context, Result, bail, ensure};
use core_foundation::{
    base::{CFType, TCFType},
    boolean::CFBoolean,
    dictionary::{CFDictionary, CFDictionaryRef},
    number::CFNumber,
    string::CFString,
};
use core_graphics::display::CGDisplay;
use core_graphics::window::{
    copy_window_info, kCGNullWindowID, kCGWindowLayer, kCGWindowListExcludeDesktopElements,
    kCGWindowListOptionOnScreenOnly, kCGWindowOwnerPID,
};
use objc2_app_kit::{NSApplicationActivationPolicy, NSRunningApplication, NSWorkspace};
use objc2_foundation::{NSString, NSURL};
use std::{
    path::{Path, PathBuf},
    thread::sleep,
    time::{Duration, Instant},
};

#[derive(Clone)]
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

/// An app on this Mac, running or not.
pub struct Installed {
    pub name: String,
    path: PathBuf,
}

/// Where apps are. Safari is in the third.
const APP_FOLDERS: &[&str] = &[
    "/Applications",
    "/System/Applications",
    "/System/Volumes/Preboot/Cryptexes/App/System/Applications",
];

/// Every app in the usual folders and one folder below, except Rino.
pub fn installed_apps() -> Vec<Installed> {
    let entries = |folder: &Path| -> Vec<PathBuf> {
        let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
        entries.map(|e| e.path()).collect()
    };
    let is_app = |path: &PathBuf| path.extension().is_some_and(|e| e == "app");
    let home = std::env::var_os("HOME").map(|home| Path::new(&home).join("Applications"));
    let mut paths = vec![PathBuf::from("/System/Library/CoreServices/Finder.app")];
    for folder in APP_FOLDERS.iter().map(PathBuf::from).chain(home) {
        let (apps, others): (Vec<_>, Vec<_>) = entries(&folder).into_iter().partition(is_app);
        paths.extend(apps);
        paths.extend(others.iter().flat_map(|f| entries(f)).filter(is_app));
    }
    let mut apps: Vec<Installed> = paths
        .into_iter()
        .filter_map(|path| {
            let name = path.file_stem()?.to_str()?.to_owned();
            (name != "Rino").then_some(Installed { name, path })
        })
        .collect();
    apps.sort_by(|a, b| a.name.cmp(&b.name));
    apps.dedup_by(|a, b| a.name == b.name);
    apps
}

/// Opens an app or brings it to the front, and waits until it is there.
pub fn open(app: &Installed) -> Result<App> {
    // macOS sometimes gives the front back to the previous app.
    for patience in [2, 3] {
        let status = std::process::Command::new("/usr/bin/open")
            .arg(&app.path)
            .status()?;
        ensure!(status.success(), "couldn't open {}", app.name);
        let deadline = Instant::now() + Duration::from_secs(patience);
        while Instant::now() < deadline {
            let running = running_apps().into_iter().find(|a| a.name == app.name);
            if let Some(running) = running
                && Element::app(running.pid).flag("AXFrontmost") == Some(true)
            {
                return Ok(running);
            }
            sleep(Duration::from_millis(50));
        }
    }
    bail!("{} didn't come to the front", app.name)
}

/// Goes to a website, in the browser in front or else the default one.
pub fn open_site(address: &str) -> Result<()> {
    let url = reqwest::Url::parse(address)?;
    ensure!(
        matches!(url.scheme(), "https" | "http") && url.has_host(),
        "not a website: {address}"
    );
    let front = running_apps()
        .into_iter()
        .find(|a| Element::app(a.pid).flag("AXFrontmost") == Some(true));
    let ns_url = NSURL::URLWithString(&NSString::from_str(url.as_str())).context("bad address")?;
    let browsers = NSWorkspace::sharedWorkspace().URLsForApplicationsToOpenURL(&ns_url);
    let is_browser = |app: &App| {
        browsers.iter().any(|b| {
            let file = b.lastPathComponent().map(|s| s.to_string());
            file.is_some_and(|f| f.trim_end_matches(".app") == app.name)
        })
    };
    let mut open = std::process::Command::new("/usr/bin/open");
    if let Some(browser) = front.filter(is_browser) {
        open.args(["-b", &browser.bundle_id]);
    }
    let status = open.arg(url.as_str()).status()?;
    ensure!(status.success(), "couldn't open {address}");
    Ok(())
}

/// Whether the display is off or the screen is locked, so nobody is working here.
pub fn is_away() -> bool {
    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn CGSessionCopyCurrentDictionary() -> CFDictionaryRef;
    }
    if CGDisplay::main().is_asleep() {
        return true;
    }
    // SAFETY: the call takes nothing and returns null or an owned dictionary, whose
    // keys are strings.
    let session = unsafe {
        let session = CGSessionCopyCurrentDictionary();
        if session.is_null() {
            return false;
        }
        CFDictionary::<CFString, CFType>::wrap_under_create_rule(session)
    };
    let locked = session.find(CFString::from_static_string("CGSSessionScreenIsLocked"));
    locked.is_some_and(|l| l.downcast::<CFBoolean>().is_some_and(bool::from))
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

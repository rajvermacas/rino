//! Accessibility: which windows and text inputs exist, and which are editable.

use super::window::App;
use crate::router::{self, Candidate};
use accessibility_sys as sys;
use core_foundation::{
    array::CFArray,
    base::{CFType, TCFType},
    boolean::CFBoolean,
    dictionary::CFDictionary,
    string::CFString,
};
use std::{
    collections::{HashMap, VecDeque},
    hash::{DefaultHasher, Hash, Hasher},
    ptr, thread,
    time::{Duration, Instant},
};

/// Terminals expose their screen as a text area whose value can't be set, yet
/// they accept a paste.
const TERMINALS: &[&str] = &[
    "com.apple.Terminal",
    "com.googlecode.iterm2",
    "com.mitchellh.ghostty",
    "dev.warp.Warp-Stable",
    "net.kovidgoyal.kitty",
    "org.alacritty",
    "com.github.wez.wezterm",
];
/// Limits on looking for inputs in a window that isn't focused.
const OTHER_WINDOW: Limits = Limits {
    inputs: 3,
    nodes: 400,
    time: Duration::from_millis(200),
};
/// The same for the window the speaker is in, where the choice is among them.
const THIS_WINDOW: Limits = Limits {
    inputs: 12,
    nodes: 3000,
    time: Duration::from_millis(400),
};
/// How long an Electron app gets to describe its window.
const ELECTRON_WAIT: Duration = Duration::from_millis(800);

/// The same for what can be clicked.
const CONTROLS_TIME: Duration = Duration::from_millis(900);
const MAX_CONTROLS: usize = 150;
const CONTROLS: &[&str] = &[
    "AXButton",
    "AXLink",
    "AXTab",
    "AXRadioButton",
    "AXCheckBox",
    "AXMenuButton",
    "AXPopUpButton",
];

struct Limits {
    inputs: usize,
    nodes: usize,
    time: Duration,
}

fn is_terminal(bundle_id: &str) -> bool {
    TERMINALS.contains(&bundle_id)
}

/// Whether a pasted newline could run a command. Editors label their built-in
/// terminals, e.g. "Terminal 1, zsh".
pub fn runs_commands(candidate: &Candidate) -> bool {
    let label = candidate.ax_label_or_placeholder.to_lowercase();
    is_terminal(&candidate.bundle_id) || label.starts_with("terminal")
}

pub fn is_trusted() -> bool {
    // SAFETY: takes no arguments and only reads this process's permission.
    unsafe { sys::AXIsProcessTrusted() }
}

/// Has macOS list Rino under Accessibility and tell the user to turn it on.
pub fn ask_for_trust() {
    // SAFETY: the constant is set by the framework, which is loaded.
    let prompt = unsafe { CFString::wrap_under_get_rule(sys::kAXTrustedCheckOptionPrompt) };
    let options = CFDictionary::from_CFType_pairs(&[(prompt, CFBoolean::true_value())]);
    // SAFETY: the options are a live dictionary of the documented kind.
    unsafe { sys::AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef()) };
}

/// An `AXUIElement`. Equality asks macOS whether both name the same element.
#[derive(Clone, Debug, PartialEq)]
pub struct Element(CFType);

// SAFETY: an AXUIElement is an immutable reference to something in another
// process. CF reference counts are atomic, and each call is its own message.
unsafe impl Send for Element {}

impl Element {
    pub fn app(pid: i32) -> Self {
        // SAFETY: the call returns a new, owned, non-null element for any pid.
        let element = unsafe {
            let raw = sys::AXUIElementCreateApplication(pid);
            Self(CFType::wrap_under_create_rule(raw as *const _))
        };
        // SAFETY: the element is live. An unresponsive app must not stall us.
        unsafe { sys::AXUIElementSetMessagingTimeout(element.raw(), 0.25) };
        element
    }

    fn raw(&self) -> sys::AXUIElementRef {
        self.0.as_CFTypeRef() as sys::AXUIElementRef
    }

    fn attr(&self, name: &str) -> Option<CFType> {
        let name = CFString::new(name);
        let mut value = ptr::null();
        // SAFETY: all pointers are live; on success `value` is owned by us.
        unsafe {
            let err = sys::AXUIElementCopyAttributeValue(
                self.raw(),
                name.as_concrete_TypeRef(),
                &mut value,
            );
            (err == sys::kAXErrorSuccess && !value.is_null())
                .then(|| CFType::wrap_under_create_rule(value))
        }
    }

    fn element(&self, name: &str) -> Option<Self> {
        let value = self.attr(name)?;
        // SAFETY: no arguments; returns the type's constant ID.
        (value.type_of() == unsafe { sys::AXUIElementGetTypeID() }).then_some(Self(value))
    }

    fn elements(&self, name: &str) -> Vec<Self> {
        let Some(array) = self.attr(name).and_then(|v| v.downcast_into::<CFArray>()) else {
            return Vec::new();
        };
        array
            .iter()
            // SAFETY: a CFArray of elements holds live CF objects; we retain each.
            .map(|item| Self(unsafe { CFType::wrap_under_get_rule(*item) }))
            .collect()
    }

    fn text(&self, name: &str) -> Option<String> {
        let text = self.attr(name)?.downcast_into::<CFString>()?.to_string();
        (!text.trim().is_empty()).then_some(text)
    }

    pub fn flag(&self, name: &str) -> Option<bool> {
        self.attr(name)?
            .downcast_into::<CFBoolean>()
            .map(bool::from)
    }

    pub fn set_flag(&self, name: &str, value: bool) {
        let name = CFString::new(name);
        let value = CFBoolean::from(value);
        // SAFETY: all arguments are live CF objects. Failure is caught later,
        // when the caller checks that the focus really moved.
        unsafe {
            sys::AXUIElementSetAttributeValue(
                self.raw(),
                name.as_concrete_TypeRef(),
                value.as_CFTypeRef(),
            );
        }
    }

    fn perform(&self, action: &str) -> bool {
        let action = CFString::new(action);
        // SAFETY: both arguments are live.
        let err =
            unsafe { sys::AXUIElementPerformAction(self.raw(), action.as_concrete_TypeRef()) };
        err == sys::kAXErrorSuccess
    }

    pub fn raise(&self) {
        self.perform("AXRaise");
    }

    /// Clicks a control. An app that answers late, because the click keeps it busy,
    /// counts as failed.
    pub fn press(&self) -> bool {
        self.perform("AXPress")
    }

    /// What can be clicked under this window, by name, nearest first. Of several with
    /// one name only the first.
    fn controls(&self) -> Vec<(String, Self)> {
        let deadline = Instant::now() + CONTROLS_TIME;
        let mut queue = VecDeque::from([self.clone()]);
        let mut found: Vec<(String, Self)> = Vec::new();
        while let Some(node) = queue.pop_front() {
            if found.len() == MAX_CONTROLS || Instant::now() > deadline {
                break;
            }
            let role = node.text("AXRole").unwrap_or_default();
            if CONTROLS.contains(&role.as_str()) {
                let name = ["AXTitle", "AXDescription", "AXHelp", "AXValue"]
                    .iter()
                    .find_map(|name| node.text(name))
                    .map(|name| name.chars().take(80).collect::<String>());
                if let Some(name) = name
                    && node.flag("AXEnabled") != Some(false)
                    && found.iter().all(|(other, _)| *other != name)
                {
                    found.push((name, node.clone()));
                }
            }
            queue.extend(node.elements("AXChildren"));
        }
        found
    }

    fn is_settable(&self, name: &str) -> bool {
        let name = CFString::new(name);
        let mut settable = 0;
        // SAFETY: all pointers are live for the call.
        let err = unsafe {
            sys::AXUIElementIsAttributeSettable(
                self.raw(),
                name.as_concrete_TypeRef(),
                &mut settable,
            )
        };
        err == sys::kAXErrorSuccess && settable != 0
    }

    pub fn is_editable(&self, bundle_id: &str) -> bool {
        let role = self.text("AXRole").unwrap_or_default();
        let is_text = matches!(
            role.as_str(),
            "AXTextArea" | "AXTextField" | "AXComboBox" | "AXSearchField"
        );
        is_text
            && self.text("AXSubrole").as_deref() != Some("AXSecureTextField")
            && self.flag("AXEnabled") != Some(false)
            && (is_terminal(bundle_id)
                || self.is_settable("AXValue")
                || self.element("AXEditableAncestor").is_some())
    }

    fn label(&self) -> String {
        ["AXPlaceholderValue", "AXDescription", "AXTitle"]
            .iter()
            .find_map(|name| self.text(name))
            .map(|label| label.chars().take(80).collect())
            .unwrap_or_default()
    }

    /// Editable inputs under this window, nearest first. Toolbars are skipped:
    /// a browser's address bar is not where a prompt belongs.
    fn inputs(&self, bundle_id: &str, limits: &Limits) -> Vec<Self> {
        let deadline = Instant::now() + limits.time;
        let mut queue = VecDeque::from([self.clone()]);
        let mut found = Vec::new();
        for _ in 0..limits.nodes {
            let Some(node) = queue.pop_front() else { break };
            if found.len() == limits.inputs || Instant::now() > deadline {
                break;
            }
            if node.text("AXRole").as_deref() == Some("AXToolbar") {
                continue;
            }
            if node.is_editable(bundle_id) {
                found.push(node);
            } else {
                queue.extend(node.elements("AXChildren"));
            }
        }
        found
    }
}

/// A candidate with the live handles needed to focus it.
#[derive(Clone)]
pub struct Target {
    pub info: Candidate,
    pub pid: i32,
    pub window: Element,
    /// None when only the window is known.
    pub input: Option<Element>,
}

impl Target {
    /// Whether typing now would land in this target.
    pub fn has_focus(&self) -> bool {
        let app = Element::app(self.pid);
        let Some(focused) = app.element("AXFocusedUIElement") else {
            return false;
        };
        app.flag("AXFrontmost") == Some(true)
            && focused.is_editable(&self.info.bundle_id)
            && match &self.input {
                Some(input) => *input == focused,
                None => app.element("AXFocusedWindow").as_ref() == Some(&self.window),
            }
    }
}

/// The window in front and, if typing would land in one, its input.
pub struct Focus {
    app: App,
    window: Element,
    input: Option<Element>,
}

/// The window in front. When the app in front has none, such as an app that is only in
/// the menu bar, or is Rino itself, it is the topmost window that can be seen.
pub fn focus() -> Option<Focus> {
    let apps = super::window::running_apps();
    let is_front = |a: &&App| Element::app(a.pid).flag("AXFrontmost") == Some(true);
    let front = apps.iter().find(is_front).and_then(focus_of);
    front.or_else(|| {
        let seen = super::window::front_to_back();
        seen.iter()
            .filter_map(|pid| apps.iter().find(|a| a.pid == *pid))
            .find_map(focus_of)
    })
}

fn focus_of(app: &App) -> Option<Focus> {
    let element = Element::app(app.pid);
    Some(Focus {
        window: element
            .element("AXFocusedWindow")
            .filter(|w| w.flag("AXMinimized") != Some(true))?,
        input: element
            .element("AXFocusedUIElement")
            .filter(|e| e.is_editable(&app.bundle_id)),
        app: app.clone(),
    })
}

impl Focus {
    /// For the log.
    pub fn describe(&self) -> String {
        let title = self.window.text("AXTitle").unwrap_or_default();
        format!("{} “{title}”", self.app.name)
    }

    pub fn pid(&self) -> i32 {
        self.app.pid
    }

    /// Whether this window is still the one in front.
    pub fn is_current(&self) -> bool {
        focus().is_some_and(|now| now.window == self.window)
    }

    /// Whether key presses go to this window.
    pub fn has_keyboard(&self) -> bool {
        Element::app(self.app.pid).flag("AXFrontmost") == Some(true) && self.is_current()
    }

    pub fn title(&self) -> String {
        self.window.text("AXTitle").unwrap_or_default()
    }

    pub fn app_name(&self) -> &str {
        &self.app.name
    }

    /// What can be clicked in this window.
    pub fn controls(&self) -> Vec<(String, Element)> {
        // Electron apps leave out their controls until asked, other apps ignore it.
        Element::app(self.app.pid).set_flag("AXManualAccessibility", true);
        let deadline = Instant::now() + ELECTRON_WAIT;
        loop {
            let controls = self.window.controls();
            // The buttons to close, zoom and minimise a window have no name.
            if !controls.is_empty() || Instant::now() > deadline {
                return controls;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    pub fn is_in(&self, window: &Element) -> bool {
        self.window == *window
    }

    /// The inputs of this window. The one that had the cursor comes first and is the
    /// focused one, wherever the keyboard is now. A window's only input counts too.
    pub fn targets(&self) -> Vec<Target> {
        let bundle_id = &self.app.bundle_id;
        let app = Element::app(self.app.pid);
        // Web pages replace their inputs now and then, so look again if it is gone.
        let input = self.input.clone().filter(|i| i.is_editable(bundle_id));
        let input = input.or_else(|| {
            let is_same = app.element("AXFocusedWindow").as_ref() == Some(&self.window);
            app.element("AXFocusedUIElement")
                .filter(|e| is_same && e.is_editable(bundle_id))
        });
        // Electron apps leave out their inputs until asked, other apps ignore it.
        app.set_flag("AXManualAccessibility", true);
        let deadline = Instant::now() + ELECTRON_WAIT;
        let mut inputs = self.window.inputs(bundle_id, &THIS_WINDOW);
        while input.is_none() && inputs.is_empty() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(100));
            inputs = self.window.inputs(bundle_id, &THIS_WINDOW);
        }
        inputs.retain(|i| Some(i) != input.as_ref());
        let has_cursor = input.is_some() || inputs.len() == 1;
        let title = self.window.text("AXTitle").unwrap_or_default();
        input
            .into_iter()
            .chain(inputs)
            .enumerate()
            .map(|(i, input)| Target {
                info: Candidate {
                    id: format!("{}{i}", router::BOX_ID),
                    app_name: self.app.name.clone(),
                    bundle_id: bundle_id.clone(),
                    window_title: title.clone(),
                    ax_role: input.text("AXRole").unwrap_or_default(),
                    ax_label_or_placeholder: input.label(),
                    is_editable: true,
                    is_focused: i == 0 && has_cursor,
                    recency_rank: 0,
                },
                pid: self.app.pid,
                window: self.window.clone(),
                input: Some(input),
            })
            .collect()
    }
}

/// Waits until typing would land in an input of `app`, which was just opened. If it
/// has none focused, focuses its first one. `None` if it has no input at all.
pub fn focus_input(app: &App, patience: Duration) -> Option<Focus> {
    let deadline = Instant::now() + patience;
    // A browser or editor focuses an input by itself, but takes a moment.
    let own_choice = Instant::now() + Duration::from_millis(700);
    Element::app(app.pid).set_flag("AXManualAccessibility", true);
    while Instant::now() < deadline {
        // A dialog to open a file has a search box, but it isn't for the message.
        let window = Element::app(app.pid).element("AXFocusedWindow");
        if window.is_some_and(|w| w.text("AXIdentifier").as_deref() == Some("open-panel")) {
            thread::sleep(Duration::from_millis(100));
            continue;
        }
        if let Some(focus) = focus().filter(|f| f.app.pid == app.pid && f.input.is_some()) {
            return Some(focus);
        }
        if Instant::now() > own_choice
            && let Some(input) = windows(app.pid, &app.bundle_id)
                .into_iter()
                .find_map(|(_, input, _)| input)
        {
            input.set_flag("AXFocused", true);
        }
        thread::sleep(Duration::from_millis(100));
    }
    None
}

/// Every window of every normal app, front to back.
pub fn scrape() -> Vec<Target> {
    let order = super::window::front_to_back();
    let rank: HashMap<i32, usize> = order.iter().enumerate().map(|(i, &pid)| (pid, i)).collect();
    let mut apps = super::window::running_apps();
    apps.sort_by_key(|app| rank.get(&app.pid).copied().unwrap_or(usize::MAX));

    // Each answer waits on another process, so ask them all at once.
    let found: Vec<_> = thread::scope(|scope| {
        let scans: Vec<_> = apps
            .iter()
            .map(|app| scope.spawn(|| windows(app.pid, &app.bundle_id)))
            .collect();
        scans
            .into_iter()
            .map(|scan| scan.join().expect("a window scan panicked"))
            .collect()
    });

    let mut targets = Vec::new();
    let mut seen: HashMap<u64, usize> = HashMap::new();
    for (app, windows) in apps.iter().zip(found) {
        for (window, input, is_focused) in windows {
            let described = input.as_ref().unwrap_or(&window);
            let title = window.text("AXTitle").unwrap_or_default();
            let role = described.text("AXRole").unwrap_or_default();
            let label = input.as_ref().map(Element::label).unwrap_or_default();

            // Stable while titles are, so an ID from `list-targets` still works
            // in `inject`, and a stale one is refused instead of misdirected.
            let mut hasher = DefaultHasher::new();
            (app.pid, &title, &role, &label).hash(&mut hasher);
            let hash = hasher.finish();
            let copy = seen.entry(hash).or_default();
            *copy += 1;

            targets.push(Target {
                info: Candidate {
                    id: format!("{}-{:06x}-{copy}", app.pid, hash & 0xff_ffff),
                    app_name: app.name.clone(),
                    bundle_id: app.bundle_id.clone(),
                    window_title: title,
                    ax_role: role,
                    ax_label_or_placeholder: label,
                    is_editable: input.is_some(),
                    is_focused,
                    recency_rank: targets.len(),
                },
                pid: app.pid,
                window,
                input,
            });
        }
    }
    targets
}

/// Each window with its input, if one can be found, and whether that input
/// (or window) has the keyboard now.
fn windows(pid: i32, bundle_id: &str) -> Vec<(Element, Option<Element>, bool)> {
    let app = Element::app(pid);
    let is_front = app.flag("AXFrontmost") == Some(true);
    let focused_window = app.element("AXFocusedWindow");
    let focused_input = app
        .element("AXFocusedUIElement")
        .filter(|e| e.is_editable(bundle_id));

    let mut out = Vec::new();
    for window in app.elements("AXWindows") {
        let has_focus = focused_window.as_ref() == Some(&window);
        match &focused_input {
            Some(input) if has_focus => out.push((window, Some(input.clone()), is_front)),
            _ => {
                let inputs = window.inputs(bundle_id, &OTHER_WINDOW);
                if inputs.is_empty() || (has_focus && is_front) {
                    out.push((window.clone(), None, has_focus && is_front));
                }
                out.extend(inputs.into_iter().map(|i| (window.clone(), Some(i), false)));
            }
        }
    }
    out
}

/// A target known only as a window, with its input if that can be found.
/// Electron apps leave out their accessibility tree until asked for it.
pub fn find_input(target: &Target) -> Target {
    if target.info.is_editable {
        return target.clone();
    }
    // Other kinds of app ignore this attribute.
    Element::app(target.pid).set_flag("AXManualAccessibility", true);
    let deadline = Instant::now() + ELECTRON_WAIT;
    while Instant::now() < deadline {
        thread::sleep(Duration::from_millis(100));
        let found = windows(target.pid, &target.info.bundle_id);
        let mut inputs = found
            .into_iter()
            .filter(|(window, ..)| *window == target.window)
            .filter_map(|(_, input, _)| input);
        // With several inputs there is no telling which was meant.
        if let (Some(input), None) = (inputs.next(), inputs.next()) {
            let mut found = target.clone();
            found.info.is_editable = true;
            found.info.ax_label_or_placeholder = input.label();
            found.input = Some(input);
            return found;
        }
    }
    target.clone()
}

//! A floating panel with what has been said and what happens to it. It never becomes the active window, so showing or
//! clicking it leaves the keyboard focus where it was.

use super::{review, settings, shortcut};
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::{
    MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained, runtime::NSObject, sel,
};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameDarkAqua, NSApplication,
    NSApplicationActivationPolicy, NSBackingStoreType, NSButton, NSCellImagePosition, NSColor,
    NSEvent, NSFont, NSImage, NSImageSymbolConfiguration, NSLineBreakMode, NSPanel, NSPasteboard,
    NSPasteboardTypeString, NSScreen, NSStatusWindowLevel, NSTextAlignment, NSTextField,
    NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView,
    NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use std::{
    cell::RefCell,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicIsize, Ordering},
    },
    time::{Duration, Instant},
};

const WIDTH: f64 = 384.0;
/// The width when there is no text to show.
const PILL: f64 = 270.0;
const BUTTON: f64 = 48.0;
const GEAR: f64 = 26.0;
const PAD: f64 = 14.0;
/// Distance from the right and bottom edges of the screen.
const MARGIN: f64 = 16.0;
const HEADER: f64 = 20.0;
const ROW: f64 = 26.0;
const GAP: f64 = 8.0;
/// The most of the screen's height the text may take.
const MAX_TEXT: f64 = 0.55;
const NOTHING: isize = -1;
const CANCEL: isize = -2;
const MUTE: isize = -3;
const SEND: isize = -4;
const COPY: isize = -5;
const SETTINGS: isize = -6;
const QUIT: isize = -7;
const REVIEW: isize = -8;

static CLICKED: AtomicIsize = AtomicIsize::new(NOTHING);
static MUTED: AtomicBool = AtomicBool::new(false);
static WANTED: Mutex<Option<View>> = Mutex::new(None);
const HELD_RETRY: Duration = Duration::from_millis(50);
/// What the pill says before the language.
const READY: &str = "Ready · ";
/// Something Rino did, and until when to say so.
static NOTICE: Mutex<Option<(View, Instant)>> = Mutex::new(None);
const NOTICE_TIME: Duration = Duration::from_secs(5);

/// What the panel shows.
#[derive(Clone, Default, PartialEq)]
pub struct View {
    pub status: String,
    /// Marks that someone is being heard right now.
    pub is_live: bool,
    /// Something is on its way.
    pub is_busy: bool,
    pub text: String,
    /// A remark below the text.
    pub why: String,
    pub choices: Vec<String>,
    /// The label of the button that throws the text away.
    pub cancel: &'static str,
    /// Whether there is a button that sends the text as it is.
    pub can_send: bool,
    /// The label of the button that mutes or unmutes, if there is one.
    pub mute: &'static str,
    /// Whether the text is Rino's own, so there is nothing to copy.
    pub is_notice: bool,
}

struct Panel {
    window: Retained<NSPanel>,
    target: Retained<ClickTarget>,
    shown: Option<View>,
    /// Where the last draw put the window. If it is elsewhere, it was dragged.
    drawn_at: Option<NSPoint>,
    /// The bottom right corner of where the user dropped the panel.
    dropped_at: Option<NSPoint>,
}

thread_local! {
    static PANEL: RefCell<Option<Panel>> = const { RefCell::new(None) };
}

define_class!(
    // SAFETY: NSObject has no subclassing rules, and this adds no state.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    struct ClickTarget;

    impl ClickTarget {
        // SAFETY: the signature is that of an action method.
        #[unsafe(method(clicked:))]
        fn clicked(&self, sender: &NSButton) {
            match sender.tag() {
                MUTE => toggle_mute(),
                SETTINGS => settings::open(),
                REVIEW => review::open_last(self.mtm()),
                QUIT => NSApplication::sharedApplication(self.mtm()).terminate(None),
                COPY => {
                    if copy_text() {
                        sender.setTitle(&NSString::from_str("Copied"));
                    }
                }
                tag => CLICKED.store(tag, Ordering::Relaxed),
            }
        }
    }
);

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Click {
    Send,
    Choice(usize),
    Cancel,
}

/// The button clicked since the last call.
pub fn take_click() -> Option<Click> {
    match CLICKED.swap(NOTHING, Ordering::Relaxed) {
        NOTHING => None,
        CANCEL => Some(Click::Cancel),
        SEND => Some(Click::Send),
        n => Some(Click::Choice(n as usize)),
    }
}

/// Whether Stop, Clear or Cancel was clicked since the last call. Any other click is
/// kept for `take_click`.
pub fn take_cancel() -> bool {
    CLICKED
        .compare_exchange(CANCEL, NOTHING, Ordering::Relaxed, Ordering::Relaxed)
        .is_ok()
}

/// Whether Stop was clicked and nothing has taken the click yet.
pub fn is_cancelled() -> bool {
    CLICKED.load(Ordering::Relaxed) == CANCEL
}

/// Runs the AppKit loop that draws the panel. Never returns.
pub fn run_app(key_name: String) {
    let main = MainThreadMarker::new().expect("must be called on the main thread");
    let app = NSApplication::sharedApplication(main);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    settings::install(main, key_name);
    shortcut::install();
    app.run();
}

/// Shows the view, updating the panel in place if it is already up.
pub fn show(view: View) {
    if !view.is_notice && !view.text.is_empty() {
        // The speaker went on, so it doesn't come back after this.
        *NOTICE.lock().expect("no code panics with this lock") = None;
    }
    *WANTED.lock().expect("no code panics with this lock") = Some(view);
    DispatchQueue::main().exec_async(update);
}

/// Draws the newest view. Waits while the mouse is held on the panel, because a
/// redraw would interrupt a click or a drag.
fn update() {
    let main = MainThreadMarker::new().expect("the main queue runs on the main thread");
    PANEL.with(|slot| {
        let mut slot = slot.borrow_mut();
        let panel = slot.get_or_insert_with(|| Panel::new(main));
        if panel.is_held() {
            let soon = DispatchTime::NOW.time(HELD_RETRY.as_nanos() as i64);
            // Without the retry, the next view is drawn all the same.
            let _ = DispatchQueue::main().after(soon, update);
            return;
        }
        let wanted = WANTED.lock().expect("no code panics with this lock").take();
        if let Some(view) = wanted
            && panel.shown.as_ref() != Some(&view)
        {
            panel.draw(main, &view);
            panel.shown = Some(view);
        }
    });
}

/// Tells the speaker what Rino did, for a few seconds or until they speak.
pub fn notice(status: &str, text: String) {
    let view = View {
        status: status.into(),
        text,
        mute: "Mute",
        is_notice: true,
        ..View::default()
    };
    let until = Instant::now() + NOTICE_TIME;
    *NOTICE.lock().expect("no code panics with this lock") = Some((view, until));
    idle();
    let end = DispatchTime::NOW.time(NOTICE_TIME.as_nanos() as i64);
    // Without this, it goes with the next thing that is heard.
    let _ = DispatchQueue::main().after(end, || {
        let is_shown = PANEL.with_borrow(|panel| {
            let view = panel.as_ref().and_then(|p| p.shown.as_ref());
            view.is_some_and(|v| v.is_notice)
        });
        let has_next = WANTED
            .lock()
            .expect("no code panics with this lock")
            .is_some();
        if is_shown && !has_next {
            idle();
        }
    });
}

/// Shrinks to a small pill that says Rino is listening, and for which language, once
/// a notice was seen.
pub fn idle() {
    let notice = NOTICE
        .lock()
        .expect("no code panics with this lock")
        .clone();
    if let Some((view, until)) = notice
        && Instant::now() < until
    {
        return show(view);
    }
    show(View {
        status: format!("{READY}{}", settings::language_name()),
        mute: "Mute",
        ..View::default()
    });
}

/// Shows the language in the pill again, if it is there.
pub fn language_changed() {
    DispatchQueue::main().exec_async(|| {
        let is_ready = PANEL.with_borrow(|panel| {
            let view = panel.as_ref().and_then(|p| p.shown.as_ref());
            view.is_some_and(|v| v.text.is_empty() && v.status.starts_with(READY))
        });
        let has_next = WANTED
            .lock()
            .expect("no code panics with this lock")
            .is_some();
        if is_ready && !has_next {
            idle();
        }
    });
}

/// Shows that Rino is muted, with the button to undo it, and any unsent text with the
/// button to clear it.
pub fn muted(text: String) {
    show(View {
        status: if is_muted() { "Muted" } else { "Not listening" }.into(),
        cancel: if text.is_empty() { "" } else { "Clear" },
        text,
        // While a recording plays, there is nothing to unmute.
        mute: if is_muted() { "Unmute" } else { "Mute" },
        ..View::default()
    });
}

/// Does what the Mute button does.
pub fn mute() {
    MUTED.store(true, Ordering::Relaxed);
}

/// Does what the Unmute button does.
pub fn unmute() {
    MUTED.store(false, Ordering::Relaxed);
}

/// Mutes Rino, or unmutes it.
pub fn toggle_mute() {
    MUTED.fetch_xor(true, Ordering::Relaxed);
}

/// Whether the user has muted Rino.
pub fn is_muted() -> bool {
    MUTED.load(Ordering::Relaxed)
}

/// Puts all of the panel's text on the clipboard, also what didn't fit on it.
fn copy_text() -> bool {
    PANEL.with_borrow(|panel| {
        let Some(view) = panel.as_ref().and_then(|p| p.shown.as_ref()) else {
            return false;
        };
        let board = NSPasteboard::generalPasteboard();
        board.clearContents();
        // SAFETY: the constant is set by AppKit, which is loaded.
        board.setString_forType(&NSString::from_str(&view.text), unsafe {
            NSPasteboardTypeString
        })
    })
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

/// The origin of a window whose bottom right is at `corner`, moved if need be so
/// that all of it is on the screen.
fn keep_inside(corner: NSPoint, size: NSSize, screen: NSRect) -> NSPoint {
    let fit = |at: f64, length: f64, from: f64, available: f64| {
        at.min(from + available - length).max(from)
    };
    let (from, available) = (screen.origin, screen.size);
    NSPoint::new(
        fit(corner.x - size.width, size.width, from.x, available.width),
        fit(corner.y, size.height, from.y, available.height),
    )
}

impl Panel {
    fn new(main: MainThreadMarker) -> Self {
        let window = NSPanel::initWithContentRect_styleMask_backing_defer(
            NSPanel::alloc(main),
            rect(0.0, 0.0, WIDTH, HEADER),
            NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
            NSBackingStoreType::Buffered,
            false,
        );
        // SAFETY: `Retained` owns the panel, so AppKit must not release it too.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setLevel(NSStatusWindowLevel);
        window.setHidesOnDeactivate(false);
        window.setBecomesKeyOnlyIfNeeded(true);
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::clearColor()));
        window.setMovableByWindowBackground(true);
        window.setHasShadow(true);
        // SAFETY: reads a constant exported by AppKit.
        let dark = unsafe { NSAppearanceNameDarkAqua };
        window.setAppearance(NSAppearance::appearanceNamed(dark).as_deref());
        // SAFETY: plain `init` on a freshly allocated NSObject subclass.
        let target = unsafe { msg_send![ClickTarget::alloc(main), init] };
        Self {
            window,
            target,
            shown: None,
            drawn_at: None,
            dropped_at: None,
        }
    }

    fn button(&self, main: MainThreadMarker, title: &str, tag: isize) -> Retained<NSButton> {
        // SAFETY: `clicked:` exists on the target, which lives as long as the panel.
        let button = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str(title),
                Some(&self.target),
                Some(sel!(clicked:)),
                main,
            )
        };
        button.setTag(tag);
        match tag {
            SETTINGS | REVIEW => {
                let (name, symbol) = if tag == SETTINGS {
                    ("Settings", "gearshape.fill")
                } else {
                    ("What went wrong with your last message?", "hand.thumbsdown")
                };
                let name = NSString::from_str(name);
                button.setToolTip(Some(&name));
                // The "⚙" of the title is tiny, so it is only a fallback.
                let gear = NSImage::imageWithSystemSymbolName_accessibilityDescription(
                    &NSString::from_str(symbol),
                    Some(&name),
                );
                let size = NSImageSymbolConfiguration::configurationWithPointSize_weight(14.0, 0.0);
                if let Some(gear) = gear.and_then(|g| g.imageWithSymbolConfiguration(&size)) {
                    button.setImage(Some(&gear));
                    button.setImagePosition(NSCellImagePosition::ImageOnly);
                }
            }
            QUIT => button.setToolTip(Some(&NSString::from_str("Quit Rino"))),
            _ => {}
        }
        button.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        button.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        button
    }

    fn is_held(&self) -> bool {
        let (mouse, frame) = (NSEvent::mouseLocation(), self.window.frame());
        let is_inside = (frame.origin.x..frame.origin.x + frame.size.width).contains(&mouse.x)
            && (frame.origin.y..frame.origin.y + frame.size.height).contains(&mouse.y);
        self.window.isVisible() && is_inside && NSEvent::pressedMouseButtons() & 1 == 1
    }

    fn draw(&mut self, main: MainThreadMarker, view: &View) {
        let now = self.window.frame();
        if self.drawn_at.is_some_and(|at| at != now.origin) {
            let right = now.origin.x + now.size.width;
            self.dropped_at = Some(NSPoint::new(right, now.origin.y));
        }
        // Where it was dropped, or else the display with the active window.
        let screen = match self.dropped_at {
            Some(_) => self.window.screen().or_else(|| NSScreen::mainScreen(main)),
            None => NSScreen::mainScreen(main),
        };
        let screen = screen.map_or(rect(0.0, 0.0, 1440.0, 900.0), |s| s.visibleFrame());
        let is_pill = view.text.is_empty() && view.choices.is_empty();
        let (width, pad) = if is_pill { (PILL, 8.0) } else { (WIDTH, PAD) };
        let inner = width - PAD * 2.0;

        let body = NSTextField::wrappingLabelWithString(&NSString::from_str(&view.text), main);
        body.setSelectable(false);
        body.setFont(Some(&NSFont::systemFontOfSize(12.0)));
        let measure = || body.sizeThatFits(NSSize::new(inner, f64::MAX)).height;
        let mut text_height = measure();
        let mut rest = view.text.as_str();
        // Too long for the screen: keep the end, which is what was just said.
        while text_height > screen.size.height * MAX_TEXT
            && let Some((_, later)) = rest.split_once(' ')
        {
            rest = later;
            body.setStringValue(&NSString::from_str(&format!("… {rest}")));
            text_height = measure();
        }

        let why = NSTextField::wrappingLabelWithString(&NSString::from_str(&view.why), main);
        why.setSelectable(false);
        why.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        why.setTextColor(Some(&NSColor::secondaryLabelColor()));
        let why_height = why.sizeThatFits(NSSize::new(inner, f64::MAX)).height;
        let why_gap = if view.why.is_empty() { 0.0 } else { GAP };
        let why_room = if view.why.is_empty() { 0.0 } else { why_height };

        let choices = ROW * view.choices.len() as f64;
        let choices_gap = if view.choices.is_empty() { 0.0 } else { GAP };
        let height = if is_pill {
            pad * 2.0 + HEADER
        } else {
            PAD * 2.0 + HEADER + GAP + text_height + why_gap + why_room + choices_gap + choices
        };
        let content = NSVisualEffectView::initWithFrame(
            NSVisualEffectView::alloc(main),
            rect(0.0, 0.0, width, height),
        );
        content.setMaterial(NSVisualEffectMaterial::HUDWindow);
        content.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
        content.setState(NSVisualEffectState::Active);
        content.setWantsLayer(true);
        if let Some(layer) = content.layer() {
            layer.setCornerRadius(18.0);
            layer.setMasksToBounds(true);
        }

        let header = height - pad - HEADER;
        let dot = NSTextField::labelWithString(&NSString::from_str("●"), main);
        dot.setFont(Some(&NSFont::systemFontOfSize(9.0)));
        let colour = if view.is_live {
            NSColor::systemRedColor()
        } else if view.status.starts_with(READY) {
            NSColor::systemGreenColor()
        } else if view.is_busy || (view.can_send && !view.text.is_empty()) {
            // Something is being done, or the message is being read, or waits.
            NSColor::systemYellowColor()
        } else {
            NSColor::tertiaryLabelColor()
        };
        dot.setTextColor(Some(&colour));
        dot.setFrame(rect(PAD, header + 1.0, 14.0, 14.0));
        content.addSubview(&dot);
        let status = NSTextField::labelWithString(&NSString::from_str(&view.status), main);
        status.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        status.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        status.setTextColor(Some(&NSColor::secondaryLabelColor()));
        content.addSubview(&status);
        let mut right = width - pad;
        let send = if view.can_send { "Send" } else { "" };
        // Not while pasting, which uses the clipboard itself.
        let is_pasting = view.is_busy && view.cancel.is_empty();
        let copy = if view.text.is_empty() || is_pasting || view.is_notice {
            ""
        } else {
            "Copy"
        };
        for (label, tag) in [
            (
                if is_pill && !view.mute.is_empty() {
                    "✕"
                } else {
                    ""
                },
                QUIT,
            ),
            (send, SEND),
            (view.cancel, CANCEL),
            (copy, COPY),
            (view.mute, MUTE),
            (if view.mute.is_empty() { "" } else { "👎" }, REVIEW),
            (
                if is_pill && !view.mute.is_empty() {
                    "⚙"
                } else {
                    ""
                },
                SETTINGS,
            ),
        ] {
            if !label.is_empty() {
                let button = self.button(main, label, tag);
                let width = if matches!(tag, SETTINGS | QUIT | REVIEW) {
                    GEAR
                } else {
                    // "Unmute" is a little longer than the others.
                    button.fittingSize().width.max(BUTTON)
                };
                right -= width;
                button.setFrame(rect(right, header - 1.0, width, HEADER));
                content.addSubview(&button);
                right -= 4.0;
            }
        }
        status.setFrame(rect(PAD + 14.0, header, right - PAD - 14.0, 16.0));

        if !is_pill {
            body.setFrame(rect(PAD, header - GAP - text_height, inner, text_height));
            content.addSubview(&body);
            if !view.why.is_empty() {
                let bottom = header - GAP - text_height - why_gap - why_height;
                why.setFrame(rect(PAD, bottom, inner, why_height));
                content.addSubview(&why);
            }
        }
        for (i, choice) in view.choices.iter().enumerate() {
            let button = self.button(main, &format!("{}.  {choice}", i + 1), i as isize);
            button.setAlignment(NSTextAlignment::Left);
            let y = PAD + choices - ROW * (i + 1) as f64;
            button.setFrame(rect(PAD, y, inner, ROW - 4.0));
            content.addSubview(&button);
        }

        let corner = self.dropped_at.unwrap_or(NSPoint::new(
            screen.origin.x + screen.size.width - MARGIN,
            screen.origin.y + MARGIN,
        ));
        let origin = keep_inside(corner, NSSize::new(width, height), screen);
        let frame = NSRect::new(origin, NSSize::new(width, height));
        self.window.setContentView(Some(&content));
        self.window.setFrame_display(frame, true);
        self.window.invalidateShadow();
        self.window.orderFrontRegardless();
        self.drawn_at = Some(self.window.frame().origin);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dropped_panel_grows_without_leaving_the_screen() {
        let screen = rect(0.0, 50.0, 1000.0, 700.0);
        let size = NSSize::new(300.0, 200.0);
        for (corner, origin) in [
            ((900.0, 100.0), (600.0, 100.0)), // fits
            ((150.0, 100.0), (0.0, 100.0)),   // too far left
            ((900.0, 720.0), (600.0, 550.0)), // too high
            ((1200.0, 0.0), (700.0, 50.0)),   // off the bottom right
        ] {
            let got = keep_inside(NSPoint::new(corner.0, corner.1), size, screen);
            assert_eq!((got.x, got.y), origin, "{corner:?}");
        }
    }
}

//! A floating panel with what has been said and what happens to it. It never becomes the active window, so showing or
//! clicking it leaves the keyboard focus where it was.

use dispatch2::DispatchQueue;
use objc2::{
    MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained, runtime::NSObject, sel,
};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameDarkAqua, NSApplication,
    NSApplicationActivationPolicy, NSBackingStoreType, NSButton, NSColor, NSFont, NSPanel,
    NSScreen, NSStatusWindowLevel, NSTextField, NSVisualEffectBlendingMode, NSVisualEffectMaterial,
    NSVisualEffectState, NSVisualEffectView, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use std::{
    cell::RefCell,
    sync::atomic::{AtomicIsize, Ordering},
};

const WIDTH: f64 = 640.0;
const PAD: f64 = 20.0;
const HEADER: f64 = 24.0;
const ROW: f64 = 32.0;
const GAP: f64 = 12.0;
/// The most of the screen's height the text may take.
const MAX_TEXT: f64 = 0.55;
const NOTHING: isize = -1;
const CANCEL: isize = -2;

static CLICKED: AtomicIsize = AtomicIsize::new(NOTHING);

/// What the panel shows.
#[derive(Clone, Default, PartialEq)]
pub struct View {
    pub status: String,
    /// Marks that someone is being heard right now.
    pub is_live: bool,
    pub text: String,
    pub choices: Vec<String>,
    /// The label of the button that throws the text away.
    pub cancel: &'static str,
}

struct Panel {
    window: Retained<NSPanel>,
    target: Retained<ClickTarget>,
    shown: Option<View>,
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
            CLICKED.store(sender.tag(), Ordering::Relaxed);
        }
    }
);

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Click {
    Choice(usize),
    Cancel,
}

/// The button clicked since the last call.
pub fn take_click() -> Option<Click> {
    match CLICKED.swap(NOTHING, Ordering::Relaxed) {
        NOTHING => None,
        CANCEL => Some(Click::Cancel),
        n => Some(Click::Choice(n as usize)),
    }
}

/// Runs the AppKit loop that draws the panel. Never returns.
pub fn run_app() {
    let main = MainThreadMarker::new().expect("must be called on the main thread");
    let app = NSApplication::sharedApplication(main);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    app.run();
}

/// Shows the view, updating the panel in place if it is already up.
pub fn show(view: View) {
    DispatchQueue::main().exec_async(move || {
        let main = MainThreadMarker::new().expect("the main queue runs on the main thread");
        PANEL.with(|slot| {
            let mut slot = slot.borrow_mut();
            let panel = slot.get_or_insert_with(|| Panel::new(main));
            if panel.shown.as_ref() != Some(&view) {
                panel.draw(main, &view);
                panel.shown = Some(view);
            }
        });
    });
}

pub fn hide() {
    DispatchQueue::main().exec_async(|| {
        PANEL.with(|slot| {
            if let Some(panel) = slot.borrow_mut().as_mut() {
                panel.window.orderOut(None);
                panel.shown = None;
            }
        });
    });
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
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
        button
    }

    fn draw(&self, main: MainThreadMarker, view: &View) {
        // The display with the active window, checked on every update.
        let screen =
            NSScreen::mainScreen(main).map_or(rect(0.0, 0.0, 1440.0, 900.0), |s| s.visibleFrame());
        let inner = WIDTH - PAD * 2.0;

        let body = NSTextField::wrappingLabelWithString(&NSString::from_str(&view.text), main);
        body.setSelectable(false);
        body.setFont(Some(&NSFont::systemFontOfSize(16.0)));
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

        let choices = ROW * view.choices.len() as f64;
        let choices_gap = if view.choices.is_empty() { 0.0 } else { GAP };
        let height = PAD * 2.0 + HEADER + GAP + text_height + choices_gap + choices;
        let content = NSVisualEffectView::initWithFrame(
            NSVisualEffectView::alloc(main),
            rect(0.0, 0.0, WIDTH, height),
        );
        content.setMaterial(NSVisualEffectMaterial::HUDWindow);
        content.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
        content.setState(NSVisualEffectState::Active);
        content.setWantsLayer(true);
        if let Some(layer) = content.layer() {
            layer.setCornerRadius(18.0);
            layer.setMasksToBounds(true);
        }

        let header = height - PAD - HEADER;
        let dot = NSTextField::labelWithString(&NSString::from_str("●"), main);
        dot.setFont(Some(&NSFont::systemFontOfSize(12.0)));
        let colour = if view.is_live {
            NSColor::systemRedColor()
        } else {
            NSColor::tertiaryLabelColor()
        };
        dot.setTextColor(Some(&colour));
        dot.setFrame(rect(PAD, header, 18.0, 18.0));
        content.addSubview(&dot);
        let status = NSTextField::labelWithString(&NSString::from_str(&view.status), main);
        status.setFont(Some(&NSFont::systemFontOfSize(13.0)));
        status.setTextColor(Some(&NSColor::secondaryLabelColor()));
        status.setFrame(rect(PAD + 20.0, header, inner - 110.0, 18.0));
        content.addSubview(&status);
        if !view.cancel.is_empty() {
            let cancel = self.button(main, view.cancel, CANCEL);
            cancel.setFrame(rect(WIDTH - PAD - 76.0, header - 3.0, 76.0, HEADER));
            content.addSubview(&cancel);
        }

        body.setFrame(rect(PAD, header - GAP - text_height, inner, text_height));
        content.addSubview(&body);
        for (i, choice) in view.choices.iter().enumerate() {
            let button = self.button(main, &format!("{}.  {choice}", i + 1), i as isize);
            let y = PAD + choices - ROW * (i + 1) as f64;
            button.setFrame(rect(PAD, y, inner, ROW - 4.0));
            content.addSubview(&button);
        }

        let x = screen.origin.x + (screen.size.width - WIDTH) / 2.0;
        let frame = rect(x, screen.origin.y + 60.0, WIDTH, height);
        self.window.setContentView(Some(&content));
        self.window.setFrame_display(frame, true);
        self.window.invalidateShadow();
        self.window.orderFrontRegardless();
    }
}

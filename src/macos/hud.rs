//! A small floating pill. It never becomes the active window, so showing or
//! clicking it leaves the keyboard focus where it was.

use dispatch2::DispatchQueue;
use objc2::{
    MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained, runtime::NSObject, sel,
};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSButton, NSColor, NSPanel,
    NSScreen, NSStatusWindowLevel, NSTextField, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use std::{
    cell::RefCell,
    sync::atomic::{AtomicIsize, Ordering},
};

const WIDTH: f64 = 460.0;
const ROW: f64 = 30.0;
const PAD: f64 = 14.0;
/// Room for three wrapped lines of the message.
const MESSAGE_ROWS: usize = 2;
const NOTHING: isize = -1;
const CANCEL: isize = -2;

static CLICKED: AtomicIsize = AtomicIsize::new(NOTHING);

thread_local! {
    static PANEL: RefCell<Option<(Retained<NSPanel>, Retained<ClickTarget>)>> =
        const { RefCell::new(None) };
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

/// The button clicked since the last `show`, once.
pub fn take_click() -> Option<Click> {
    match CLICKED.swap(NOTHING, Ordering::Relaxed) {
        NOTHING => None,
        CANCEL => Some(Click::Cancel),
        n => Some(Click::Choice(n as usize)),
    }
}

/// Runs the AppKit loop that draws the pill. Never returns.
pub fn run_app() {
    let main = MainThreadMarker::new().expect("must be called on the main thread");
    let app = NSApplication::sharedApplication(main);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    app.run();
}

/// Shows a line of text, the message, a button for each choice, and a cancel button.
pub fn show(text: String, message: String, choices: Vec<String>) {
    CLICKED.store(NOTHING, Ordering::Relaxed);
    DispatchQueue::main().exec_async(move || {
        let main = MainThreadMarker::new().expect("the main queue runs on the main thread");
        close();
        let panel = build(main, &text, &message, &choices);
        PANEL.with(|slot| *slot.borrow_mut() = Some(panel));
    });
}

pub fn hide() {
    DispatchQueue::main().exec_async(close);
}

fn close() {
    if let Some((panel, _)) = PANEL.with(|slot| slot.borrow_mut().take()) {
        panel.orderOut(None);
    }
}

fn build(
    main: MainThreadMarker,
    text: &str,
    message: &str,
    choices: &[String],
) -> (Retained<NSPanel>, Retained<ClickTarget>) {
    let height = PAD * 2.0 + ROW * (choices.len() + 1 + MESSAGE_ROWS) as f64;
    let screen = NSScreen::mainScreen(main).map_or(
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1440.0, 900.0)),
        |s| s.visibleFrame(),
    );
    let origin = NSPoint::new(
        screen.origin.x + (screen.size.width - WIDTH) / 2.0,
        screen.origin.y + 60.0,
    );
    let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
        NSPanel::alloc(main),
        NSRect::new(origin, NSSize::new(WIDTH, height)),
        NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
        NSBackingStoreType::Buffered,
        false,
    );
    // SAFETY: `Retained` owns the panel, so AppKit must not release it too.
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setLevel(NSStatusWindowLevel);
    panel.setHidesOnDeactivate(false);
    panel.setBecomesKeyOnlyIfNeeded(true);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary,
    );
    panel.setBackgroundColor(Some(&NSColor::windowBackgroundColor()));
    panel.setHasShadow(true);

    // SAFETY: plain `init` on a freshly allocated NSObject subclass.
    let target: Retained<ClickTarget> = unsafe { msg_send![ClickTarget::alloc(main), init] };
    let button = |title: &str, tag: isize, frame: NSRect| {
        // SAFETY: `clicked:` exists on the target, which lives with the panel.
        let button = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str(title),
                Some(&target),
                Some(sel!(clicked:)),
                main,
            )
        };
        button.setTag(tag);
        button.setFrame(frame);
        button
    };
    let row = |x, index: usize, width| {
        let y = height - PAD - ROW * (index + 1) as f64;
        NSRect::new(NSPoint::new(x, y), NSSize::new(width, ROW - 4.0))
    };
    let view = panel.contentView().expect("a new panel has a content view");
    let label = NSTextField::labelWithString(&NSString::from_str(text), main);
    label.setFrame(row(PAD, 0, WIDTH - PAD * 2.0 - 90.0));
    view.addSubview(&label);
    let body = NSTextField::wrappingLabelWithString(&NSString::from_str(message), main);
    body.setSelectable(false);
    let mut frame = row(PAD, MESSAGE_ROWS, WIDTH - PAD * 2.0);
    frame.size.height = ROW * MESSAGE_ROWS as f64 - 4.0;
    body.setFrame(frame);
    view.addSubview(&body);
    view.addSubview(&button("Cancel", CANCEL, row(WIDTH - PAD - 80.0, 0, 80.0)));
    for (i, choice) in choices.iter().enumerate() {
        let title = format!("{}.  {choice}", i + 1);
        view.addSubview(&button(
            &title,
            i as isize,
            row(PAD, i + 1 + MESSAGE_ROWS, WIDTH - PAD * 2.0),
        ));
    }
    panel.orderFrontRegardless();
    (panel, target)
}

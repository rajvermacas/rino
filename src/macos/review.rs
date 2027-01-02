//! The list of messages that Rino sent, where the user can say what they thought of one. It
//! only opens from the settings.

use crate::feedback::{self, Opinion, Sent};
use dispatch2::DispatchQueue;
use objc2::{
    MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained, runtime::NSObject, sel,
};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSBezelStyle, NSBorderType, NSButton, NSCellImagePosition,
    NSColor, NSFont, NSImage, NSLineBreakMode, NSScrollView, NSTextField, NSView, NSWindow,
    NSWindowStyleMask,
};
use objc2_foundation::{
    NSDate, NSDateFormatter, NSDateFormatterStyle, NSPoint, NSRange, NSRect, NSSize, NSString,
};
use std::cell::RefCell;

const WIDTH: f64 = 600.0;
const HEIGHT: f64 = 560.0;
const PAD: f64 = 20.0;
const ROW: f64 = 64.0;
/// Where the list ends and the reason begins.
const LIST: f64 = 176.0;

struct Review {
    window: Retained<NSWindow>,
    list: Retained<NSScrollView>,
    /// The newest first, as in the list.
    messages: Vec<Sent>,
    /// The two thumbs of each message.
    thumbs: Vec<[Retained<NSButton>; 2]>,
    /// The one that the reason is about.
    chosen: Option<(usize, bool)>,
    hint: Retained<NSTextField>,
    reason: Retained<NSTextField>,
    save: Retained<NSButton>,
    /// Buttons do not keep their target alive.
    target: Retained<Actions>,
}

thread_local! {
    static REVIEW: RefCell<Option<Review>> = const { RefCell::new(None) };
}

define_class!(
    // SAFETY: NSObject has no subclassing rules, and this adds no state.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    struct Actions;

    impl Actions {
        // SAFETY: the signature is that of an action method, which only the thumbs send.
        #[unsafe(method(rate:))]
        fn rate_action(&self, sender: &NSButton) {
            let tag = sender.tag();
            REVIEW.with_borrow_mut(|review| {
                if let Some(review) = review {
                    review.choose(tag as usize / 2, tag % 2 == 0);
                }
            });
        }

        // SAFETY: the signature is that of an action method.
        #[unsafe(method(save:))]
        fn save_action(&self, _: Option<&NSObject>) {
            REVIEW.with_borrow(|review| {
                if let Some(review) = review {
                    review.save_reason();
                }
            });
        }
    }
);

/// Opens the list, with what was sent since the last time.
pub fn open(main: MainThreadMarker) {
    REVIEW.with_borrow_mut(|review| {
        let review = review.get_or_insert_with(|| Review::new(main));
        review.fill(main);
        #[allow(deprecated)]
        NSApplication::sharedApplication(main).activateIgnoringOtherApps(true);
        review.window.makeKeyAndOrderFront(None);
    });
}

/// Writes what was dictated into the reason, if the user is at it. From any thread but
/// the main one.
pub fn take_dictated(text: &str) -> bool {
    let mut is_taken = false;
    DispatchQueue::main().exec_sync(|| {
        REVIEW.with_borrow(|review| {
            let Some(review) = review
                .as_ref()
                .filter(|r| r.chosen.is_some() && r.window.isKeyWindow())
            else {
                return;
            };
            let before = review.reason.stringValue().to_string();
            let both = format!("{} {text}", before.trim_end());
            review.write_reason(both.trim_start());
            is_taken = true;
        });
    });
    is_taken
}

impl Review {
    fn new(main: MainThreadMarker) -> Self {
        // SAFETY: NSObject's plain initialiser.
        let target: Retained<Actions> = unsafe { msg_send![Actions::alloc(main), init] };
        // SAFETY: a plain window; the next call keeps closing from freeing it.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(main),
                rect(0.0, 0.0, WIDTH, HEIGHT),
                NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: `Retained` owns the window.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str("Your messages"));
        window.center();

        let list = NSScrollView::initWithFrame(
            NSScrollView::alloc(main),
            rect(0.0, LIST, WIDTH, HEIGHT - LIST),
        );
        list.setHasVerticalScroller(true);
        list.setDrawsBackground(false);
        list.setBorderType(NSBorderType::NoBorder);

        let hint = small(main, "");
        hint.setFrame(rect(PAD, 146.0, WIDTH - PAD * 2.0, 18.0));
        let reason = NSTextField::wrappingLabelWithString(&NSString::new(), main);
        reason.setSelectable(true);
        reason.setBezeled(true);
        reason.setDrawsBackground(true);
        reason.setBackgroundColor(Some(&NSColor::textBackgroundColor()));
        reason.setFont(Some(&NSFont::systemFontOfSize(13.0)));
        reason.setFrame(rect(PAD, 56.0, WIDTH - PAD * 2.0, 84.0));
        // SAFETY: the target implements the action and is kept in `Review`.
        let save = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str("Save reason"),
                Some(target.as_ref()),
                Some(sel!(save:)),
                main,
            )
        };
        save.setKeyEquivalent(&NSString::from_str("\r"));
        save.setFrame(rect(WIDTH - PAD - 120.0, 14.0, 120.0, 32.0));
        if let Some(content) = window.contentView() {
            content.addSubview(&list);
            content.addSubview(&hint);
            content.addSubview(&reason);
            content.addSubview(&save);
        }
        Self {
            window,
            list,
            messages: Vec::new(),
            thumbs: Vec::new(),
            chosen: None,
            hint,
            reason,
            save,
            target,
        }
    }

    /// Puts the messages in the list, the newest at the top.
    fn fill(&mut self, main: MainThreadMarker) {
        self.messages = feedback::history();
        self.thumbs.clear();
        self.chosen = None;
        self.write_reason("");
        self.reason.setEditable(false);
        self.save.setEnabled(false);
        self.say(if self.messages.is_empty() {
            "Nothing yet. What Rino sends from now on shows up here."
        } else {
            "Like or dislike a message if you want to. You never have to."
        });

        let height = (ROW * self.messages.len() as f64).max(HEIGHT - LIST);
        let rows = NSView::initWithFrame(NSView::alloc(main), rect(0.0, 0.0, WIDTH, height));
        let when = NSDateFormatter::new();
        when.setDateStyle(NSDateFormatterStyle::MediumStyle);
        when.setTimeStyle(NSDateFormatterStyle::ShortStyle);
        when.setDoesRelativeDateFormatting(true);
        for (i, message) in self.messages.iter().enumerate() {
            let bottom = height - ROW * (i + 1) as f64;
            let room = WIDTH - PAD * 2.0 - 84.0;
            let whole = NSString::from_str(&message.text);
            let text = NSTextField::labelWithString(
                &NSString::from_str(&message.text.replace('\n', " ")),
                main,
            );
            text.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
            text.setFont(Some(&NSFont::systemFontOfSize(13.0)));
            text.setToolTip(Some(&whole));
            text.setFrame(rect(PAD, bottom + 32.0, room, 20.0));
            rows.addSubview(&text);

            let date = NSDate::dateWithTimeIntervalSince1970(message.at as f64 / 1000.0);
            let date = when.stringFromDate(&date).to_string();
            let place = [&message.app, &message.window, &message.text_box];
            let place: Vec<_> = place.into_iter().filter(|p| !p.is_empty()).collect();
            let place = place.into_iter().map(String::as_str).collect::<Vec<_>>();
            let place = format!("{date}  ·  {}", place.join(" / "));
            let to = NSTextField::labelWithString(&NSString::from_str(&place), main);
            to.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
            to.setFont(Some(&NSFont::systemFontOfSize(11.0)));
            to.setTextColor(Some(&NSColor::secondaryLabelColor()));
            to.setToolTip(Some(&NSString::from_str(&place)));
            to.setFrame(rect(PAD, bottom + 12.0, room, 16.0));
            rows.addSubview(&to);

            let thumbs = [true, false].map(|liked| {
                // SAFETY: the target implements the action and is kept in `Review`.
                let thumb = unsafe {
                    NSButton::buttonWithTitle_target_action(
                        &NSString::new(),
                        Some(self.target.as_ref()),
                        Some(sel!(rate:)),
                        main,
                    )
                };
                thumb.setBezelStyle(NSBezelStyle::AccessoryBarAction);
                thumb.setTag((i * 2 + usize::from(!liked)) as isize);
                let x = WIDTH - PAD - if liked { 76.0 } else { 38.0 };
                thumb.setFrame(rect(x, bottom + 18.0, 34.0, 28.0));
                rows.addSubview(&thumb);
                thumb
            });
            show_opinion(&thumbs, feedback::opinion(message).map(|o| o.liked));
            self.thumbs.push(thumbs);
        }
        self.list.setDocumentView(Some(&rows));
        rows.scrollPoint(NSPoint::new(0.0, height));
    }

    /// Saves the opinion at once, and lets the user say why.
    fn choose(&mut self, index: usize, liked: bool) {
        let Some(message) = self.messages.get(index) else {
            return;
        };
        // A reason for the opposite makes no sense any more.
        let old = feedback::opinion(message).filter(|o| o.liked == liked);
        let reason = old.map_or(String::new(), |o| o.reason);
        let opinion = Opinion { liked, reason };
        if let Err(e) = feedback::rate(message, &opinion) {
            self.say(&format!("Not saved: {e:#}"));
            return;
        }
        show_opinion(&self.thumbs[index], Some(liked));
        self.chosen = Some((index, liked));
        let start: String = message.text.chars().take(40).collect();
        let dots = if start.len() < message.text.len() {
            "…"
        } else {
            ""
        };
        let ask = if liked {
            "what was good?"
        } else {
            "what did you expect, and what did Rino do?"
        };
        self.say(&format!("Saved. “{start}{dots}”: {ask} (optional)"));
        self.reason.setEditable(true);
        self.save.setEnabled(true);
        self.window.makeFirstResponder(Some(&self.reason));
        self.write_reason(&opinion.reason);
    }

    fn save_reason(&self) {
        let Some((index, liked)) = self.chosen else {
            return;
        };
        let reason = self.reason.stringValue().to_string();
        match feedback::rate(&self.messages[index], &Opinion { liked, reason }) {
            Ok(()) => self.say("Saved, with your reason."),
            Err(e) => self.say(&format!("Not saved: {e:#}")),
        }
    }

    fn write_reason(&self, text: &str) {
        self.reason.setStringValue(&NSString::from_str(text));
        // Or else it is all selected, and the next key typed would replace it.
        if let Some(editor) = self.reason.currentEditor() {
            let end = self.reason.stringValue().length();
            editor.setSelectedRange(NSRange::new(end, 0));
        }
    }

    fn say(&self, text: &str) {
        self.hint.setStringValue(&NSString::from_str(text));
    }
}

/// Fills the thumb that was clicked.
fn show_opinion(thumbs: &[Retained<NSButton>; 2], liked: Option<bool>) {
    for (thumb, is_like) in thumbs.iter().zip([true, false]) {
        let name = NSString::from_str(if is_like { "Like" } else { "Dislike" });
        let symbol = if is_like { "thumbsup" } else { "thumbsdown" };
        let fill = if liked == Some(is_like) { ".fill" } else { "" };
        let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            &NSString::from_str(&format!("hand.{symbol}{fill}")),
            Some(&name),
        );
        thumb.setToolTip(Some(&name));
        match image {
            Some(image) => {
                thumb.setImage(Some(&image));
                thumb.setImagePosition(NSCellImagePosition::ImageOnly);
            }
            None => thumb.setTitle(&name),
        }
    }
}

fn small(main: MainThreadMarker, text: &str) -> Retained<NSTextField> {
    let label = NSTextField::labelWithString(&NSString::from_str(text), main);
    label.setFont(Some(&NSFont::systemFontOfSize(11.0)));
    label.setTextColor(Some(&NSColor::secondaryLabelColor()));
    label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    label
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

//! The list of messages that Rino sent, where the user can say what they thought of one. It
//! only opens from the settings.

use crate::{
    feedback::{self, Opinion, PROBLEMS, Pause, Sent},
    playback, recordings,
};
use dispatch2::DispatchQueue;
use objc2::{
    MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained, runtime::NSObject, sel,
};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSBezelStyle, NSBorderType, NSBox, NSBoxType, NSButton,
    NSCellImagePosition, NSColor, NSFont, NSImage, NSLineBreakMode, NSPopUpButton, NSScrollView,
    NSTextField, NSTitlePosition, NSView, NSWindow, NSWindowStyleMask,
    NSWindowWillCloseNotification,
};
use objc2_foundation::{
    NSDate, NSDateFormatter, NSDateFormatterStyle, NSNotificationCenter, NSPoint, NSRange, NSRect,
    NSSize, NSString,
};
use std::cell::RefCell;

const WIDTH: f64 = 600.0;
const HEIGHT: f64 = 620.0;
const PAD: f64 = 20.0;
const ROW_GAP: f64 = 32.0;
/// How much of that is between two outlines.
const CARD_GAP: f64 = 8.0;
const LINE_GAP: f64 = 4.0;
/// How many of the words before a pause are shown where Rino waited.
const LAST_WORDS: usize = 6;
/// Where the list ends and the reason begins.
const LIST: f64 = 176.0;

struct Review {
    window: Retained<NSWindow>,
    list: Retained<NSScrollView>,
    /// The newest first, as in the list.
    messages: Vec<Sent>,
    /// The two thumbs of each message.
    thumbs: Vec<[Retained<NSButton>; 2]>,
    /// The button that plays each message, if it was recorded.
    players: Vec<Option<Retained<NSButton>>>,
    /// The one that the reason is about.
    /// `None` in it until they say whether Rino was right.
    chosen: Option<(usize, Option<bool>)>,
    /// The outline around each message in the list.
    outlines: Vec<Retained<NSBox>>,
    hint: Retained<NSTextField>,
    reason: Retained<NSTextField>,
    problem: Retained<NSPopUpButton>,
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

        // SAFETY: the signature is that of an action method, which only the messages send.
        #[unsafe(method(select:))]
        fn select_action(&self, sender: &NSButton) {
            let tag = sender.tag();
            REVIEW.with_borrow_mut(|review| {
                if let Some(review) = review {
                    review.select(tag as usize);
                }
            });
        }

        // SAFETY: the signature is that of an action method, which only the play buttons send.
        #[unsafe(method(play:))]
        fn play_action(&self, sender: &NSButton) {
            let tag = sender.tag();
            REVIEW.with_borrow(|review| {
                if let Some(review) = review {
                    review.play(tag as usize);
                }
            });
        }

        // SAFETY: the signature is that of an action method.
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _: Option<&NSObject>) {
            playback::stop();
        }

        // SAFETY: the signature is that of an action method.
        #[unsafe(method(problem:))]
        fn problem_action(&self, _: Option<&NSObject>) {
            REVIEW.with_borrow(|review| {
                if let Some(review) = review {
                    review.save();
                }
            });
        }

        // SAFETY: the signature is that of an action method.
        #[unsafe(method(save:))]
        fn save_action(&self, _: Option<&NSObject>) {
            REVIEW.with_borrow(|review| {
                if let Some(review) = review {
                    // It stays open if that failed, so that nothing written is lost.
                    if review.save() {
                        review.window.close();
                    }
                }
            });
        }
    }
);

/// Opens the list, with what was sent since the last time.
pub fn open(main: MainThreadMarker) {
    REVIEW.with_borrow_mut(|review| {
        let review = review.get_or_insert_with(|| Review::new(main));
        if !review.has_unsaved_reason() {
            review.fill(main);
        }
        #[allow(deprecated)]
        NSApplication::sharedApplication(main).activateIgnoringOtherApps(true);
        review.window.makeKeyAndOrderFront(None);
    });
}

/// Opens the list at the message that was sent last, ready to write what went wrong.
pub fn open_last(main: MainThreadMarker) {
    open(main);
    REVIEW.with_borrow_mut(|review| {
        if let Some(review) = review.as_mut().filter(|r| !r.has_unsaved_reason()) {
            review.select(0);
            review.ask_what_went_wrong();
        }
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
                .filter(|r| r.reason.isEditable() && r.window.isKeyWindow())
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
        // SAFETY: the target implements the method and is kept in `Review`, which lasts.
        unsafe {
            NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                target.as_ref(),
                sel!(windowWillClose:),
                Some(NSWindowWillCloseNotification),
                Some(&window),
            );
        }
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
        let frame = rect(PAD, 16.0, 280.0, 26.0);
        let problem =
            NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(main), frame, false);
        for (title, _) in PROBLEMS {
            problem.addItemWithTitle(&NSString::from_str(title));
        }
        // SAFETY: the target implements the action and is kept in `Review`.
        unsafe {
            problem.setTarget(Some(target.as_ref()));
            problem.setAction(Some(sel!(problem:)));
        }
        if let Some(content) = window.contentView() {
            content.addSubview(&problem);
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
            players: Vec::new(),
            chosen: None,
            outlines: Vec::new(),
            hint,
            reason,
            problem,
            save,
            target,
        }
    }

    /// Puts the messages in the list, the newest at the top.
    fn fill(&mut self, main: MainThreadMarker) {
        self.messages = feedback::history();
        playback::stop();
        self.thumbs.clear();
        self.players.clear();
        self.chosen = None;
        self.outlines.clear();
        self.write_reason("");
        self.reason.setEditable(false);
        self.show_problem("", false);
        self.save.setEnabled(false);
        self.say(if self.messages.is_empty() {
            "Nothing yet. What Rino sends from now on shows up here."
        } else {
            "Click a message to see what you said about it. 👍 or 👎 if you want to."
        });

        let when = NSDateFormatter::new();
        when.setDateStyle(NSDateFormatterStyle::MediumStyle);
        when.setTimeStyle(NSDateFormatterStyle::ShortStyle);
        when.setDoesRelativeDateFormatting(true);
        let room = WIDTH - PAD * 2.0 - 122.0;
        let about = self.messages.iter().map(|message| {
            let lines = lines(message, &when).into_iter();
            let labels = lines.map(|(text, style)| label(main, &text, style, room));
            labels.collect::<Vec<_>>()
        });
        let about: Vec<_> = about.collect();
        let tall = |labels: &Vec<(Retained<NSTextField>, f64)>| {
            labels.iter().map(|(_, h)| h + LINE_GAP).sum::<f64>() + ROW_GAP
        };
        let height = about.iter().map(tall).sum::<f64>().max(HEIGHT - LIST);
        let rows = NSView::initWithFrame(NSView::alloc(main), rect(0.0, 0.0, WIDTH, height));
        let mut y = height - ROW_GAP / 2.0;
        for (i, (message, labels)) in self.messages.iter().zip(&about).enumerate() {
            let top = y;
            // First, so that it is behind the text. Its size is known after the text.
            let outline = NSBox::new(main);
            outline.setBoxType(NSBoxType::Custom);
            outline.setTitlePosition(NSTitlePosition::NoTitle);
            outline.setCornerRadius(10.0);
            show_chosen(&outline, false);
            rows.addSubview(&outline);
            for (label, tall) in labels {
                y -= tall;
                label.setFrame(rect(PAD, y, room, *tall));
                rows.addSubview(label);
                y -= LINE_GAP;
            }
            y -= ROW_GAP;
            let place = rect(PAD / 2.0, y + ROW_GAP / 2.0, WIDTH - PAD, top - y);
            outline.setFrame(NSRect::new(
                NSPoint::new(place.origin.x, place.origin.y + CARD_GAP / 2.0),
                NSSize::new(place.size.width, place.size.height - CARD_GAP),
            ));
            self.outlines.push(outline);
            // SAFETY: the target implements the action and is kept in `Review`.
            let row = unsafe {
                NSButton::buttonWithTitle_target_action(
                    &NSString::from_str(message.all_heard()),
                    Some(self.target.as_ref()),
                    Some(sel!(select:)),
                    main,
                )
            };
            // Nothing of it is drawn, but it takes the clicks on the text below it.
            row.setTransparent(true);
            row.setTag(i as isize);
            row.setFrame(place);
            rows.addSubview(&row);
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
                thumb.setFrame(rect(x, top - 28.0, 34.0, 28.0));
                rows.addSubview(&thumb);
                thumb
            });
            let is_recorded = message
                .message
                .is_some_and(|m| !recordings::of(m).is_empty());
            self.players.push(is_recorded.then(|| {
                // SAFETY: the target implements the action and is kept in `Review`.
                let player = unsafe {
                    NSButton::buttonWithTitle_target_action(
                        &NSString::new(),
                        Some(self.target.as_ref()),
                        Some(sel!(play:)),
                        main,
                    )
                };
                player.setBezelStyle(NSBezelStyle::AccessoryBarAction);
                player.setTag(i as isize);
                player.setFrame(rect(WIDTH - PAD - 114.0, top - 28.0, 34.0, 28.0));
                show_symbol(&player, "play.fill", "Hear what you said");
                rows.addSubview(&player);
                player
            }));
            show_opinion(&thumbs, feedback::opinion(message).map(|o| o.liked));
            self.thumbs.push(thumbs);
        }
        self.list.setDocumentView(Some(&rows));
        rows.scrollPoint(NSPoint::new(0.0, height));
    }

    /// Plays what was said, or stops if it plays already.
    fn play(&self, index: usize) {
        let stopped = playback::stop();
        self.show_all_stopped();
        let Some(message) = self.messages.get(index).and_then(|m| m.message) else {
            return;
        };
        if stopped == Some(message) {
            return;
        }
        let ended = || {
            DispatchQueue::main().exec_async(|| {
                REVIEW.with_borrow(|review| {
                    // Another one may have been started since.
                    if let Some(review) = review.as_ref().filter(|_| !playback::is_playing()) {
                        review.show_all_stopped();
                    }
                });
            });
        };
        match playback::play(message, recordings::of(message), ended) {
            Ok(()) if playback::is_playing() => {
                if let Some(Some(player)) = self.players.get(index) {
                    show_symbol(player, "stop.fill", "Stop");
                }
            }
            Ok(()) => self.say("The recording of this message is gone."),
            Err(e) => self.say(&format!("Couldn't play it: {e}")),
        }
    }

    fn show_all_stopped(&self) {
        for player in self.players.iter().flatten() {
            show_symbol(player, "play.fill", "Hear what you said");
        }
    }

    /// Saves the opinion at once, and lets the user say why.
    fn choose(&mut self, index: usize, liked: bool) {
        let Some(message) = self.messages.get(index) else {
            return;
        };
        // What was said about the opposite makes no sense any more.
        let old = feedback::opinion(message).filter(|o| o.liked == liked);
        let opinion = old.unwrap_or(Opinion {
            liked,
            problem: String::new(),
            reason: String::new(),
        });
        if let Err(e) = feedback::rate(message, &opinion) {
            self.say(&format!("Not saved: {e:#}"));
            return;
        }
        show_opinion(&self.thumbs[index], Some(liked));
        self.show(index, Some(&opinion));
        self.window.makeFirstResponder(Some(&self.reason));
        self.write_reason(&opinion.reason);
    }

    /// Shows what was said about a message, and nothing of any other.
    fn select(&mut self, index: usize) {
        if let Some(message) = self.messages.get(index) {
            let opinion = feedback::opinion(message);
            self.show(index, opinion.as_ref());
        }
    }

    fn show(&mut self, index: usize, opinion: Option<&Opinion>) {
        self.chosen = Some((index, opinion.map(|o| o.liked)));
        for (i, outline) in self.outlines.iter().enumerate() {
            show_chosen(outline, i == index);
        }
        // Ends the typing about the message before, which would stay in the field.
        self.window.makeFirstResponder(None);
        self.reason.setEditable(opinion.is_some());
        self.save.setEnabled(opinion.is_some());
        self.write_reason(opinion.map_or("", |o| &o.reason));
        let is_disliked = opinion.is_some_and(|o| !o.liked);
        self.show_problem(opinion.map_or("", |o| &o.problem), is_disliked);
        let message = &self.messages[index];
        let start: String = message.all_heard().chars().take(40).collect();
        let dots = if start.len() < message.all_heard().len() {
            "…"
        } else {
            ""
        };
        let ask = match opinion {
            Some(o) if o.liked => "liked. What was good? (optional)",
            Some(_) => "disliked. What went wrong? Choose below, or say it. (optional)",
            None => "no feedback yet. Click 👎 or 👍 to give some.",
        };
        self.say(&format!("“{start}{dots}”: {ask}"));
    }

    /// Lets them write about the chosen message at once, if they haven't rated it yet. It
    /// only counts as disliked once they save something.
    fn ask_what_went_wrong(&mut self) {
        let Some((index, None)) = self.chosen else {
            return;
        };
        self.chosen = Some((index, Some(false)));
        self.reason.setEditable(true);
        self.save.setEnabled(true);
        self.show_problem("", true);
        self.say("What went wrong with this message? Choose below, or write or say it.");
        self.window.makeFirstResponder(Some(&self.reason));
        self.write_reason("");
    }

    /// Whether they are still writing a reason, which opening the list again would lose.
    fn has_unsaved_reason(&self) -> bool {
        let Some((index, Some(_))) = self.chosen else {
            return false;
        };
        let saved = feedback::opinion(&self.messages[index]).map_or(String::new(), |o| o.reason);
        self.window.isVisible() && self.reason.stringValue().to_string() != saved
    }

    /// Saves the reason and the problem for the chosen message. Whether that worked.
    fn save(&self) -> bool {
        let Some((index, Some(liked))) = self.chosen else {
            return false;
        };
        let chosen = PROBLEMS.get(self.problem.indexOfSelectedItem().max(0) as usize);
        let opinion = Opinion {
            liked,
            problem: chosen.map_or("", |(_, name)| name).to_owned(),
            reason: self.reason.stringValue().to_string(),
        };
        match feedback::rate(&self.messages[index], &opinion) {
            Ok(()) => {
                show_opinion(&self.thumbs[index], Some(liked));
                self.say("Saved.");
                true
            }
            Err(e) => {
                self.say(&format!("Not saved: {e:#}"));
                false
            }
        }
    }

    /// Only a message that the user disliked has a problem.
    fn show_problem(&self, name: &str, is_disliked: bool) {
        let index = PROBLEMS.iter().position(|(_, n)| *n == name);
        self.problem.selectItemAtIndex(index.unwrap_or(0) as isize);
        self.problem.setHidden(!is_disliked);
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

#[derive(Clone, Copy)]
enum Style {
    Small,
    Said,
    /// Where Muse or the classifier took it for unfinished.
    Doubt,
}

/// What the list says about a message: where it went, what the LLM was given, and what was
/// made of each pause. Not what the LLM wrote, as this is about the speech.
fn lines(message: &Sent, when: &NSDateFormatter) -> Vec<(String, Style)> {
    let date = NSDate::dateWithTimeIntervalSince1970(message.at as f64 / 1000.0);
    let date = when.stringFromDate(&date).to_string();
    let place = [&message.app, &message.window, &message.text_box];
    let place: Vec<_> = place.into_iter().filter(|p| !p.is_empty()).collect();
    let place = place.into_iter().map(String::as_str).collect::<Vec<_>>();
    let heard = message.all_heard();
    let mut lines = vec![
        (format!("{date}  ·  {}", place.join(" / ")), Style::Small),
        (heard.to_owned(), Style::Said),
    ];
    for (i, pause) in message.pauses.iter().enumerate() {
        let is_doubtful = pause.sounds_unfinished || matches!(&pause.state[..], "Cut" | "Open");
        let style = if is_doubtful {
            Style::Doubt
        } else {
            Style::Small
        };
        lines.push((verdicts(i + 1, pause), style));
    }
    let sent = format!("Sent after “…{}”", last_words(heard));
    lines.push((sent, Style::Small));
    lines
}

/// What Muse said about the words at a pause, and the classifier about the voice.
fn verdicts(number: usize, pause: &Pause) -> String {
    let words = match &pause.state[..] {
        "Cut" => "incomplete",
        "Open" => "maybe more",
        "Done" => "complete",
        "Send" => "complete, you asked to send it",
        _ => "no answer by then",
    };
    let why = if pause.why.is_empty() {
        String::new()
    } else {
        format!(". {}", pause.why)
    };
    let voice = match pause.voice {
        Some(score) if pause.sounds_unfinished => format!("incomplete ({score:.2})"),
        Some(score) => format!("complete ({score:.2})"),
        None => "no score".to_owned(),
    };
    let after = last_words(&pause.heard);
    format!("Pause {number}, after “…{after}”\n    Muse: {words}{why}\n    Classifier: {voice}")
}

fn last_words(text: &str) -> String {
    let words: Vec<_> = text.split_whitespace().collect();
    words[words.len().saturating_sub(LAST_WORDS)..].join(" ")
}

/// The text in full, and how tall it is.
fn label(
    main: MainThreadMarker,
    text: &str,
    style: Style,
    width: f64,
) -> (Retained<NSTextField>, f64) {
    let label = NSTextField::wrappingLabelWithString(&NSString::from_str(text), main);
    let (size, colour) = match style {
        Style::Said => (13.0, NSColor::labelColor()),
        Style::Doubt => (11.0, NSColor::systemOrangeColor()),
        Style::Small => (11.0, NSColor::secondaryLabelColor()),
    };
    label.setFont(Some(&NSFont::systemFontOfSize(size)));
    label.setTextColor(Some(&colour));
    let height = label.sizeThatFits(NSSize::new(width, f64::MAX)).height;
    (label, height)
}

/// Fills the thumb that was clicked.
fn show_opinion(thumbs: &[Retained<NSButton>; 2], liked: Option<bool>) {
    for (thumb, is_like) in thumbs.iter().zip([true, false]) {
        let name = if is_like { "Like" } else { "Dislike" };
        let symbol = if is_like { "thumbsup" } else { "thumbsdown" };
        let fill = if liked == Some(is_like) { ".fill" } else { "" };
        show_symbol(thumb, &format!("hand.{symbol}{fill}"), name);
    }
}

/// Draws the outline of a message, filled if it is the chosen one.
fn show_chosen(outline: &NSBox, is_chosen: bool) {
    let (border, fill) = if is_chosen {
        (
            NSColor::controlAccentColor(),
            NSColor::unemphasizedSelectedContentBackgroundColor(),
        )
    } else {
        (NSColor::tertiaryLabelColor(), NSColor::clearColor())
    };
    outline.setBorderColor(&border);
    outline.setFillColor(&fill);
}

/// Gives the button a picture, or its name if macOS has no such picture.
fn show_symbol(button: &NSButton, symbol: &str, name: &str) {
    let name = NSString::from_str(name);
    let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &NSString::from_str(symbol),
        Some(&name),
    );
    button.setToolTip(Some(&name));
    match image {
        Some(image) => {
            button.setImage(Some(&image));
            button.setImagePosition(NSCellImagePosition::ImageOnly);
        }
        None => button.setTitle(&name),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pause_shows_both_verdicts() {
        let mut pause = Pause {
            heard: "please merge it to the".into(),
            state: "Cut".into(),
            why: "Merge it to what?".into(),
            voice: Some(0.314),
            sounds_unfinished: true,
            ..Pause::default()
        };
        let text = verdicts(2, &pause);
        assert!(text.starts_with("Pause 2, after “…please merge it to the”"));
        assert!(text.contains("Muse: incomplete. Merge it to what?"));
        assert!(text.contains("Classifier: incomplete (0.31)"));
        pause = Pause::default();
        assert!(verdicts(1, &pause).contains("Muse: no answer by then\n"));
        assert!(verdicts(1, &pause).contains("Classifier: no score"));
    }
}

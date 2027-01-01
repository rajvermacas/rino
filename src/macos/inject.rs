//! Paste into a target, press Return, and put the clipboard back.

use super::{
    ax::{Focus, Target},
    window,
};
use anyhow::{Result, anyhow, bail, ensure};
use core_graphics::{
    event::{CGEvent, CGEventFlags, CGEventTapLocation, CGKeyCode, KeyCode},
    event_source::{CGEventSource, CGEventSourceStateID},
};
use objc2::{rc::Retained, runtime::ProtocolObject};
use objc2_app_kit::{NSPasteboard, NSPasteboardItem, NSPasteboardTypeString, NSPasteboardWriting};
use objc2_foundation::{NSArray, NSData, NSString};
use std::{
    sync::{Mutex, MutexGuard, PoisonError},
    thread::{self, sleep},
    time::Duration,
};

const KEY_V: CGKeyCode = 0x09;

pub struct Options {
    pub press_return: bool,
    pub submit_delay: Duration,
    pub restore_delay: Duration,
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Submitted,
    /// Pasted, but Return was not pressed.
    PastedOnly,
}

/// The clipboard gets its old content back `restore_delay` later, because nothing tells
/// when a busy app has read it. On `Err` nothing was typed.
pub fn send(target: &Target, text: &str, options: &Options) -> Result<Outcome> {
    ensure!(!text.is_empty(), "nothing to paste");
    if !window::activate(target) {
        bail!(
            "couldn't focus an editable input in {}",
            target.info.display()
        );
    }
    // Rino doesn't quit between the paste and Return.
    let _sending = sending();
    let change = lend_clipboard(text)?;
    // The focus may have moved while the clipboard was being saved.
    if !target.has_focus() {
        restore_clipboard(change);
        bail!("{} lost the focus before the paste", target.info.display());
    }
    if let Err(e) = press(KEY_V, CGEventFlags::CGEventFlagCommand) {
        restore_clipboard(change);
        return Err(e);
    }
    // Long text takes longer to arrive, and Return must not overtake it.
    let extra = Duration::from_millis((text.len() as u64 / 2).min(1000));
    let submit_delay = options.submit_delay + extra;
    sleep(submit_delay);
    let submit = options.press_return && target.has_focus();
    let submitted = submit && press(KeyCode::RETURN, CGEventFlags::empty()).is_ok();
    let restore_delay = options.restore_delay.saturating_sub(submit_delay);
    thread::spawn(move || {
        sleep(restore_delay);
        restore_clipboard(change);
    });
    Ok(if submitted {
        Outcome::Submitted
    } else {
        Outcome::PastedOnly
    })
}

/// Held from the paste until Return.
fn sending() -> MutexGuard<'static, ()> {
    static SENDING: Mutex<()> = Mutex::new(());
    SENDING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Gives the clipboard its old content back, after Return if a message is just being
/// sent. For when Rino is quit.
pub fn restore_now() {
    let _sending = sending();
    let change = lent().as_ref().map(|l| l.our_change);
    if let Some(change) = change {
        restore_clipboard(change);
    }
}

/// Blocks until the clipboard has its old content back. For before the process ends.
pub fn wait_for_clipboard() {
    while lent().is_some() {
        sleep(Duration::from_millis(50));
    }
}

/// Presses Esc in `window`, unless another one is in front by now.
pub fn escape(window: &Focus) -> Result<()> {
    let _sending = sending();
    ensure!(window.has_keyboard(), "another window is in front now");
    press(KeyCode::ESCAPE, CGEventFlags::empty())
}

fn press(key: CGKeyCode, flags: CGEventFlags) -> Result<()> {
    let event = |down| {
        let source = CGEventSource::new(CGEventSourceStateID::Private).ok()?;
        let event = CGEvent::new_keyboard_event(source, key, down).ok()?;
        event.set_flags(flags);
        Some(event)
    };
    // Build both first, so a key never goes down without coming up.
    let (down, up) = event(true)
        .zip(event(false))
        .ok_or_else(|| anyhow!("macOS refused to create a key event"))?;
    down.post(CGEventTapLocation::HID);
    up.post(CGEventTapLocation::HID);
    Ok(())
}

/// Every item on the clipboard, with its data in every format.
type Content = Vec<Vec<(String, Vec<u8>)>>;

/// The speaker's own clipboard, while it holds our text.
struct Lent {
    own: Content,
    our_change: isize,
}

static LENT: Mutex<Option<Lent>> = Mutex::new(None);

fn lent() -> MutexGuard<'static, Option<Lent>> {
    LENT.lock().unwrap_or_else(PoisonError::into_inner)
}

fn content(board: &NSPasteboard) -> Content {
    let items = board.pasteboardItems();
    let items = items.iter().flat_map(|items| items.iter());
    items
        .map(|item| {
            let types = item.types();
            let data = |kind: Retained<NSString>| {
                Some((kind.to_string(), item.dataForType(&kind)?.to_vec()))
            };
            types.iter().filter_map(data).collect()
        })
        .collect()
}

/// Puts `text` on the clipboard. Returns what `restore_clipboard` needs.
fn lend_clipboard(text: &str) -> Result<isize> {
    let mut lent = lent();
    let board = NSPasteboard::generalPasteboard();
    // If it still holds our last text, that isn't what to put back.
    let earlier = lent.take().filter(|l| l.our_change == board.changeCount());
    let own = earlier.map_or_else(|| content(&board), |l| l.own);
    board.clearContents();
    // SAFETY: reads a constant exported by AppKit.
    let plain = unsafe { NSPasteboardTypeString };
    let written = board.setString_forType(&NSString::from_str(text), plain);
    // Tells clipboard managers not to record this.
    for mark in [
        "org.nspasteboard.TransientType",
        "org.nspasteboard.ConcealedType",
    ] {
        board.setString_forType(&NSString::from_str(""), &NSString::from_str(mark));
    }
    let our_change = board.changeCount();
    *lent = Some(Lent { own, our_change });
    drop(lent);
    if !written {
        restore_clipboard(our_change);
        bail!("macOS refused the clipboard write");
    }
    Ok(our_change)
}

/// Puts the old content back, unless a later paste will, or something was copied since.
fn restore_clipboard(change: isize) {
    let mut lent = lent();
    let Some(Lent { own, .. }) = lent.take_if(|l| l.our_change == change) else {
        return;
    };
    let board = NSPasteboard::generalPasteboard();
    if board.changeCount() != change {
        return;
    }
    board.clearContents();
    let items: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = own
        .iter()
        .map(|formats| {
            let item = NSPasteboardItem::new();
            for (kind, data) in formats {
                item.setData_forType(&NSData::with_bytes(data), &NSString::from_str(kind));
            }
            ProtocolObject::from_retained(item)
        })
        .collect();
    if !items.is_empty() && !board.writeObjects(&NSArray::from_retained_slice(&items)) {
        tracing::error!("couldn't restore the clipboard");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Touches the real clipboard, and puts it back.
    #[test]
    #[ignore = "uses the live clipboard; run with --ignored"]
    fn clipboard_round_trips_every_format() {
        let dump = || content(&NSPasteboard::generalPasteboard());
        let before = dump();
        let first = lend_clipboard("rino test").unwrap();
        // A second paste before the first was undone.
        let second = lend_clipboard("rino test 2").unwrap();
        restore_clipboard(first);
        assert!(dump() != before);
        restore_clipboard(second);
        assert!(dump() == before);
    }
}

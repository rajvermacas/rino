//! Paste into a target, press Return, and put the clipboard back.

use super::{ax::Target, window};
use anyhow::{Result, anyhow, bail, ensure};
use core_graphics::{
    event::{CGEvent, CGEventFlags, CGEventTapLocation, CGKeyCode, KeyCode},
    event_source::{CGEventSource, CGEventSourceStateID},
};
use objc2::{rc::Retained, runtime::ProtocolObject};
use objc2_app_kit::{NSPasteboard, NSPasteboardItem, NSPasteboardTypeString, NSPasteboardWriting};
use objc2_foundation::{NSArray, NSData, NSString};
use std::{thread::sleep, time::Duration};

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

/// Blocks until the clipboard is restored. On `Err` nothing was typed.
pub fn send(target: &Target, text: &str, options: &Options) -> Result<Outcome> {
    ensure!(!text.is_empty(), "nothing to paste");
    if !window::activate(target) {
        bail!(
            "couldn't focus an editable input in {}",
            target.info.display()
        );
    }
    let clipboard = Clipboard::replace_with(text)?;
    // The focus may have moved while the clipboard was being saved.
    ensure!(
        target.has_focus(),
        "{} lost the focus before the paste",
        target.info.display()
    );
    press(KEY_V, CGEventFlags::CGEventFlagCommand)?;
    sleep(options.submit_delay);
    let submit = options.press_return && target.has_focus();
    let submitted = submit && press(KeyCode::RETURN, CGEventFlags::empty()).is_ok();
    sleep(options.restore_delay);
    drop(clipboard);
    Ok(if submitted {
        Outcome::Submitted
    } else {
        Outcome::PastedOnly
    })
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

/// Every item and format that was on the clipboard, restored on drop unless
/// something else was copied in the meantime.
struct Clipboard {
    saved: Vec<Vec<(Retained<NSString>, Retained<NSData>)>>,
    our_change: isize,
}

impl Clipboard {
    fn replace_with(text: &str) -> Result<Self> {
        let board = NSPasteboard::generalPasteboard();
        let saved = board
            .pasteboardItems()
            .map(|items| {
                items
                    .iter()
                    .map(|item| {
                        item.types()
                            .iter()
                            .filter_map(|kind| item.dataForType(&kind).map(|data| (kind, data)))
                            .collect()
                    })
                    .collect()
            })
            .unwrap_or_default();
        board.clearContents();
        let mut this = Self {
            saved,
            our_change: board.changeCount(),
        };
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
        this.our_change = board.changeCount();
        ensure!(written, "macOS refused the clipboard write");
        Ok(this)
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        let board = NSPasteboard::generalPasteboard();
        if board.changeCount() != self.our_change {
            return;
        }
        board.clearContents();
        let items: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = self
            .saved
            .iter()
            .map(|formats| {
                let item = NSPasteboardItem::new();
                for (kind, data) in formats {
                    item.setData_forType(data, kind);
                }
                ProtocolObject::from_retained(item)
            })
            .collect();
        if !items.is_empty() && !board.writeObjects(&NSArray::from_retained_slice(&items)) {
            tracing::error!("couldn't restore the clipboard");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Touches the real clipboard, and puts it back.
    #[test]
    #[ignore = "uses the live clipboard; run with --ignored"]
    fn clipboard_round_trips_every_format() {
        let dump = || -> Vec<Vec<(String, Vec<u8>)>> {
            let items = NSPasteboard::generalPasteboard().pasteboardItems();
            let items = items.iter().flat_map(|items| items.iter());
            items
                .map(|item| {
                    let types = item.types();
                    let data = |k: Retained<NSString>| {
                        Some((k.to_string(), item.dataForType(&k)?.to_vec()))
                    };
                    types.iter().filter_map(data).collect()
                })
                .collect()
        };
        let before = dump();
        let guard = Clipboard::replace_with("rino test").unwrap();
        assert_ne!(dump(), before);
        drop(guard);
        assert_eq!(dump(), before);
    }
}

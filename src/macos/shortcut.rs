//! Control-Option-M mutes and unmutes Rino, whatever app is in front.

use super::hud;
use std::{ffi::c_void, ptr};

#[repr(C)]
struct EventType {
    class: u32,
    kind: u32,
}

#[repr(C)]
struct HotKeyId {
    signature: u32,
    id: u32,
}

type Handler = extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32;

// Carbon's hot keys need no permission, unlike watching the keyboard. AppKit has none.
#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetApplicationEventTarget() -> *mut c_void;
    fn InstallEventHandler(
        target: *mut c_void,
        handler: Handler,
        type_count: usize,
        types: *const EventType,
        user_data: *mut c_void,
        handler_ref: *mut *mut c_void,
    ) -> i32;
    fn RegisterEventHotKey(
        key_code: u32,
        modifiers: u32,
        id: HotKeyId,
        target: *mut c_void,
        options: u32,
        hot_key: *mut *mut c_void,
    ) -> i32;
}

const KEYBOARD: u32 = u32::from_be_bytes(*b"keyb");
const HOT_KEY_PRESSED: u32 = 5;
const KEY_M: u32 = 46;
const OPTION: u32 = 1 << 11;
const CONTROL: u32 = 1 << 12;

/// The only hot key there is, so it needs no look at the event.
extern "C" fn pressed(_: *mut c_void, _: *mut c_void, _: *mut c_void) -> i32 {
    hud::toggle_mute();
    0
}

/// Call once, on the main thread, before the AppKit loop runs.
pub fn install() {
    let pressing = EventType {
        class: KEYBOARD,
        kind: HOT_KEY_PRESSED,
    };
    let id = HotKeyId {
        signature: u32::from_be_bytes(*b"Rino"),
        id: 1,
    };
    let mut hot_key = ptr::null_mut();
    // SAFETY: the pointers are live for the calls, which copy what they need. The
    // handler is a function, and it and the hot key stay for as long as the app runs.
    let status = unsafe {
        let target = GetApplicationEventTarget();
        let (data, handler) = (ptr::null_mut(), ptr::null_mut());
        match InstallEventHandler(target, pressed, 1, &pressing, data, handler) {
            0 => RegisterEventHotKey(KEY_M, CONTROL | OPTION, id, target, 0, &mut hot_key),
            failed => failed,
        }
    };
    if status != 0 {
        tracing::warn!("no shortcut to mute: error {status}");
    }
}

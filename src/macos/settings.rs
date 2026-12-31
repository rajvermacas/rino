//! The menu bar icon and the settings window, where the API key goes.

use crate::{
    setup,
    tiny::{Language, Languages},
};
use anyhow::anyhow;
use dispatch2::DispatchQueue;
use objc2::{
    MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{NSObject, Sel},
    sel,
};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSButton, NSColor, NSFont, NSImage, NSMenu, NSMenuItem,
    NSPopUpButton, NSStatusBar, NSStatusItem, NSTextField, NSVariableStatusItemLength, NSWindow,
    NSWindowStyleMask,
};
use objc2_foundation::{NSBundle, NSPoint, NSRect, NSSize, NSString, NSUserDefaults};
use std::{cell::RefCell, sync::OnceLock};

const WIDTH: f64 = 440.0;
const HEIGHT: f64 = 252.0;
const PAD: f64 = 20.0;

/// Where macOS keeps the choice, and what can be chosen.
const LANGUAGE: &str = "Language";
const LANGUAGES: [(&str, Languages); 3] = [
    ("English and Hindi", Languages::Both),
    ("English", Languages::Only(Language::English)),
    ("Hindi", Languages::Only(Language::Hindi)),
];

/// The name of the API key, once the config is known.
static KEY_NAME: OnceLock<String> = OnceLock::new();

struct Settings {
    window: Retained<NSWindow>,
    /// Shows the saved key, masked, until another is typed over it.
    key: Retained<NSTextField>,
    status: Retained<NSTextField>,
    /// Buttons and menus do not keep their target alive.
    _target: Retained<Actions>,
    _icon: Retained<NSStatusItem>,
}

thread_local! {
    static SETTINGS: RefCell<Option<Settings>> = const { RefCell::new(None) };
}

define_class!(
    // SAFETY: NSObject has no subclassing rules, and this adds no state.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    struct Actions;

    impl Actions {
        // SAFETY: the signature is that of an action method.
        #[unsafe(method(open:))]
        fn open_action(&self, _: Option<&NSObject>) {
            open();
        }

        // SAFETY: the signature is that of an action method.
        #[unsafe(method(save:))]
        fn save_action(&self, _: Option<&NSObject>) {
            save();
        }

        // SAFETY: the signature is that of an action method, which only the
        // language menu sends.
        #[unsafe(method(chooseLanguage:))]
        fn choose_language_action(&self, sender: &NSPopUpButton) {
            if let Some(title) = sender.titleOfSelectedItem() {
                // SAFETY: a string is a property list object.
                unsafe {
                    NSUserDefaults::standardUserDefaults()
                        .setObject_forKey(Some(&title), &NSString::from_str(LANGUAGE));
                }
                tracing::info!("language: {title}");
            }
        }
    }
);

/// Adds the menu bar icon. Call once, before the AppKit loop runs.
pub fn install(main: MainThreadMarker, key_name: String) {
    let _ = KEY_NAME.set(key_name);
    // SAFETY: NSObject's plain initialiser.
    let target: Retained<Actions> = unsafe { msg_send![Actions::alloc(main), init] };

    let menu = NSMenu::new(main);
    menu.addItem(&item(
        main,
        "Settings…",
        Some(sel!(open:)),
        ",",
        Some(&target),
    ));
    menu.addItem(&item(main, "Quit Rino", Some(sel!(terminate:)), "q", None));
    let icon = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
    icon.setMenu(Some(&menu));
    if let Some(button) = icon.button(main) {
        let name = NSString::from_str("Rino");
        match NSImage::imageWithSystemSymbolName_accessibilityDescription(
            &NSString::from_str("mic.fill"),
            Some(&name),
        ) {
            Some(image) => button.setImage(Some(&image)),
            None => button.setTitle(&name),
        }
    }
    add_edit_menu(main);
    let settings = Settings::new(main, target, icon);
    SETTINGS.set(Some(settings));
}

/// Without an Edit menu, Command-V does nothing in the key field.
fn add_edit_menu(main: MainThreadMarker) {
    let edit = NSMenu::initWithTitle(NSMenu::alloc(main), &NSString::from_str("Edit"));
    for (title, action, key) in [
        ("Cut", sel!(cut:), "x"),
        ("Copy", sel!(copy:), "c"),
        ("Paste", sel!(paste:), "v"),
        ("Select All", sel!(selectAll:), "a"),
        ("Close", sel!(performClose:), "w"),
    ] {
        edit.addItem(&item(main, title, Some(action), key, None));
    }
    let holder = item(main, "Edit", None, "", None);
    holder.setSubmenu(Some(&edit));
    let bar = NSMenu::new(main);
    // The first menu is the app's own, whatever it holds.
    let app = NSMenu::new(main);
    app.addItem(&item(main, "Quit Rino", Some(sel!(terminate:)), "q", None));
    let holder_of_app = item(main, "Rino", None, "", None);
    holder_of_app.setSubmenu(Some(&app));
    bar.addItem(&holder_of_app);
    bar.addItem(&holder);
    NSApplication::sharedApplication(main).setMainMenu(Some(&bar));
}

fn item(
    main: MainThreadMarker,
    title: &str,
    action: Option<Sel>,
    key: &str,
    target: Option<&Actions>,
) -> Retained<NSMenuItem> {
    // SAFETY: each action takes the sender, as menu actions do.
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(main),
            &NSString::from_str(title),
            action,
            &NSString::from_str(key),
        )
    };
    // SAFETY: the target implements the action and lives as long as the app.
    unsafe { item.setTarget(target.map(|t| t.as_ref())) };
    item
}

/// The languages to listen for, from any thread.
pub fn languages() -> Languages {
    let saved = NSUserDefaults::standardUserDefaults().stringForKey(&NSString::from_str(LANGUAGE));
    let saved = saved.map(|s| s.to_string()).unwrap_or_default();
    LANGUAGES
        .into_iter()
        .find(|(name, _)| *name == saved)
        .map_or(Languages::Both, |(_, languages)| languages)
}

/// Opens the settings window, from any thread.
pub fn open() {
    DispatchQueue::main().exec_async(|| {
        let main = MainThreadMarker::new().expect("the main queue runs on the main thread");
        SETTINGS.with_borrow(|settings| {
            if let Some(settings) = settings {
                #[allow(deprecated)]
                NSApplication::sharedApplication(main).activateIgnoringOtherApps(true);
                settings.window.makeKeyAndOrderFront(None);
                settings.show_key();
            }
        });
    });
}

fn save() {
    SETTINGS.with_borrow(|settings| {
        let (Some(settings), Some(name)) = (settings, KEY_NAME.get()) else {
            return;
        };
        let typed = settings.key.stringValue().to_string();
        let typed = typed.trim();
        let is_unchanged = setup::api_key(name).is_some_and(|key| masked(&key) == typed);
        let saved = if is_unchanged {
            Ok(())
        } else if typed.contains('*') {
            Err(anyhow!("replace the whole key, not part of it"))
        } else {
            setup::save_api_key(name, typed)
        };
        match saved {
            Ok(()) => {
                settings.show_key();
                settings.say("Saved.", &NSColor::secondaryLabelColor());
            }
            Err(e) => settings.say(&format!("Not saved: {e:#}"), &NSColor::systemRedColor()),
        }
    });
}

/// From the app's Info.plist, where `scripts/bundle.sh` puts it.
fn version() -> String {
    let key = NSString::from_str("CFBundleShortVersionString");
    NSBundle::mainBundle()
        .objectForInfoDictionaryKey(&key)
        .and_then(|v| v.downcast::<NSString>().ok())
        .map_or("Test build".into(), |v| format!("Version {v}"))
}

impl Settings {
    fn new(
        main: MainThreadMarker,
        target: Retained<Actions>,
        icon: Retained<NSStatusItem>,
    ) -> Self {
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
        window.setTitle(&NSString::from_str("Rino Settings"));
        window.center();

        let inner = WIDTH - PAD * 2.0;
        let language = NSTextField::labelWithString(&NSString::from_str("Language"), main);
        language.setFont(Some(&NSFont::boldSystemFontOfSize(13.0)));
        language.setFrame(rect(PAD, 214.0, 100.0, 18.0));
        let menu = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(main),
            rect(WIDTH - PAD - 200.0, 209.0, 200.0, 26.0),
            false,
        );
        for (name, languages) in LANGUAGES {
            menu.addItemWithTitle(&NSString::from_str(name));
            if languages == self::languages() {
                menu.selectItemWithTitle(&NSString::from_str(name));
            }
        }
        // SAFETY: the target implements the action and is kept in `Settings`.
        unsafe {
            menu.setTarget(Some(target.as_ref()));
            menu.setAction(Some(sel!(chooseLanguage:)));
        }
        let hint = NSTextField::labelWithString(
            &NSString::from_str("If you only speak one, choosing it avoids mix-ups."),
            main,
        );
        hint.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        hint.setTextColor(Some(&NSColor::secondaryLabelColor()));
        hint.setFrame(rect(PAD, 184.0, inner, 18.0));
        let title = NSTextField::labelWithString(&NSString::from_str("OpenRouter API key"), main);
        title.setFont(Some(&NSFont::boldSystemFontOfSize(13.0)));
        title.setFrame(rect(PAD, 136.0, inner, 18.0));
        let note = NSTextField::wrappingLabelWithString(
            &NSString::from_str(
                "Rino uses it to pick the right window. It is kept in your Mac's keychain.",
            ),
            main,
        );
        note.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        note.setTextColor(Some(&NSColor::secondaryLabelColor()));
        note.setFrame(rect(PAD, 112.0, inner, 18.0));
        let key = NSTextField::textFieldWithString(&NSString::new(), main);
        key.setPlaceholderString(Some(&NSString::from_str("Paste your key here")));
        key.setFrame(rect(PAD, 74.0, inner, 24.0));
        let status = NSTextField::labelWithString(&NSString::new(), main);
        status.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        status.setFrame(rect(PAD, 50.0, inner, 18.0));
        // SAFETY: the target implements the action and is kept in `Settings`.
        let button = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str("Save"),
                Some(target.as_ref()),
                Some(sel!(save:)),
                main,
            )
        };
        button.setKeyEquivalent(&NSString::from_str("\r"));
        let version = NSTextField::labelWithString(&NSString::from_str(&version()), main);
        version.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        version.setTextColor(Some(&NSColor::secondaryLabelColor()));
        version.setSelectable(true);
        version.setFrame(rect(PAD, 18.0, 240.0, 16.0));
        button.setFrame(rect(WIDTH - PAD - 80.0, 12.0, 80.0, 32.0));
        if let Some(content) = window.contentView() {
            content.addSubview(&language);
            content.addSubview(&menu);
            content.addSubview(&hint);
            content.addSubview(&title);
            content.addSubview(&note);
            content.addSubview(&key);
            content.addSubview(&status);
            content.addSubview(&button);
            content.addSubview(&version);
        }
        Self {
            window,
            key,
            status,
            _target: target,
            _icon: icon,
        }
    }

    fn show_key(&self) {
        let saved = KEY_NAME.get().and_then(|name| setup::api_key(name));
        let text = saved.map_or(String::new(), |key| masked(&key));
        self.key.setStringValue(&NSString::from_str(&text));
        // All selected, so that pasting replaces it.
        // SAFETY: any sender is allowed, and none is given.
        unsafe { self.key.selectText(None) };
        self.say("", &NSColor::secondaryLabelColor());
    }

    fn say(&self, text: &str, colour: &NSColor) {
        self.status.setStringValue(&NSString::from_str(text));
        self.status.setTextColor(Some(colour));
    }
}

/// Enough of the key to recognise it by. The number of asterisks says nothing
/// about its length.
fn masked(key: &str) -> String {
    let shown = (key.chars().count() / 4).min(12);
    let start: String = key.chars().take(shown).collect();
    start + &"*".repeat(12)
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

#[cfg(test)]
mod tests {
    use super::masked;

    #[test]
    fn a_masked_key_shows_only_its_start() {
        let key = format!("sk-or-v1-abc{}", "d".repeat(60));
        assert_eq!(masked(&key), "sk-or-v1-abc************");
        assert_eq!(masked("short-key"), "sh************");
    }
}

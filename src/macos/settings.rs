//! The menu bar icon and the settings window, where the API key goes.

use super::{hud, inject, review};
use crate::{
    chime::{Chime, SOUNDS},
    setup,
    speech::Language,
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
    NSApplication, NSApplicationWillTerminateNotification, NSBackingStoreType, NSButton, NSColor,
    NSControlStateValueOff, NSControlStateValueOn, NSControlTextDidChangeNotification, NSFont,
    NSImage, NSMenu, NSMenuItem, NSPopUpButton, NSSound, NSStatusBar, NSStatusItem, NSTextField,
    NSVariableStatusItemLength, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{
    NSBundle, NSNotification, NSNotificationCenter, NSPoint, NSRect, NSSize, NSString,
    NSUserDefaults,
};
use std::{
    cell::RefCell,
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

const WIDTH: f64 = 440.0;
const HEIGHT: f64 = 748.0;
const PAD: f64 = 20.0;

/// Where macOS keeps the choice, and what can be chosen.
const LANGUAGE: &str = "Language";
const LANGUAGES: [(&str, Language); 2] =
    [("English", Language::English), ("Hindi", Language::Hindi)];

/// The LLMs that read and write for the speaker. The first is the default.
const MODEL: &str = "WritingModel";
const MODELS: [(&str, &str); 5] = [
    ("Muse Ember 1.1", "muse-ember-1.1"),
    ("DeepSeek V4.1 Flash", "deepseek-v4.1-flash"),
    ("GLM 5.3 Flash", "glm-5.3-flash"),
    ("GLM 5.3", "glm-5.3"),
    ("Hy4 Flash (slow)", "hy4-flash"),
];

/// How long the LLM may think. More is slower. The first is the default.
const EFFORT: &str = "ReasoningEffort";
const EFFORTS: [(&str, &str); 5] = [
    ("Minimal", "minimal"),
    ("None (not Muse Ember)", "none"),
    ("Low", "low"),
    ("Medium", "medium"),
    ("High", "high"),
];

/// The sounds that can be chosen: when they play, and where macOS keeps the choice.
const CHIMES: [(Chime, &str, &str); 4] = [
    (Chime::Sent, "Message sent", "SentSound"),
    (Chime::Noted, "Note taken", "NoteSound"),
    (Chime::Muted, "Muted or unmuted", "MuteSound"),
    (Chime::Canceled, "Cleared or not sent", "ClearSound"),
];
const NO_SOUND: &str = "None";

/// The name of the API key, once the config is known.
static KEY_NAME: OnceLock<String> = OnceLock::new();

/// How loud the speaker was in the newest messages, in dB.
const VOICE_LEVELS: &str = "VoiceLevels";

/// Whether what is said before each pause is kept.
const KEEP_RECORDINGS: &str = "KeepRecordings";

/// Whether the button to teach Rino was clicked.
static TEACH: AtomicBool = AtomicBool::new(false);

/// What can be changed in the window. Nothing of it counts until it is saved.
#[derive(Clone, Default, PartialEq)]
struct Form {
    /// Masked, unless another was typed.
    key: String,
    language: String,
    model: String,
    effort: String,
    /// As in `CHIMES`.
    sounds: [String; 4],
    keeps: bool,
}

struct Settings {
    window: Retained<NSWindow>,
    /// Shows the saved key, masked, until another is typed over it.
    key: Retained<NSTextField>,
    status: Retained<NSTextField>,
    /// Can also be changed by voice.
    language: Retained<NSPopUpButton>,
    model: Retained<NSPopUpButton>,
    effort: Retained<NSPopUpButton>,
    /// As in `CHIMES`.
    sounds: [Retained<NSPopUpButton>; 4],
    keep: Retained<NSButton>,
    /// Only enabled if there is something to save.
    save: Retained<NSButton>,
    /// What the window showed before the user changed anything.
    saved: RefCell<Form>,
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
        #[unsafe(method(willTerminate:))]
        fn will_terminate(&self, _: &NSNotification) {
            inject::restore_now();
        }

        // SAFETY: the signature is that of an action method.
        #[unsafe(method(save:))]
        fn save_action(&self, _: Option<&NSObject>) {
            save();
        }

        // SAFETY: the signature is that of an action method.
        #[unsafe(method(teach:))]
        fn teach_action(&self, _: Option<&NSObject>) {
            TEACH.store(true, Ordering::Relaxed);
        }

        // SAFETY: the signature is that of an action method.
        #[unsafe(method(review:))]
        fn review_action(&self, _: Option<&NSObject>) {
            review::open(self.mtm());
        }

        // SAFETY: the signature is that of an action method, which only the menus of sounds
        // send.
        #[unsafe(method(hear:))]
        fn hear_action(&self, sender: &NSPopUpButton) {
            play_chosen(sender);
            SETTINGS.with_borrow(|settings| {
                if let Some(settings) = settings {
                    settings.offer_to_save();
                }
            });
        }

        // SAFETY: the signature is that of an action method, which only the play buttons send.
        #[unsafe(method(playSound:))]
        fn play_sound_action(&self, sender: &NSButton) {
            SETTINGS.with_borrow(|settings| {
                let sounds = settings.as_ref().map(|s| &s.sounds);
                if let Some(menu) = sounds.and_then(|s| s.get(sender.tag() as usize)) {
                    play_chosen(menu);
                }
            });
        }

        // SAFETY: the signature is that of an action method, and of a notification's.
        #[unsafe(method(changed:))]
        fn changed_action(&self, _: Option<&NSObject>) {
            SETTINGS.with_borrow(|settings| {
                if let Some(settings) = settings {
                    settings.offer_to_save();
                }
            });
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
    // However Rino is quit, also from the Dock or by a logout.
    // SAFETY: the target implements the action and lives as long as the app.
    unsafe {
        NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
            &target,
            sel!(willTerminate:),
            Some(NSApplicationWillTerminateNotification),
            None,
        );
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

/// The language to listen for, from any thread.
pub fn language() -> Language {
    chosen(LANGUAGE, &LANGUAGES)
}

/// The name of the language that is chosen, from any thread.
pub fn language_name() -> &'static str {
    let language = language();
    let choice = LANGUAGES.iter().find(|(_, l)| *l == language);
    choice.unwrap_or(&LANGUAGES[0]).0
}

/// Listens for this language from now on, from any thread. Returns its name.
pub fn set_language(language: Language) -> &'static str {
    let choice = LANGUAGES.iter().find(|(_, l)| *l == language);
    let name = choice.unwrap_or(&LANGUAGES[0]).0;
    save_name(LANGUAGE, &NSString::from_str(name));
    DispatchQueue::main().exec_async(move || {
        SETTINGS.with_borrow(|settings| {
            if let Some(settings) = settings {
                settings.saved.borrow_mut().language = name.to_owned();
                let name = NSString::from_str(name);
                settings.language.selectItemWithTitle(&name);
                settings.offer_to_save();
            }
        });
    });
    name
}

/// OpenCode's name for the LLM that writes, from any thread.
pub fn model() -> &'static str {
    chosen(MODEL, &MODELS)
}

/// The chosen reasoning effort, from any thread.
pub fn effort() -> &'static str {
    chosen(EFFORT, &EFFORTS)
}

/// Plays the sound that a menu shows, so that it can be judged.
fn play_chosen(menu: &NSPopUpButton) {
    let name = menu.titleOfSelectedItem();
    if let Some(sound) = name.and_then(|name| NSSound::soundNamed(&name)) {
        // From the start, if it still plays.
        sound.stop();
        sound.play();
    }
}

/// The sound to play then, from any thread. `None` if the speaker wants none.
pub fn sound(chime: Chime) -> Option<&'static str> {
    let setting = CHIMES.iter().find(|(c, ..)| *c == chime);
    let saved = setting.and_then(|(.., setting)| saved_name(setting));
    sound_named(chime, saved.as_deref())
}

fn sound_named(chime: Chime, saved: Option<&str>) -> Option<&'static str> {
    if saved == Some(NO_SOUND) {
        return None;
    }
    let chosen = SOUNDS.into_iter().find(|s| Some(*s) == saved);
    Some(chosen.unwrap_or(chime.usual()))
}

fn saved_name(setting: &str) -> Option<String> {
    let saved = NSUserDefaults::standardUserDefaults().stringForKey(&NSString::from_str(setting));
    saved.map(|s| s.to_string())
}

/// The saved choice, or else the first.
fn chosen<T: Copy>(setting: &str, choices: &[(&'static str, T)]) -> T {
    saved_choice(setting, choices).1
}

fn chosen_name<T: Copy>(setting: &str, choices: &[(&'static str, T)]) -> &'static str {
    saved_choice(setting, choices).0
}

fn saved_choice<T: Copy>(setting: &str, choices: &[(&'static str, T)]) -> (&'static str, T) {
    let saved = saved_name(setting).unwrap_or_default();
    let choice = choices.iter().find(|(name, _)| *name == saved);
    *choice.unwrap_or(&choices[0])
}

fn save_name(setting: &str, name: &NSString) {
    write(setting, name);
    tracing::info!("{setting}: {name}");
}

fn write(setting: &str, value: &NSString) {
    // SAFETY: a string is a property list object.
    unsafe {
        NSUserDefaults::standardUserDefaults()
            .setObject_forKey(Some(value), &NSString::from_str(setting));
    }
}

/// Whether the speaker wants to teach Rino their sounds, from any thread.
pub fn wants_to_teach() -> bool {
    TEACH.load(Ordering::Relaxed)
}

/// Like `wants_to_teach`, and forgets it.
pub fn take_wish_to_teach() -> bool {
    TEACH.swap(false, Ordering::Relaxed)
}

/// Whether to keep what is said before each pause, from any thread. Not by default.
pub fn keeps_recordings() -> bool {
    NSUserDefaults::standardUserDefaults().boolForKey(&NSString::from_str(KEEP_RECORDINGS))
}

/// How loud the speaker was in the newest messages, the oldest first.
pub fn voice_levels() -> Vec<f32> {
    let key = NSString::from_str(VOICE_LEVELS);
    let saved = NSUserDefaults::standardUserDefaults().stringForKey(&key);
    levels_in(&saved.map(|s| s.to_string()).unwrap_or_default())
}

pub fn save_voice_levels(levels: &[f32]) {
    write(VOICE_LEVELS, &NSString::from_str(&levels_text(levels)));
}

fn levels_text(levels: &[f32]) -> String {
    let levels: Vec<_> = levels.iter().map(|l| format!("{l:.1}")).collect();
    levels.join(" ")
}

fn levels_in(text: &str) -> Vec<f32> {
    text.split_whitespace()
        .filter_map(|l| l.parse().ok())
        .collect()
}

/// A menu at `y`. `Settings::show_saved` chooses what is saved.
fn choice_menu<T>(
    main: MainThreadMarker,
    target: &Actions,
    y: f64,
    choices: &[(&str, T)],
) -> Retained<NSPopUpButton> {
    let frame = rect(WIDTH - PAD - 200.0, y, 200.0, 26.0);
    let menu = NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(main), frame, false);
    for (name, _) in choices {
        menu.addItemWithTitle(&NSString::from_str(name));
    }
    // SAFETY: the target implements the action and is kept in `Settings`.
    unsafe {
        menu.setTarget(Some(target.as_ref()));
        menu.setAction(Some(sel!(changed:)));
    }
    menu
}

fn heading(main: MainThreadMarker, text: &str, y: f64) -> Retained<NSTextField> {
    let label = NSTextField::labelWithString(&NSString::from_str(text), main);
    label.setFont(Some(&NSFont::boldSystemFontOfSize(13.0)));
    label.setFrame(rect(PAD, y, 180.0, 18.0));
    label
}

fn small_print(main: MainThreadMarker, text: &str, y: f64) -> Retained<NSTextField> {
    let label = NSTextField::labelWithString(&NSString::from_str(text), main);
    label.setFont(Some(&NSFont::systemFontOfSize(11.0)));
    label.setTextColor(Some(&NSColor::secondaryLabelColor()));
    label.setFrame(rect(PAD, y, WIDTH - PAD * 2.0, 18.0));
    label
}

fn key_field(main: MainThreadMarker, y: f64) -> Retained<NSTextField> {
    let field = NSTextField::textFieldWithString(&NSString::new(), main);
    field.setPlaceholderString(Some(&NSString::from_str("Paste your key here")));
    field.setFrame(rect(PAD, y, WIDTH - PAD * 2.0, 24.0));
    field
}

/// Opens the settings window, from any thread.
pub fn open() {
    DispatchQueue::main().exec_async(|| {
        let main = MainThreadMarker::new().expect("the main queue runs on the main thread");
        SETTINGS.with_borrow(|settings| {
            if let Some(settings) = settings {
                #[allow(deprecated)]
                NSApplication::sharedApplication(main).activateIgnoringOtherApps(true);
                // What they have changed but not saved stays, if it is open already.
                let is_open = settings.window.isVisible();
                settings.window.makeKeyAndOrderFront(None);
                if !is_open {
                    settings.show_saved();
                }
            }
        });
    });
}

fn save() {
    SETTINGS.with_borrow(|settings| {
        let (Some(settings), Some(name)) = (settings, KEY_NAME.get()) else {
            return;
        };
        let (new, old) = (settings.form(), settings.saved.borrow().clone());
        // First, as only this can fail.
        if let Err(e) = save_key(name, &new.key) {
            settings.say(&format!("Not saved: {e:#}"), &NSColor::systemRedColor());
            return;
        }
        for (setting, new, old) in [
            (LANGUAGE, &new.language, &old.language),
            (MODEL, &new.model, &old.model),
            (EFFORT, &new.effort, &old.effort),
        ] {
            if new != old {
                save_name(setting, &NSString::from_str(new));
            }
        }
        for (((.., setting), new), old) in CHIMES.iter().zip(&new.sounds).zip(&old.sounds) {
            if new != old {
                save_name(setting, &NSString::from_str(new));
            }
        }
        if new.language != old.language {
            hud::language_changed();
        }
        if new.keeps != old.keeps {
            NSUserDefaults::standardUserDefaults()
                .setBool_forKey(new.keeps, &NSString::from_str(KEEP_RECORDINGS));
            tracing::info!("{KEEP_RECORDINGS}: {}", new.keeps);
        }
        settings.window.close();
    });
}

fn save_key(name: &str, typed: &str) -> anyhow::Result<()> {
    // An empty field for a key that was never set is fine.
    if setup::api_key(name).map_or(String::new(), |key| masked(&key)) == typed {
        return Ok(());
    }
    if typed.contains('*') {
        return Err(anyhow!("replace the whole key, not part of it"));
    }
    setup::save_api_key(name, typed)
}

/// From the app's Info.plist, where `scripts/bundle.sh` puts it.
pub fn version() -> String {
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
        let key = key_field(main, 78.0);
        let labels = [
            heading(main, "Rino’s sounds", 710.0),
            small_print(main, "Choose one, or press ▶, to hear it.", 682.0),
            heading(main, "Your messages", 504.0),
            small_print(
                main,
                "What Rino sent lately. Say what you liked or not, if you want to.",
                476.0,
            ),
            heading(main, "Your voice", 422.0),
            small_print(
                main,
                "Kept on this Mac only, to learn from your voice when you have finished.",
                394.0,
            ),
            heading(main, "Your sounds", 340.0),
            small_print(
                main,
                "Teaches Rino to ignore your coughs, “hmm” and the like. English only.",
                312.0,
            ),
            heading(main, "Language", 260.0),
            small_print(
                main,
                "If you only speak one, choosing it avoids mix-ups.",
                232.0,
            ),
            heading(main, "Language model", 178.0),
            heading(main, "Reasoning effort", 142.0),
            small_print(
                main,
                "Reads your prompts and writes text for boxes. Your OpenCode key:",
                110.0,
            ),
        ];
        let language = choice_menu(main, &target, 255.0, &LANGUAGES);
        let names = SOUNDS.into_iter().chain([NO_SOUND]);
        let names: Vec<_> = names.map(|name| (name, ())).collect();
        let sounds = [646.0, 612.0, 578.0, 544.0].map(|y| {
            let menu = choice_menu(main, &target, y, &names);
            // SAFETY: the target implements the action and is kept in `Settings`.
            unsafe { menu.setAction(Some(sel!(hear:))) };
            menu
        });
        let model = choice_menu(main, &target, 173.0, &MODELS);
        let effort = choice_menu(main, &target, 137.0, &EFFORTS);
        // SAFETY: the target implements the action and lives as long as the app.
        unsafe {
            NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                &target,
                sel!(changed:),
                Some(NSControlTextDidChangeNotification),
                Some(&key),
            );
        }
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
        // SAFETY: the target implements the action and is kept in `Settings`.
        let teach = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str("Teach Rino…"),
                Some(target.as_ref()),
                Some(sel!(teach:)),
                main,
            )
        };
        teach.setFrame(rect(WIDTH - PAD - 120.0, 333.0, 120.0, 32.0));
        // SAFETY: the target implements the action and is kept in `Settings`.
        let messages = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str("Show messages…"),
                Some(target.as_ref()),
                Some(sel!(review:)),
                main,
            )
        };
        messages.setFrame(rect(WIDTH - PAD - 140.0, 497.0, 140.0, 32.0));
        // SAFETY: the target implements the action and is kept in `Settings`.
        let keep = unsafe {
            NSButton::checkboxWithTitle_target_action(
                &NSString::from_str("Keep my recordings"),
                Some(target.as_ref()),
                Some(sel!(changed:)),
                main,
            )
        };
        keep.setFrame(rect(WIDTH - PAD - 160.0, 420.0, 160.0, 22.0));
        let version = NSTextField::labelWithString(&NSString::from_str(&version()), main);
        version.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        version.setTextColor(Some(&NSColor::secondaryLabelColor()));
        version.setSelectable(true);
        version.setFrame(rect(PAD, 18.0, 240.0, 16.0));
        button.setFrame(rect(WIDTH - PAD - 80.0, 12.0, 80.0, 32.0));
        if let Some(content) = window.contentView() {
            for label in &labels {
                content.addSubview(label);
            }
            for (i, ((_, when, _), menu)) in CHIMES.iter().zip(&sounds).enumerate() {
                let y = menu.frame().origin.y + 5.0;
                content.addSubview(&small_print(main, when, y));
                content.addSubview(menu);
                let name = NSString::from_str(&format!("Play the sound for “{when}”"));
                // SAFETY: the target implements the action and is kept in `Settings`.
                let play = unsafe {
                    NSButton::buttonWithTitle_target_action(
                        &NSString::from_str("▶"),
                        Some(target.as_ref()),
                        Some(sel!(playSound:)),
                        main,
                    )
                };
                play.setToolTip(Some(&name));
                play.setTag(i as isize);
                let mut frame = menu.frame();
                frame.size.width -= 44.0;
                menu.setFrame(frame);
                play.setFrame(rect(
                    WIDTH - PAD - 40.0,
                    frame.origin.y,
                    40.0,
                    frame.size.height,
                ));
                content.addSubview(&play);
            }
            content.addSubview(&messages);
            content.addSubview(&keep);
            content.addSubview(&teach);
            content.addSubview(&language);
            content.addSubview(&model);
            content.addSubview(&effort);
            content.addSubview(&key);
            content.addSubview(&status);
            content.addSubview(&button);
            content.addSubview(&version);
        }
        Self {
            window,
            key,
            status,
            language,
            model,
            effort,
            sounds,
            keep,
            save: button,
            saved: RefCell::default(),
            _target: target,
            _icon: icon,
        }
    }

    /// Shows what is saved, and forgets what was changed but not saved.
    fn show_saved(&self) {
        let key = KEY_NAME.get().and_then(|name| setup::api_key(name));
        let key = key.map_or(String::new(), |key| masked(&key));
        self.key.setStringValue(&NSString::from_str(&key));
        for (menu, name) in [
            (&self.language, language_name()),
            (&self.model, chosen_name(MODEL, &MODELS)),
            (&self.effort, chosen_name(EFFORT, &EFFORTS)),
        ] {
            menu.selectItemWithTitle(&NSString::from_str(name));
        }
        for ((chime, ..), menu) in CHIMES.iter().zip(&self.sounds) {
            let name = sound(*chime).unwrap_or(NO_SOUND);
            menu.selectItemWithTitle(&NSString::from_str(name));
        }
        self.keep.setState(if keeps_recordings() {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        self.saved.replace(self.form());
        self.offer_to_save();
        // All selected, so that pasting replaces it.
        // SAFETY: any sender is allowed, and none is given.
        unsafe { self.key.selectText(None) };
    }

    /// What the window shows now.
    fn form(&self) -> Form {
        let title = |menu: &NSPopUpButton| {
            let title = menu.titleOfSelectedItem();
            title.map(|t| t.to_string()).unwrap_or_default()
        };
        Form {
            key: self.key.stringValue().to_string().trim().to_owned(),
            language: title(&self.language),
            model: title(&self.model),
            effort: title(&self.effort),
            sounds: [0, 1, 2, 3].map(|i| title(&self.sounds[i])),
            keeps: self.keep.state() == NSControlStateValueOn,
        }
    }

    fn offer_to_save(&self) {
        let is_changed = self.form() != *self.saved.borrow();
        self.save.setEnabled(is_changed);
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
    use super::*;

    #[test]
    fn a_sound_can_be_changed_or_turned_off() {
        assert_eq!(sound_named(Chime::Sent, None), Some("Glass"));
        assert_eq!(sound_named(Chime::Sent, Some("Ping")), Some("Ping"));
        assert_eq!(sound_named(Chime::Muted, Some("gone")), Some("Basso"));
        assert_eq!(sound_named(Chime::Muted, Some(NO_SOUND)), None);
    }

    #[test]
    fn voice_levels_survive_a_restart() {
        let levels = [-31.5, -28.0];
        assert_eq!(levels_in(&levels_text(&levels)), levels);
        assert!(levels_in("").is_empty());
    }

    #[test]
    fn a_masked_key_shows_only_its_start() {
        let key = format!("sk-or-v1-abc{}", "d".repeat(60));
        assert_eq!(masked(&key), "sk-or-v1-abc************");
        assert_eq!(masked("short-key"), "sh************");
    }
}

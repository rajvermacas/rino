//! Listens through the microphone for the start phrase and short commands.

use crate::{
    audio::{Mic, RATE},
    config::Config,
    hex::Hex,
    judge::Judge,
    macos::{
        ax::{self, Focus},
        hud::{self, Click, View},
        screen,
        window::{self, Installed},
    },
    phrases::{self, Wake},
    router::{self, Command, Jev, Place},
    sound,
    tiny::{Language, Tiny},
    vad::{FRAME, Segmenter, Silero},
};
use anyhow::Result;
use std::time::{Duration, Instant};

/// Speech this long is checked before it ends. Without the start phrase the
/// rest is never transcribed.
const EARLY_CHECK: usize = RATE * 2;
const POLL: Duration = Duration::from_millis(30);
/// How often the words on screen follow the speaker.
const REFRESH: Duration = Duration::from_millis(500);

const MAX_DRAFT_SECONDS: usize = 30 * 60;

/// What has been said since the last long silence, kept only in memory.
#[derive(Debug, Default, PartialEq)]
pub struct Draft {
    clips: Vec<Clip>,
}

#[derive(Debug, PartialEq)]
struct Clip {
    samples: usize,
    language: Language,
    text: String,
}

impl Draft {
    fn language(&self) -> Option<Language> {
        self.clips.last().map(|c| c.language)
    }

    /// Someone may talk all day without the stop phrase, so only the newest
    /// `max_seconds` of speech are kept. Noise is not.
    fn add(&mut self, clip: Clip, max_seconds: usize) {
        if clip.text.is_empty() {
            return;
        }
        self.clips.push(clip);
        let mut total: usize = self.clips.iter().map(|c| c.samples).sum();
        while total > max_seconds * RATE && self.clips.len() > 1 {
            total -= self.clips.remove(0).samples;
        }
    }

    /// Keeps only the first `length` bytes of `text("")`.
    fn truncate(&mut self, length: usize) {
        let mut start = 0;
        for clip in &mut self.clips {
            clip.text.truncate(length.saturating_sub(start));
            start += clip.text.len() + 1;
        }
        self.clips.retain(|c| !c.text.is_empty());
    }

    /// All that was said so far, followed by what is being said now.
    pub fn text(&self, current: &str) -> String {
        let said = self.clips.iter().map(|c| c.text.as_str());
        let parts: Vec<_> = said.chain([current]).filter(|t| !t.is_empty()).collect();
        parts.join(" ")
    }
}

/// Shows the text so far, or just the pill if no words were recognised yet.
fn show(status: String, is_live: bool, text: String) {
    if text.is_empty() {
        return hud::idle();
    }
    hud::show(View {
        status,
        is_live,
        text,
        cancel: "Clear",
        mute: "Mute",
        can_send: true,
        ..View::default()
    });
}

/// Asks whether to send `text` without everything after `keep` bytes, naming those
/// words, because they may be part of the message.
fn ask_to_send(text: String, keep: usize) {
    let choices = vec![
        format!("Yes, send without “{}”", shorten(&text[keep..])),
        "No, keep listening".into(),
    ];
    hud::show(View {
        status: "Finished?".into(),
        text,
        choices,
        cancel: "Clear",
        mute: "Mute",
        ..View::default()
    });
}

fn shorten(remark: &str) -> String {
    let remark = remark.trim_matches(|c: char| !c.is_alphanumeric());
    let mut short: String = remark.chars().take(30).collect();
    if short.len() < remark.len() {
        short.push('…');
    }
    short
}

/// Something to click once the speaker has agreed.
struct Pending {
    place: Clickable,
    /// What they said, a message after all if they disagree.
    clip: Clip,
}

enum Clickable {
    Control(String, ax::Element),
    /// An app, and a place on the screen.
    Spot(i32, (f64, f64)),
}

impl Clickable {
    /// Whether it worked.
    fn click(&self) -> bool {
        match self {
            Self::Control(name, control) => {
                let is_pressed = control.press();
                tracing::info!("clicked {name:?}: {is_pressed}");
                is_pressed
            }
            Self::Spot(pid, spot) => screen::click(*pid, *spot)
                .inspect_err(|e| tracing::warn!("{e:#}"))
                .is_ok(),
        }
    }
}

fn ask_to_click(pending: &Pending) {
    let choice = match &pending.place {
        Clickable::Control(name, _) => format!("Yes, click “{}”", shorten(name)),
        Clickable::Spot(..) => "Yes, click where the pointer is".into(),
    };
    hud::show(View {
        status: "Click this?".into(),
        text: pending.clip.text.clone(),
        choices: vec![choice, "No, it's a message".into()],
        cancel: "Clear",
        mute: "Mute",
        ..View::default()
    });
}

/// The answer to `ask_to_send`. `None` if the speaker goes on with the message.
fn yes_or_no(text: &str) -> Option<bool> {
    let words: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect();
    match words.join(" ").as_str() {
        "yes" | "yeah" | "yep" | "yes please" | "yes send" | "yes send it" | "yeah send it"
        | "send" | "send it" | "okay" | "ok" | "sure" | "haan" | "han" | "ha" | "ji haan"
        | "haan bhej do" | "one" | "number one" | "1" => Some(true),
        "no" | "nope" | "no no" | "not yet" | "nahi" | "nahin" | "no wait" | "wait" | "two"
        | "number two" | "2" | "keep listening" => Some(false),
        _ => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Ending {
    /// With the text before it.
    Mute(String),
    None,
    Abort,
}

/// Opens an app, with the cursor in an input where it has one. Whether it opened.
fn open(app: &Installed) -> bool {
    tracing::info!("opening {}", app.name);
    hud::show(View {
        status: format!("Opening {}…", app.name),
        is_busy: true,
        ..View::default()
    });
    match window::open(app) {
        Ok(app) => {
            let focus = ax::focus_input(&app, Duration::from_secs(2));
            tracing::info!("opened, ready for text: {}", focus.is_some());
            true
        }
        Err(e) => {
            tracing::warn!("{e:#}");
            false
        }
    }
}

/// Whether a stretch of speech ends with a command. Whether the message is
/// finished is for the model in judge.rs to say.
fn ending(text: &str, config: &Config) -> Ending {
    if phrases::is_abort(text, config) {
        return Ending::Abort;
    }
    if let Some(rest) = phrases::strip_mute(text) {
        return Ending::Mute(rest.to_owned());
    }
    Ending::None
}

/// A command, ready to be carried out.
enum Ordered {
    Open(Installed),
    Click,
}

#[derive(Debug, PartialEq)]
pub enum Message {
    Finished {
        /// Everything said, with the stop phrase still on the end.
        wake: Wake,
        /// The same, to go on with if the speaker wasn't finished after all.
        /// Absent when the Send button ended the message.
        draft: Option<Draft>,
    },
    Aborted,
}

/// A message that goes on after what sounded like its end.
pub struct Resume {
    pub draft: Draft,
    pub audio: Vec<f32>,
    pub input: Input,
}

pub enum Overheard {
    Cancel,
    Speech(Vec<f32>),
}

/// The microphone, with what it has heard and nobody has looked at yet.
pub struct Input {
    mic: Mic,
    audio: Vec<f32>,
}

impl Input {
    pub fn open() -> Result<Self> {
        Ok(Self {
            mic: Mic::open()?,
            audio: Vec::new(),
        })
    }
}

/// Whether "cancel" is all that was said.
pub fn is_cancel(text: &str, config: &Config) -> bool {
    ["cancel", &config.abort_phrase]
        .into_iter()
        .chain(config.abort_phrase_variants.iter().map(String::as_str))
        .any(|phrase| sound::strip_suffix(text, phrase) == Some(""))
}

/// Holds the microphone open for as long as it exists.
pub struct Listener<'a> {
    config: &'a Config,
    hex: &'a Hex,
    /// Without it, Hex transcribes.
    tiny: Option<&'a Tiny>,
    vad: &'a mut Silero,
    segmenter: Segmenter,
    input: Input,
}

impl<'a> Listener<'a> {
    pub fn open(
        config: &'a Config,
        hex: &'a Hex,
        tiny: Option<&'a Tiny>,
        vad: &'a mut Silero,
    ) -> Result<Self> {
        Ok(Self::new(config, hex, tiny, vad, Input::open()?))
    }

    pub fn new(
        config: &'a Config,
        hex: &'a Hex,
        tiny: Option<&'a Tiny>,
        vad: &'a mut Silero,
        input: Input,
    ) -> Self {
        Self {
            config,
            hex,
            tiny,
            vad,
            segmenter: Segmenter::new(&config.vad),
            input,
        }
    }

    /// Hands over the microphone without missing anything.
    pub fn into_input(self) -> Input {
        self.input
    }

    /// Handles the audio that has arrived. Returns an utterance if one ended.
    fn poll(&mut self) -> Result<Option<Vec<f32>>> {
        let Input { mic, audio } = &mut self.input;
        audio.extend(mic.read()?);
        while audio.len() >= FRAME {
            let frame: Vec<f32> = audio.drain(..FRAME).collect();
            let score = self.vad.score(&frame)?;
            if let Some(utterance) = self.segmenter.push(&frame, score) {
                return Ok(Some(utterance));
            }
        }
        Ok(None)
    }

    pub fn is_hearing_speech(&self) -> bool {
        self.segmenter.current().is_some()
    }

    /// For commands such as "cancel" and "number two", which are in English.
    async fn transcribe(&self, audio: &[f32]) -> Result<String> {
        match self.tiny {
            Some(tiny) => tiny.transcribe(audio, Language::English),
            None => self.hex.transcribe(audio).await,
        }
    }

    /// Whether Hex is recording by itself. Rino works without Hex running.
    async fn is_hex_dictating(&self) -> bool {
        self.hex.is_dictating().await.unwrap_or(false)
    }

    /// The next thing said, as text.
    pub async fn hear(&mut self) -> Result<String> {
        loop {
            if let Some(utterance) = self.poll()? {
                return self.transcribe(&utterance).await;
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// Like `hear`, but gives up if nothing has been said in time.
    pub async fn hear_within(&mut self, time: Duration) -> Result<Option<String>> {
        let deadline = tokio::time::Instant::now() + time;
        while tokio::time::Instant::now() < deadline {
            if let Some(utterance) = self.poll()? {
                return self.transcribe(&utterance).await.map(Some);
            }
            tokio::time::sleep(POLL).await;
        }
        Ok(None)
    }

    /// What was said, if anything, while a message is on its way. The stop
    /// phrase once more, or a noise, doesn't count.
    pub async fn overhear(&mut self) -> Result<Option<Overheard>> {
        let Some(audio) = self.poll()? else {
            return Ok(None);
        };
        let text = self.transcribe(&audio).await?;
        if is_cancel(&text, self.config) {
            return Ok(Some(Overheard::Cancel));
        }
        let is_nothing = text.is_empty() || phrases::strip_stop(&text, self.config) == Some("");
        Ok((!is_nothing).then_some(Overheard::Speech(audio)))
    }

    /// Waits for the stop phrase and returns all that was said before it,
    /// showing it on screen meanwhile. Starts with `draft` and then `audio`. What
    /// is said stays in `draft` until it is sent, aborted or cleared. `started_in`
    /// becomes the input that had the keyboard when it began.
    pub async fn wait_for_message(
        &mut self,
        tiny: &Tiny,
        judge: Option<&Judge>,
        draft: &mut Draft,
        started_in: &mut Option<Focus>,
        mut audio: Option<Vec<f32>>,
    ) -> Result<Message> {
        let waiting = "Say “send it” to send".to_owned();
        let mut next_refresh = Instant::now();
        let mut was_speaking = false;
        // Speech that Hex is recording by itself must not be sent twice.
        let mut is_hex_dictating = false;
        // What to send if the speaker says yes to "Send without ...?"
        let mut offer: Option<String> = None;
        // The same for a click. Never both.
        let mut pending: Option<Pending> = None;
        hud::take_click();
        show(waiting.clone(), false, draft.text(""));
        loop {
            let utterance = match audio.take() {
                Some(audio) => Some(audio),
                None => self.poll()?,
            };
            match hud::take_click() {
                Some(Click::Cancel) => {
                    *draft = Draft::default();
                    offer = None;
                    pending = None;
                    self.segmenter.ignore_current();
                    hud::idle();
                    tracing::info!("cleared");
                    continue;
                }
                Some(Click::Choice(answer)) => {
                    if let Some(asked) = pending.take()
                        && !(answer == 0 && asked.place.click())
                    {
                        draft.add(asked.clip, MAX_DRAFT_SECONDS);
                    }
                    if let Some(text) = offer.take().filter(|_| answer == 0) {
                        tracing::info!("sent by click");
                        return Ok(self.finished(&text, draft));
                    }
                    show(waiting.clone(), false, draft.text(""));
                }
                Some(Click::Send) => {
                    // Include what is being said right now.
                    if let Some(audio) = utterance.as_deref().or(self.segmenter.current()) {
                        let language = tiny.language(audio, draft.language());
                        let clip = Clip {
                            samples: audio.len(),
                            language,
                            text: tiny.transcribe(audio, language)?,
                        };
                        draft.add(clip, MAX_DRAFT_SECONDS);
                    }
                    let said = draft.text("");
                    let said = phrases::strip_stop(&said, self.config).unwrap_or(&said);
                    tracing::info!("sent by click");
                    return Ok(Message::Finished {
                        wake: self.finish(said),
                        draft: None,
                    });
                }
                _ => {}
            }
            let is_speaking = self.is_hearing_speech();
            if is_speaking && !was_speaking {
                if draft.clips.is_empty() {
                    *started_in = ax::focus();
                    let place = started_in.as_ref().map(Focus::describe);
                    tracing::info!(
                        "speech began in {}",
                        place.as_deref().unwrap_or("no window")
                    );
                }
                is_hex_dictating = self.is_hex_dictating().await;
                next_refresh = Instant::now() + REFRESH;
            }
            was_speaking = is_speaking;
            if let Some(audio) = utterance {
                if is_hex_dictating || self.is_hex_dictating().await {
                    show(waiting.clone(), false, draft.text(""));
                    continue;
                }
                let language = tiny.language(&audio, draft.language());
                let text = tiny.transcribe(&audio, language)?;
                tracing::info!("heard {language:?} {text:?}");
                let answer = yes_or_no(&text);
                if let Some(asked) = pending.take() {
                    if text.is_empty() {
                        ask_to_click(&asked);
                        pending = Some(asked);
                        continue;
                    }
                    if !(answer == Some(true) && asked.place.click()) {
                        draft.add(asked.clip, MAX_DRAFT_SECONDS);
                    }
                    show(waiting.clone(), false, draft.text(""));
                    if answer.is_some() {
                        continue;
                    }
                }
                if text.is_empty() && (offer.is_none() || answer.is_none()) {
                    // A noise doesn't answer the question.
                    match &offer {
                        Some(offer) => ask_to_send(draft.text(""), offer.len()),
                        None => show(waiting.clone(), false, draft.text("")),
                    }
                    continue;
                }
                let answer = offer.take().zip(answer);
                if let Some((offer, is_yes)) = answer {
                    tracing::info!("answered {}", if is_yes { "yes" } else { "no" });
                    if is_yes {
                        return Ok(self.finished(&offer, draft));
                    }
                    show(waiting.clone(), false, draft.text(""));
                    continue;
                }
                let clip = |text| Clip {
                    samples: audio.len(),
                    language,
                    text,
                };
                match ending(&text, self.config) {
                    Ending::Abort => return Ok(Message::Aborted),
                    Ending::Mute(rest) => {
                        draft.add(clip(rest), MAX_DRAFT_SECONDS);
                        // The caller sees this and drops the listener.
                        hud::mute();
                    }
                    Ending::None => {
                        if draft.clips.is_empty()
                            && let Some(judge) = judge
                            && let Some(command) = self.command(judge, &text).await
                        {
                            let is_done = match command {
                                Ordered::Open(app) => open(&app),
                                Ordered::Click => {
                                    let place = self.place_to_click(started_in.as_ref(), &text);
                                    match place.await {
                                        Some((place, true)) => place.click(),
                                        Some((place, false)) => {
                                            if let Clickable::Spot(_, spot) = &place {
                                                screen::point_at(*spot);
                                            }
                                            let clip = clip(text);
                                            let asked = Pending { place, clip };
                                            ask_to_click(&asked);
                                            pending = Some(asked);
                                            continue;
                                        }
                                        None => false,
                                    }
                                }
                            };
                            if is_done {
                                show(waiting.clone(), false, String::new());
                                continue;
                            }
                        }
                        let words = text.len();
                        draft.add(clip(text), MAX_DRAFT_SECONDS);
                        show(waiting.clone(), false, draft.text(""));
                        let said = draft.text("");
                        let Some(remark) = judge.and_then(|j| j.strip(&said)) else {
                            continue;
                        };
                        // Whoever means it pauses before it.
                        let has_pause = remark.before.len() <= said.len() - words;
                        if remark.is_sure && has_pause {
                            return Ok(self.finished(remark.before, draft));
                        }
                        tracing::info!("asking whether to send, pause before it: {has_pause}");
                        ask_to_send(said.clone(), remark.before.len());
                        offer = Some(remark.before.to_owned());
                    }
                }
            } else if is_speaking && !is_hex_dictating && Instant::now() >= next_refresh {
                let started = Instant::now();
                let current = self.segmenter.current().unwrap_or_default();
                let language = tiny.language(current, draft.language());
                let rough = tiny.transcribe_once(current, language)?;
                show("Listening…".into(), true, draft.text(&rough));
                // Long speech takes longer to redo, so do it less often.
                next_refresh = Instant::now() + REFRESH.max(started.elapsed() * 4);
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// What `said` asks to do, if it is nothing but a command.
    async fn command(&mut self, judge: &Judge, said: &str) -> Option<Ordered> {
        if said.is_empty() || !self.config.jev.enabled || self.config.jev.on_this_mac {
            return None;
        }
        let mut apps = window::installed_apps();
        let names: Vec<String> = apps.iter().map(|a| a.name.clone()).collect();
        if !router::may_be_command(judge, said, &names) {
            return None;
        }
        let jev = Jev::new(&self.config.jev).ok()?;
        let command = jev.command(said, &names).await;
        match command
            .inspect_err(|e| tracing::warn!("Jev: {e:#}"))
            .ok()??
        {
            Command::Open(app) => Some(Ordered::Open(apps.swap_remove(app))),
            Command::Click => Some(Ordered::Click),
        }
    }

    /// Where to click in `window` to do what `said` asks, and whether that is sure.
    async fn place_to_click(
        &self,
        window: Option<&Focus>,
        said: &str,
    ) -> Option<(Clickable, bool)> {
        let window = window.filter(|w| w.is_current())?;
        hud::show(View {
            status: "Looking at the window…".into(),
            is_busy: true,
            text: said.into(),
            ..View::default()
        });
        let mut controls = window.controls();
        let picture = screen::picture(window.pid());
        tracing::info!(
            "{} controls, picture: {}",
            controls.len(),
            picture.is_some()
        );
        let names: Vec<String> = controls.iter().map(|(name, _)| name.clone()).collect();
        let jev = Jev::new(&self.config.jev).ok()?;
        let click = jev
            .click(said, window.app_name(), &names, picture.as_ref())
            .await
            .inspect_err(|e| tracing::warn!("Jev: {e:#}"))
            .ok()??;
        let place = match click.place {
            Place::Control(i) => {
                let (name, control) = controls.swap_remove(i);
                Clickable::Control(name, control)
            }
            Place::Spot(x, y) => Clickable::Spot(window.pid(), picture?.spot(x, y)?),
        };
        // The window may have changed in the meantime.
        window.is_current().then_some((place, click.is_sure))
    }

    /// Sends `text`, the beginning of `draft`.
    fn finished(&self, text: &str, draft: &mut Draft) -> Message {
        draft.truncate(text.len());
        Message::Finished {
            wake: self.finish(text),
            draft: Some(std::mem::take(draft)),
        }
    }

    fn finish(&self, said: &str) -> Wake {
        let text = format!("{said} {}", self.config.stop_phrase);
        phrases::match_start(&text, self.config).unwrap_or(Wake {
            alias: None,
            rest: text,
        })
    }

    /// Waits for the start phrase at the beginning of an utterance.
    pub async fn wait_for_start(&mut self) -> Result<Wake> {
        let mut checked = false;
        loop {
            if let Some(utterance) = self.poll()? {
                checked = false;
                let text = self.hex.transcribe(&utterance).await?;
                if let Some(wake) = phrases::match_start(&text, self.config) {
                    return Ok(wake);
                }
                tracing::debug!("not a start phrase: {text:?}");
            }
            match self.segmenter.current() {
                Some(audio) if !checked && audio.len() >= EARLY_CHECK => {
                    checked = true;
                    let text = self.hex.transcribe(audio).await?;
                    if phrases::match_start(&text, self.config).is_none() {
                        self.segmenter.ignore_current();
                    }
                }
                None => checked = false,
                _ => {}
            }
            tokio::time::sleep(POLL).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_talk_keeps_only_the_newest() {
        let mut draft = Draft::default();
        for n in [1.0, 2.0, 3.0] {
            let clip = Clip {
                samples: 4 * RATE,
                language: Language::English,
                text: format!("part {n}"),
            };
            draft.add(clip, 10);
        }
        assert_eq!(draft.text("and now"), "part 2 part 3 and now");
        assert_eq!(draft.text(""), "part 2 part 3");
        let noise = Clip {
            samples: 60 * RATE,
            language: Language::English,
            text: String::new(),
        };
        draft.add(noise, 10);
        assert_eq!(draft.text(""), "part 2 part 3");
        draft.truncate("part 2 pa".len());
        assert_eq!(draft.text(""), "part 2 pa");
        draft.truncate("part 2".len());
        assert_eq!(draft.text(""), "part 2");
    }

    #[test]
    fn only_a_plain_yes_or_no_answers_the_question() {
        for (text, answer) in [
            ("Yes.", Some(true)),
            ("Yeah, send it.", Some(true)),
            ("Not yet.", Some(false)),
            ("Yes, and make it blue.", None),
            ("", None),
        ] {
            assert_eq!(yes_or_no(text), answer, "{text}");
        }
    }

    #[test]
    fn a_long_remark_is_shortened_for_the_question() {
        assert_eq!(shorten(" Go for it."), "Go for it");
        assert_eq!(
            shorten(" Whenever I finish my prompt, it sends."),
            "Whenever I finish my prompt, i…"
        );
    }
}

//! Listens through the microphone for the start phrase and short commands.

use crate::{
    audio::{Mic, RATE},
    check::{BY_REMARK, Check, Clicked, Fate, end, scene},
    chime::{self, Chime},
    config::Config,
    feedback::Pause,
    hex::Hex,
    loudness::Usual,
    macos::{
        ax::{self, Focus, Target},
        hud::{self, Click, View},
        inject, settings,
        window::{self, Installed},
    },
    notes,
    phrases::{self, Exact, Wake},
    recordings::{self, Recording},
    router::Chooser,
    run, setup, sound,
    speech::{Language, Recognizer},
    turn,
    vad::{FRAME, Segmenter, Silero, Utterance},
    writer::{self, Kind, Reading, State, Step},
};
use anyhow::{Result, ensure};
use std::time::{Duration, Instant};
use tokio::process::Command;

/// Speech this long is checked before it ends. Without the start phrase the
/// rest is never transcribed.
const EARLY_CHECK: usize = RATE * 2;
/// A little less than the microphone buffers.
const KEPT_AUDIO: Duration = Duration::from_secs(9);
/// Half a second.
const QUIET_FRAMES: usize = 16;
/// Answers "hello".
const CHIME: &str = "/System/Library/Sounds/Glass.aiff";
/// How often a step is tried.
const STEP_TRIES: usize = 3;
const POLL: Duration = Duration::from_millis(30);
/// How often the words on screen follow the speaker.
const REFRESH: Duration = Duration::from_millis(500);

const MAX_DRAFT_SECONDS: usize = 30 * 60;

/// What has been said since the last long silence, kept only in memory.
#[derive(Debug, Default, PartialEq)]
pub struct Draft {
    clips: Vec<Clip>,
    /// The number of its first pause, which its recordings go by.
    began: Option<u64>,
    /// Its pauses so far.
    pauses: Vec<Pause>,
    /// The last seconds of what was said.
    voice: Vec<f32>,
}

#[derive(Debug, PartialEq)]
struct Clip {
    samples: usize,
    /// How loud it was said, in dB.
    level: Option<f32>,
    text: String,
}

impl Draft {
    /// The number that its recordings go by, if it has any pause.
    pub fn number(&self) -> Option<u64> {
        self.began
    }

    pub fn pauses(&self) -> &[Pause] {
        &self.pauses
    }

    /// Notes what the LLM and the voice said at this pause.
    fn note_pause(&mut self, check: Option<&Check>) {
        let Some(check) = check else { return };
        // A click may come back to the same pause, once the LLM has answered.
        self.pauses.retain(|p| p.pause != check.pause);
        let state = check.reading.as_ref().map(|r| r.state);
        self.pauses.push(Pause {
            pause: check.pause,
            heard: check.heard.clone(),
            state: state.map_or(String::new(), |state| format!("{state:?}")),
            why: check.reason(),
            voice: check.voice.map(|v| v.score),
            sounds_unfinished: check.voice.is_some_and(|v| v.is_unfinished),
        });
    }

    /// Empties it because the speaker doesn't want it, and deletes its recordings.
    pub fn throw_away(&mut self) {
        if let Some(message) = std::mem::take(self).began {
            recordings::forget(message);
        }
    }

    /// Only as much as Smart Turn listens to.
    fn keep_voice(&mut self, audio: &[f32]) {
        self.voice.extend(audio);
        let extra = self.voice.len().saturating_sub(turn::SAMPLES);
        self.voice.drain(..extra);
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

    /// How loud each stretch of speech in it was.
    pub fn levels(&self) -> Vec<f32> {
        self.clips.iter().filter_map(|c| c.level).collect()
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
    show_why(status, is_live, text, String::new());
}

/// Like `show`, with the reason why the message isn't sent yet.
fn show_why(status: String, is_live: bool, text: String, why: String) {
    if text.is_empty() {
        return hud::idle();
    }
    hud::show(View {
        status,
        is_live,
        text,
        why,
        cancel: "Clear",
        mute: "Mute",
        can_send: true,
        ..View::default()
    });
}

/// The message that is left after a request was carried out: what was begun before it,
/// and then what the request ended with.
fn left_to_say(outcome: &Outcome, begun: Option<&str>) -> Option<String> {
    let rest = match outcome {
        Outcome::Rest(rest) => Some(rest.as_str()),
        _ => None,
    };
    let parts: Vec<&str> = begun.into_iter().chain(rest).collect();
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// Waits until the window in front looks finished: a new title, or none for a while,
/// that stays.
async fn settle(before: Option<String>) {
    let start = Instant::now();
    let mut last = before.clone();
    let mut since = start;
    while start.elapsed() < Duration::from_secs(8) {
        let title = ax::focus().map(|w| w.title());
        if title != last {
            last = title;
            since = Instant::now();
        }
        let patience = if last == before { 2500 } else { 1200 };
        if since.elapsed() > Duration::from_millis(patience) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

/// What is left of a request that was stopped. The words of a note stay, because Notes may
/// not have them.
fn stopped(kind: Kind) -> Outcome {
    if kind != Kind::Note {
        return Outcome::Done;
    }
    let why = "Stopped. Look whether Notes has it, then press Send to try again, or Clear.";
    Outcome::NotNoted(why.into())
}

/// Ends once the speaker clicks Stop.
async fn stop_click() {
    while !hud::take_cancel() {
        tokio::time::sleep(POLL).await;
    }
}

fn busy(status: &str, said: &str) {
    hud::show(View {
        status: status.into(),
        is_busy: true,
        text: said.into(),
        cancel: "Stop",
        ..View::default()
    });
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
/// finished is for the LLM to say.
fn ending(text: &str, config: &Config) -> Ending {
    if phrases::is_abort(text, config) {
        return Ending::Abort;
    }
    if let Some(rest) = phrases::strip_mute(text) {
        return Ending::Mute(rest.to_owned());
    }
    Ending::None
}

/// What became of something said.
#[derive(Debug, PartialEq)]
enum Outcome {
    /// Done, and this is to be shown.
    Told(&'static str, String),
    Done,
    /// Done, and another app is in front because of it.
    Opened,
    /// Nothing was tried, because the window has nothing to do it with, or not yet.
    Missing,
    /// Nothing to do: it is a message.
    Message,
    /// Only this is left, and it is a message.
    Rest(String),
    /// This step didn't work.
    Stopped(String),
    /// The note wasn't taken, for this reason.
    NotNoted(String),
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
    pub speech: Utterance,
    pub input: Input,
}

pub enum Overheard {
    Cancel,
    Speech(Utterance),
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

/// Whether `speech` is too quiet to be the speaker's, which goes into the log.
fn is_skipped(speech: &Utterance, usual: &mut Usual, in_message: bool) -> bool {
    let is_skipped = usual.skips(speech, in_message, Instant::now());
    if is_skipped {
        let seconds = speech.audio.len() as f32 / RATE as f32;
        let level = compared(speech.level, usual);
        tracing::info!("skipped {seconds:.1} s, level {level}");
    }
    is_skipped
}

/// A level next to the usual one, for the log.
fn compared(level: f32, usual: &Usual) -> String {
    let usual = usual.level();
    let usual = usual.map_or("not known yet".into(), |u| format!("{u:.1} dB"));
    format!("{level:.1} dB, usually {usual}")
}

/// Holds the microphone open for as long as it exists.
pub struct Listener<'a> {
    config: &'a Config,
    hex: &'a Hex,
    /// Without it, Hex transcribes.
    recognizer: Option<&'a Recognizer>,
    vad: &'a mut Silero,
    segmenter: Segmenter,
    /// For how long there has been no speech.
    quiet_frames: usize,
    /// Whether a single short word may answer a question.
    expects_answer: bool,
    input: Input,
}

impl<'a> Listener<'a> {
    pub fn open(
        config: &'a Config,
        hex: &'a Hex,
        recognizer: Option<&'a Recognizer>,
        vad: &'a mut Silero,
    ) -> Result<Self> {
        Ok(Self::new(config, hex, recognizer, vad, Input::open()?))
    }

    pub fn new(
        config: &'a Config,
        hex: &'a Hex,
        recognizer: Option<&'a Recognizer>,
        vad: &'a mut Silero,
        input: Input,
    ) -> Self {
        Self {
            config,
            hex,
            recognizer,
            vad,
            segmenter: Segmenter::new(&config.vad),
            quiet_frames: 0,
            expects_answer: false,
            input,
        }
    }

    /// Hands over the microphone without missing anything.
    pub fn into_input(self) -> Input {
        self.input
    }

    /// Handles the audio that has arrived. Returns an utterance if one ended.
    fn poll(&mut self) -> Result<Option<Utterance>> {
        let Input { mic, audio } = &mut self.input;
        audio.extend(mic.read()?);
        if window::is_away() {
            // Any voice in the room could answer a question.
            audio.clear();
            self.segmenter.ignore_current();
            return Ok(None);
        }
        while audio.len() >= FRAME {
            let frame: Vec<f32> = audio.drain(..FRAME).collect();
            let score = self.vad.score(&frame)?;
            if let Some(utterance) = self.segmenter.push(&frame, score) {
                return Ok(Some(utterance));
            }
            // Or else it hardly notices a short word, such as "hello".
            let is_quiet = score < 0.15 && self.segmenter.current().is_none();
            self.quiet_frames = if is_quiet { self.quiet_frames + 1 } else { 0 };
            if self.quiet_frames >= QUIET_FRAMES {
                self.quiet_frames = 0;
                self.vad.forget();
            }
        }
        Ok(None)
    }

    /// Drops what the microphone picked up if Rino was busy for so long that only a part
    /// of it was kept. Often that is a video. What was said during less is still heard.
    fn forget_old_audio(&mut self, busy_since: Instant) -> Result<()> {
        if busy_since.elapsed() < KEPT_AUDIO {
            return Ok(());
        }
        self.input.mic.read()?;
        self.input.audio.clear();
        self.segmenter.ignore_current();
        Ok(())
    }

    /// For a question that a single short word may answer.
    pub fn expect_short_answer(&mut self) {
        self.segmenter.expect_short_answer();
        self.expects_answer = true;
        self.vad.forget();
    }

    pub fn is_hearing_speech(&self) -> bool {
        self.segmenter.current().is_some()
    }

    /// Whether someone is speaking who isn't too far away to be the speaker.
    pub fn is_hearing_speaker(&self, usual: &Usual, in_message: bool) -> bool {
        let level = self.segmenter.current_level();
        level.is_some_and(|level| !usual.is_distant(level, in_message, Instant::now()))
    }

    /// For commands such as "cancel" and "number two", which are in English.
    async fn transcribe(&self, audio: &[f32]) -> Result<String> {
        match self.recognizer {
            Some(recognizer) => recognizer.transcribe(audio),
            None => self.hex.transcribe(audio).await,
        }
    }

    /// Whether Hex is recording by itself. Rino works without Hex running.
    async fn is_hex_dictating(&self) -> bool {
        self.hex.is_dictating().await.unwrap_or(false)
    }

    /// The sound of the next thing said, if it has ended by now.
    pub async fn next_utterance(&mut self) -> Result<Option<Vec<f32>>> {
        let utterance = self.poll()?;
        if utterance.is_none() {
            tokio::time::sleep(POLL).await;
        }
        Ok(utterance.map(|u| u.audio))
    }

    /// The next thing said, as text.
    pub async fn hear(&mut self) -> Result<String> {
        loop {
            if let Some(utterance) = self.poll()? {
                return self.transcribe(&utterance.audio).await;
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// Like `hear`, but gives up if nothing has been said in time.
    pub async fn hear_within(&mut self, time: Duration) -> Result<Option<String>> {
        let deadline = tokio::time::Instant::now() + time;
        while tokio::time::Instant::now() < deadline {
            if let Some(utterance) = self.poll()? {
                return self.transcribe(&utterance.audio).await.map(Some);
            }
            tokio::time::sleep(POLL).await;
        }
        Ok(None)
    }

    /// What was said, if anything, while a message is on its way. The stop
    /// phrase once more, or a noise, doesn't count.
    pub async fn overhear(&mut self, usual: &mut Usual) -> Result<Option<Overheard>> {
        let Some(speech) = self.poll()?.filter(|s| !is_skipped(s, usual, true)) else {
            return Ok(None);
        };
        let text = self.transcribe(&speech.audio).await?;
        if is_cancel(&text, self.config) {
            return Ok(Some(Overheard::Cancel));
        }
        let is_nothing = text.is_empty() || phrases::strip_stop(&text, self.config) == Some("");
        Ok((!is_nothing).then_some(Overheard::Speech(speech)))
    }

    /// Waits for the stop phrase and returns all that was said before it,
    /// showing it on screen meanwhile. Starts with `draft` and then `speech`. What
    /// is said stays in `draft` until it is sent, aborted or cleared. `started_in`
    /// becomes the input that had the keyboard when it began. Speech far below the
    /// `usual` level is skipped.
    pub async fn wait_for_message(
        &mut self,
        recognizer: &Recognizer,
        draft: &mut Draft,
        started_in: &mut Option<Focus>,
        usual: &mut Usual,
        mut speech: Option<Utterance>,
    ) -> Result<Message> {
        // With an LLM, a message is sent when the speaker is finished.
        let config = self.config;
        let (router, llm) = (&config.router, &config.llm);
        let is_online = router.enabled && !router.on_this_mac;
        let reads =
            is_online && (llm.api_key_env.is_empty() || setup::api_key(&llm.api_key_env).is_some());
        let waiting = if reads {
            "Sends when you finish".to_owned()
        } else {
            BY_REMARK.to_owned()
        };
        let start_check = |heard: String, window: Option<&Focus>, quiet_since, may_ask, voice| {
            reads.then(|| Check::start(config, heard, window, quiet_since, may_ask, voice))
        };
        let mut check: Option<Check> = None;
        let mut next_refresh = Instant::now();
        let mut was_speaking = false;
        // Speech that Hex is recording by itself must not be sent twice.
        let mut is_hex_dictating = false;
        // Whether Send was clicked before the LLM had read the message.
        let mut is_clicked = false;
        // Whether `draft` is only one sound, so short that it may have been a noise.
        let mut is_doubtful = false;
        if reads {
            self.segmenter.hear_all();
        }
        // What the panel says of `check`. Empty once it says something else.
        let mut shown = String::new();
        hud::take_click();
        show(waiting.clone(), false, draft.text(""));
        loop {
            let ended = match speech.take() {
                Some(speech) => Some(speech),
                None => self.poll()?,
            };
            let in_message = !draft.clips.is_empty();
            let has_ended = ended.is_some();
            let utterance = ended.filter(|s| !is_skipped(s, usual, in_message));
            // Once loud enough, it stays the speaker's until it ends.
            let is_speaking = self.is_hearing_speaker(usual, in_message)
                || was_speaking && self.is_hearing_speech();
            match hud::take_click() {
                Some(Click::Cancel) => {
                    draft.throw_away();
                    end(&mut check, Fate::Cleared);
                    check = None;
                    is_clicked = false;
                    self.segmenter.ignore_current();
                    hud::idle();
                    chime::play(Chime::Canceled);
                    tracing::info!("cleared");
                    continue;
                }
                Some(Click::Send) => {
                    // Include what is being said right now.
                    let now = self.segmenter.current().filter(|_| is_speaking);
                    let now = now.zip(self.segmenter.current_level());
                    let ended = utterance.as_ref().map(|s| (&s.audio[..], s.level));
                    if let Some((audio, level)) = ended.or(now) {
                        let clip = Clip {
                            samples: audio.len(),
                            level: Some(level),
                            text: recognizer.transcribe(audio)?,
                        };
                        draft.add(clip, MAX_DRAFT_SECONDS);
                    }
                    let said = draft.text("");
                    // A click after more was said is no remark on the last pause.
                    let of_all = check.as_ref().is_some_and(|c| c.heard == said);
                    match check.as_mut().map(|c| (c.clicked(&said), c)) {
                        Some((Clicked::Note, note)) => {
                            note.problem = None;
                            is_clicked = true;
                            continue;
                        }
                        Some((Clicked::Read, before)) => {
                            // What is being said is in the draft already.
                            self.segmenter.ignore_current();
                            let note = before.note();
                            draft.note_pause(Some(before));
                            before.end(Fate::WentOn);
                            let now = Instant::now();
                            check = start_check(said, started_in.as_ref(), now, false, None);
                            if let Some(check) = &mut check {
                                check.earlier = note;
                            }
                            is_clicked = true;
                            show("Understanding…".into(), false, draft.text(""));
                            continue;
                        }
                        _ => {}
                    }
                    let fate = if of_all {
                        Fate::SentByClick
                    } else {
                        Fate::WentOn
                    };
                    draft.note_pause(check.as_ref());
                    end(&mut check, fate);
                    let mut check_of_all = check.take().filter(|_| of_all);
                    if let Some(check) = &mut check_of_all {
                        check.ask_now();
                    }
                    if check_of_all.as_ref().is_some_and(|c| !c.task.is_empty()) {
                        check = check_of_all;
                        is_clicked = true;
                        show("Sending…".into(), false, said);
                        continue;
                    }
                    let check = check_of_all;
                    let exact = check.as_ref().and_then(Check::exact);
                    let said = match &check {
                        Some(check) => check.said(),
                        None => phrases::strip_stop(&said, config).unwrap_or(&said),
                    };
                    tracing::info!("sent by click");
                    return Ok(Message::Finished {
                        wake: Wake {
                            exact,
                            ..self.finish(said)
                        },
                        draft: None,
                    });
                }
                _ => {}
            }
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
            if was_speaking && !is_speaking && !has_ended {
                tracing::info!("too short, ignored");
            }
            if was_speaking && has_ended && utterance.is_none() {
                // Its first words may be on the panel.
                show(waiting.clone(), false, draft.text(""));
                shown.clear();
            }
            was_speaking = is_speaking;
            if is_speaking || utterance.is_some() {
                shown.clear();
            }
            if let Some(check) = check.as_mut().filter(|_| is_speaking) {
                check.quiet_since = Instant::now();
            }
            if let Some(Utterance { audio, level, .. }) = utterance {
                if is_hex_dictating || self.is_hex_dictating().await {
                    show(waiting.clone(), false, draft.text(""));
                    continue;
                }
                let quiet_since = Instant::now();
                // The small model is enough to hear this, so the big one never runs for it.
                if settings::language() == Language::English {
                    let rough = recognizer.draft(&audio)?;
                    if phrases::is_abort(&rough, self.config) {
                        tracing::info!("canceled by the rough words");
                        end(&mut check, Fate::Canceled);
                        draft.throw_away();
                        return Ok(Message::Aborted);
                    }
                    if phrases::strip_mute(&rough) == Some("") {
                        tracing::info!("heard mute early: {rough:?}");
                        // The caller sees this and drops the listener.
                        hud::mute();
                        continue;
                    }
                    if recognizer.is_sound(&audio, &rough)? {
                        tracing::info!("ignored a sound, level {}", compared(level, usual));
                        show(waiting.clone(), false, draft.text(""));
                        continue;
                    }
                }
                let (text, voice) = recognizer.hear(&audio, &draft.voice)?;
                tracing::info!("level {}", compared(level, usual));
                tracing::info!("heard {:?} {text:?}", settings::language());
                if text.is_empty() {
                    show(waiting.clone(), false, draft.text(""));
                    continue;
                }
                draft.keep_voice(&audio);
                let clip = |text| Clip {
                    samples: audio.len(),
                    level: Some(level),
                    text,
                };
                match ending(&text, self.config) {
                    Ending::Abort => {
                        end(&mut check, Fate::Canceled);
                        draft.throw_away();
                        return Ok(Message::Aborted);
                    }
                    Ending::Mute(rest) => {
                        draft.add(clip(rest), MAX_DRAFT_SECONDS);
                        // The caller sees this and drops the listener.
                        hud::mute();
                    }
                    Ending::None => {
                        let heard = draft.text(&text);
                        // Nothing to send yet, and no part of what comes next.
                        let ended = phrases::strip_stop(&heard, config).filter(|_| !reads);
                        if ended.is_some_and(str::is_empty) {
                            *draft = Draft::default();
                            show(waiting.clone(), false, String::new());
                            continue;
                        }
                        is_doubtful = draft.clips.is_empty() && self.segmenter.is_brief();
                        let may_ask = draft.clips.is_empty()
                            || check.as_ref().is_some_and(Check::is_undecided);
                        let note = check.as_ref().and_then(Check::note);
                        draft.note_pause(check.as_ref());
                        end(&mut check, Fate::WentOn);
                        check = start_check(
                            heard.clone(),
                            started_in.as_ref(),
                            quiet_since,
                            may_ask,
                            voice,
                        );
                        if let Some(check) = &mut check {
                            check.earlier = note;
                            let message = *draft.began.get_or_insert(check.pause);
                            check.recording = settings::keeps_recordings().then(|| Recording {
                                message,
                                audio: audio.clone(),
                                text: text.clone(),
                            });
                        }
                        // The click was for less than this.
                        is_clicked = false;
                        draft.add(clip(text), MAX_DRAFT_SECONDS);
                        let ended = phrases::strip_stop(&heard, config).filter(|_| !reads);
                        if let Some(message) = ended.filter(|m| !m.is_empty()) {
                            return Ok(self.finished(message, None, draft));
                        }
                        let status = check.as_ref().map_or(waiting.clone(), Check::status);
                        show(status, false, draft.text(""));
                    }
                }
            } else if is_speaking && !is_hex_dictating && Instant::now() >= next_refresh {
                let started = Instant::now();
                let current = self.segmenter.current().unwrap_or_default();
                let rough = recognizer.draft(current)?;
                show("Listening…".into(), true, draft.text(&rough));
                // Long speech takes longer to redo, so do it less often.
                next_refresh = Instant::now() + REFRESH.max(started.elapsed() * 4);
            } else if let Some(now) = check.as_mut().filter(|_| !is_speaking) {
                let is_read = now.poll();
                // The next click is a new try.
                is_clicked &= now.problem.is_none();
                let is_due = is_clicked || now.is_due() && !is_doubtful;
                if is_read && now.is_request() || now.is_note() && is_due {
                    let started = Instant::now();
                    let outcome = self.carry_out(started_in.as_ref(), now).await;
                    shown.clear();
                    if outcome == Outcome::Message {
                        // Its words are typed instead.
                        now.may_ask = false;
                        if let Some(reading) = &mut now.reading {
                            reading.make_message();
                        }
                        show(waiting.clone(), false, draft.text(""));
                        continue;
                    }
                    self.forget_old_audio(started)?;
                    if let Outcome::NotNoted(why) = outcome {
                        // The words stay, and Send tries again.
                        now.problem = Some(why);
                        is_clicked = false;
                        hud::take_click();
                        continue;
                    }
                    let begun = now.reading.as_ref().and_then(Reading::begun);
                    // What was said after a note may be a request of its own.
                    let may_ask = now.rest.is_some() && begun.is_none();
                    let outcome = match now.rest.take() {
                        Some(rest) => Outcome::Rest(rest),
                        None => outcome,
                    };
                    let rest = left_to_say(&outcome, begun);
                    let is_note = now.is_note();
                    *draft = Draft::default();
                    now.end(Fate::CarriedOut);
                    check = None;
                    is_clicked = false;
                    // Send has nothing left to send.
                    hud::take_click();
                    // What comes next belongs here, such as in the app that was opened.
                    // A message begun before a note still belongs where it began.
                    if !is_note || rest.is_none() {
                        *started_in = ax::focus();
                    }
                    let is_ready = matches!(outcome, Outcome::Rest(_));
                    match outcome {
                        Outcome::Stopped(step) => {
                            tracing::warn!("stopped at {step:?}");
                            show("Couldn't do this:".into(), false, step);
                        }
                        Outcome::Told(status, what) => hud::notice(status, what),
                        _ => show(waiting.clone(), false, String::new()),
                    }
                    if let Some(rest) = rest {
                        let clip = Clip {
                            samples: 0,
                            level: None,
                            text: rest.clone(),
                        };
                        draft.add(clip, MAX_DRAFT_SECONDS);
                        // A begun message waits for the speaker to go on.
                        if is_ready {
                            check = start_check(
                                rest,
                                started_in.as_ref(),
                                Instant::now(),
                                may_ask,
                                None,
                            );
                        }
                        show(BY_REMARK.into(), false, draft.text(""));
                    }
                    continue;
                }
                let check = now;
                if is_read && check.is_only_closing() {
                    // No part of what comes next.
                    *draft = Draft::default();
                    check.end(Fate::Nothing);
                    is_clicked = false;
                    show(waiting.clone(), false, String::new());
                    continue;
                }
                // A noise may start something harmless, but silence alone never sends it.
                if (check.is_due() && !is_doubtful) || (is_clicked && check.is_sendable()) {
                    tracing::info!("sent after a pause of {:?}", check.quiet_since.elapsed());
                    let is_asked = |r: &Reading| r.state == State::Send;
                    check.end(match &check.reading {
                        Some(reading) if is_asked(reading) => Fate::SentByVoice,
                        Some(_) => Fate::SentBySilence,
                        // The LLM failed, and only closing words send it then.
                        None => Fate::SentByVoice,
                    });
                    draft.note_pause(Some(check));
                    return Ok(self.finished(check.said(), check.exact(), draft));
                }
                let status = if is_doubtful && check.reading.is_some() {
                    BY_REMARK.to_owned()
                } else {
                    check.status()
                };
                if !is_clicked && status != shown {
                    let why = if is_doubtful {
                        String::new()
                    } else {
                        check.why()
                    };
                    show_why(status.clone(), false, draft.text(""), why);
                    shown = status;
                }
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// Does what the speaker asked for in `check`. If there is nothing to do it with, the
    /// words are a message.
    async fn carry_out(&self, window: Option<&Focus>, check: &Check) -> Outcome {
        let Some(reading) = &check.reading else {
            return Outcome::Message;
        };
        // Stop drops the work wherever it waits, so nothing is typed or clicked after it.
        let outcome = tokio::select! {
            biased;
            () = stop_click() => {
                tracing::info!("stopped by click");
                return stopped(reading.kind);
            }
            // What was said after a note may need the window that is in front now.
            outcome = self.act(window, &check.heard, reading, &check.targets, check.rest.is_some()) => outcome,
        };
        match outcome {
            Outcome::Opened => Outcome::Done,
            Outcome::Missing => Outcome::Message,
            outcome => outcome,
        }
    }

    /// Does several things in a row, and looks at the window again before each.
    async fn take_steps(&self, window: Option<&Focus>, said: &str) -> Result<Outcome> {
        busy("Planning…", said);
        let app = window.map_or("", Focus::app_name);
        let title = window.map(Focus::title).unwrap_or_default();
        let steps = writer::plan(&self.config.llm, app, &title, said).await?;
        tracing::info!("steps: {steps:?}");
        let count = steps.len();
        // The app to go on in. If the speaker turns to another one, that ends the steps.
        let mut pid = window.map(Focus::pid);
        for (i, step) in steps.into_iter().enumerate() {
            let before = ax::focus().map(|w| w.title());
            let text = match &step {
                Step::Site(address) => address.clone(),
                Step::Do(what) => what.clone(),
            };
            busy(&format!("Step {} of {count}", i + 1), &text);
            if pid.is_some() && ax::focus().map(|w| w.pid()) != pid {
                tracing::warn!("step {}: another app is in front now", i + 1);
                return Ok(Outcome::Stopped(text));
            }
            let result = match step {
                Step::Site(address) => window::open_site(&address).map(|()| Outcome::Opened),
                Step::Do(what) => self.take_step(&what).await,
            };
            match result {
                Ok(Outcome::Done) => {}
                Ok(Outcome::Told(status, what)) => hud::notice(status, what),
                Ok(Outcome::Opened) => pid = None,
                // Something to say in a chat, which waits for "send it".
                Ok(Outcome::Message) if i + 1 == count => {
                    // It is read like anything else that is said, side chat included.
                    return Ok(Outcome::Rest(text));
                }
                Ok(Outcome::Stopped(what)) => return Ok(Outcome::Stopped(what)),
                // It is read again as a note of its own, so that its words stay.
                Ok(Outcome::NotNoted(_)) => return Ok(Outcome::Rest(text)),
                Ok(_) => return Ok(Outcome::Stopped(text)),
                Err(e) => {
                    tracing::warn!("step {}: {e:#}", i + 1);
                    return Ok(Outcome::Stopped(text));
                }
            }
            if i + 1 < count {
                settle(before).await;
                pid = pid.or_else(|| ax::focus().map(|w| w.pid()));
            }
        }
        Ok(Outcome::Done)
    }

    /// A page may still be loading, so this looks again for a while. It never repeats
    /// something that it tried, which may have worked after all.
    async fn take_step(&self, what: &str) -> Result<Outcome> {
        let mut tries = 0;
        let mut pid = None;
        loop {
            tries += 1;
            let window = ax::focus();
            let now = window.as_ref().map(Focus::pid);
            ensure!(pid.is_none() || now == pid, "another app is in front now");
            pid = now;
            // Boxed, because a step is carried out like a request of its own.
            let targets = window.as_ref().map(Focus::targets).unwrap_or_default();
            let scene = scene(window.as_ref(), &targets);
            let reading = writer::read(&self.config.llm, what, &scene, None).await?;
            tracing::info!("{reading:?}");
            // Boxed, because a step is carried out like a request of its own.
            let doing = self.act(window.as_ref(), what, &reading, &targets, true);
            let outcome = Box::pin(doing).await;
            if tries == STEP_TRIES || outcome != Outcome::Missing {
                return Ok(outcome);
            }
            tracing::info!("nothing to do it with yet, looking again");
            tokio::time::sleep(Duration::from_millis(1500)).await;
        }
    }

    /// Does what `said` asks for, according to `reading`, with `targets` in `window`.
    async fn act(
        &self,
        window: Option<&Focus>,
        said: &str,
        reading: &Reading,
        targets: &[Target],
        is_step: bool,
    ) -> Outcome {
        let window = window.filter(|w| w.is_current());
        let what = reading.what.as_deref().unwrap_or_default();
        let what = what.trim().to_lowercase();
        let doing = async {
            match (reading.kind, window) {
                (Kind::Message, _) => Ok(Outcome::Message),
                (Kind::Steps, _) if !is_step => self.take_steps(window, said).await,
                (Kind::Open, _) => {
                    let mut apps = window::installed_apps().into_iter();
                    let Some(app) = apps.find(|a| a.name.to_lowercase() == what) else {
                        return Ok(Outcome::Missing);
                    };
                    ensure!(open(&app), "it didn't open");
                    Ok(Outcome::Opened)
                }
                (Kind::Hello, _) => {
                    // Tokio cleans up after it, so nothing waits for the sound to end.
                    Command::new("/usr/bin/afplay").arg(CHIME).spawn()?;
                    Ok(Outcome::Told("I'm here", "Rino hears you.".into()))
                }
                (Kind::Note, _) => {
                    let note = reading.message(said);
                    if note.is_empty() {
                        return Ok(Outcome::Told("Nothing to note", "Say what to note in the same message. For example: “Make a note that the tests are slow.”".into()));
                    }
                    busy("Noting…", &note);
                    Ok(match notes::add(&note).await {
                        Ok(()) => {
                            // Notes stays in the background, so this tells that it worked.
                            chime::play(Chime::Noted);
                            Outcome::Told("Noted", note)
                        }
                        Err(e) => Outcome::NotNoted(e.to_string()),
                    })
                }
                (Kind::Escape, Some(window)) => {
                    if hud::is_cancelled() {
                        // `carry_out` is about to notice the click and drop this work.
                        std::future::pending::<()>().await;
                    }
                    inject::escape(window)?;
                    tracing::info!("pressed Esc");
                    Ok(Outcome::Told("Pressed Esc", window.app_name().into()))
                }
                (Kind::Language, _) => {
                    let language = match what.as_str() {
                        "english" => Language::English,
                        "hindi" => Language::Hindi,
                        _ => return Ok(Outcome::Told("Not changed yet", "Which language: English or Hindi? For example: “Change the Rino language to Hindi.”".into())),
                    };
                    let name = settings::set_language(language);
                    Ok(Outcome::Told(
                        "Setting changed",
                        format!("Rino now listens for {name}."),
                    ))
                }
                (Kind::Click, Some(window)) => self.click(window, said).await,
                (Kind::Write, Some(window)) => {
                    let place = reading.place.and_then(|n| n.checked_sub(1));
                    let Some(target) = place.and_then(|i| targets.get(i)) else {
                        return Ok(Outcome::Missing);
                    };
                    let (app, title) = (window.app_name(), window.title());
                    busy("Writing…", said);
                    let label = &target.info.ax_label_or_placeholder;
                    let text = writer::write(&self.config.llm, app, &title, label, said).await?;
                    tracing::info!("to write {text:?} in {label:?}, then {what:?}");
                    ensure!(window.is_current(), "another window is in front now");
                    // A terminal has no button to send with.
                    let by_return = what == "return" || ax::runs_commands(&target.info);
                    run::paste(self.config, target, &text, by_return && what != "nothing")?;
                    if what == "send" && !by_return && self.config.press_return {
                        // The button often appears or lights up only now.
                        tokio::time::sleep(Duration::from_millis(400)).await;
                        let ask = format!("Post or send the text just written in “{label}”");
                        // The text is in its box already, so it isn't a message any more.
                        let sent = self.click(window, &ask).await;
                        if !matches!(sent, Ok(Outcome::Done)) {
                            tracing::warn!("written, but not sent: {sent:?}");
                            return Ok(Outcome::Stopped("Written, but not sent".into()));
                        }
                    }
                    Ok(Outcome::Done)
                }
                _ => Ok(Outcome::Missing),
            }
        };
        // It may be done in part, so the words are no message any more.
        doing.await.unwrap_or_else(|e: anyhow::Error| {
            tracing::warn!("not done: {e:#}");
            Outcome::Stopped(said.to_owned())
        })
    }

    /// Clicks what does `said` in `window`.
    async fn click(&self, window: &Focus, said: &str) -> Result<Outcome> {
        busy("Looking at the window…", said);
        let mut controls = window.controls();
        tracing::info!("{} controls", controls.len());
        let names: Vec<String> = controls.iter().map(|(name, _)| name.clone()).collect();
        let place = Chooser::new(self.config)
            .click(said, window.app_name(), &names)
            .await?;
        let Some(place) = place else {
            return Ok(Outcome::Missing);
        };
        let (name, control) = controls.swap_remove(place);
        // The window may have changed in the meantime.
        ensure!(window.is_current(), "another window is in front now");
        let is_pressed = control.press();
        tracing::info!("clicked {name:?}: {is_pressed}");
        ensure!(is_pressed, "the click may not have worked");
        Ok(Outcome::Done)
    }

    /// Sends `text`, the beginning of `draft`.
    fn finished(&self, text: &str, exact: Option<Exact>, draft: &mut Draft) -> Message {
        draft.truncate(text.len());
        Message::Finished {
            wake: Wake {
                exact,
                ..self.finish(text)
            },
            draft: Some(std::mem::take(draft)),
        }
    }

    fn finish(&self, said: &str) -> Wake {
        let text = format!("{said} {}", self.config.stop_phrase);
        phrases::match_start(&text, self.config).unwrap_or(Wake {
            alias: None,
            rest: text,
            exact: None,
        })
    }

    /// Waits for the start phrase at the beginning of an utterance.
    pub async fn wait_for_start(&mut self) -> Result<Wake> {
        let mut checked = false;
        loop {
            if let Some(utterance) = self.poll()? {
                checked = false;
                let text = self.hex.transcribe(&utterance.audio).await?;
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
    fn keeps_what_was_begun_before_a_request() {
        let rest = Outcome::Rest("Check the logs.".into());
        let begun = Some("The header is too big.");
        let both = "The header is too big. Check the logs.";
        assert_eq!(left_to_say(&rest, begun).as_deref(), Some(both));
        assert_eq!(left_to_say(&rest, None).as_deref(), Some("Check the logs."));
        assert_eq!(left_to_say(&Outcome::Done, begun).as_deref(), begun);
        assert_eq!(left_to_say(&Outcome::Done, None), None);
    }

    #[test]
    fn a_stopped_note_is_not_lost() {
        assert!(matches!(stopped(Kind::Note), Outcome::NotNoted(_)));
        assert_eq!(stopped(Kind::Open), Outcome::Done);
    }

    #[test]
    fn long_talk_keeps_only_the_newest() {
        let mut draft = Draft::default();
        for n in [1.0, 2.0, 3.0] {
            let clip = Clip {
                samples: 4 * RATE,
                level: None,
                text: format!("part {n}"),
            };
            draft.add(clip, 10);
        }
        assert_eq!(draft.text("and now"), "part 2 part 3 and now");
        assert_eq!(draft.text(""), "part 2 part 3");
        let noise = Clip {
            samples: 60 * RATE,
            level: None,
            text: String::new(),
        };
        draft.add(noise, 10);
        assert_eq!(draft.text(""), "part 2 part 3");
        draft.truncate("part 2 pa".len());
        assert_eq!(draft.text(""), "part 2 pa");
        draft.truncate("part 2".len());
        assert_eq!(draft.text(""), "part 2");
    }
}

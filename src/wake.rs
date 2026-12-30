//! Listens through the microphone for the start phrase and short commands.

use crate::{
    audio::{Mic, RATE},
    config::Config,
    hex::Hex,
    macos::hud::{self, Click, View},
    phrases::{self, Wake},
    tiny::Tiny,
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

/// TinyASR is rough: it writes "you're done" for "yeah done". A loose match is
/// enough to ask Hex, which then has to match properly.
const LOOSE_MATCH: f64 = 0.5;
/// TinyASR often finds no words at all in clips shorter than this.
const SHORT_CLIP: usize = RATE * 2;

/// What has been said since the last long silence, kept only in memory.
#[derive(Default)]
struct Draft {
    clips: Vec<Clip>,
}

struct Clip {
    audio: Vec<f32>,
    /// TinyASR's version, for the panel.
    rough: String,
}

impl Draft {
    /// Someone may talk all day without the stop phrase, so only the newest
    /// `max_seconds` are kept.
    fn add(&mut self, clip: Clip, max_seconds: u64) {
        self.clips.push(clip);
        let mut total: usize = self.clips.iter().map(|c| c.audio.len()).sum();
        while total > max_seconds as usize * RATE && self.clips.len() > 1 {
            total -= self.clips.remove(0).audio.len();
        }
    }

    /// All that was said so far, followed by what is being said now.
    fn text(&self, current: &str) -> String {
        let said = self.clips.iter().map(|c| c.rough.as_str());
        let parts: Vec<_> = said.chain([current]).filter(|t| !t.is_empty()).collect();
        parts.join(" ")
    }
}

fn audio_of(clips: &[Clip]) -> Vec<f32> {
    clips.iter().flat_map(|c| &c.audio).copied().collect()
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
        ..View::default()
    });
}

fn ends_with(text: &str, phrase: &str, threshold: f64) -> bool {
    phrases::strip_suffix(text, phrase, threshold).is_some()
}

/// Whether a rough transcript might end with the stop or abort phrase.
fn may_be_finished(text: &str, config: &Config) -> bool {
    ends_with(text, &config.stop_phrase, LOOSE_MATCH)
        || ends_with(text, &config.abort_phrase, LOOSE_MATCH)
}

#[derive(Debug, PartialEq)]
pub enum Message {
    /// Everything said, with the stop phrase still on the end.
    Finished(Wake),
    Aborted,
}

/// Holds the microphone open for as long as it exists.
pub struct Listener<'a> {
    config: &'a Config,
    hex: &'a Hex,
    vad: &'a mut Silero,
    segmenter: Segmenter,
    mic: Mic,
    audio: Vec<f32>,
}

impl<'a> Listener<'a> {
    pub fn open(config: &'a Config, hex: &'a Hex, vad: &'a mut Silero) -> Result<Self> {
        Ok(Self {
            config,
            hex,
            vad,
            segmenter: Segmenter::new(&config.vad),
            mic: Mic::open()?,
            audio: Vec::new(),
        })
    }

    /// Handles the audio that has arrived. Returns an utterance if one ended.
    fn poll(&mut self) -> Result<Option<Vec<f32>>> {
        self.audio.extend(self.mic.read()?);
        while self.audio.len() >= FRAME {
            let frame: Vec<f32> = self.audio.drain(..FRAME).collect();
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

    /// The next thing said, as text.
    pub async fn hear(&mut self) -> Result<String> {
        loop {
            if let Some(utterance) = self.poll()? {
                return self.hex.transcribe(&utterance).await;
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// Like `hear`, but gives up if nothing has been said in time.
    pub async fn hear_within(&mut self, time: Duration) -> Result<Option<String>> {
        let deadline = tokio::time::Instant::now() + time;
        while tokio::time::Instant::now() < deadline {
            if let Some(utterance) = self.poll()? {
                return self.hex.transcribe(&utterance).await.map(Some);
            }
            tokio::time::sleep(POLL).await;
        }
        Ok(None)
    }

    /// Waits for the stop phrase and returns all that was said before it,
    /// showing it on screen meanwhile.
    pub async fn wait_for_message(&mut self, tiny: &Tiny) -> Result<Message> {
        let gap = Duration::from_secs(self.config.message_gap_seconds);
        let waiting = format!("Say “{}” to send", self.config.stop_phrase);
        let mut draft = Draft::default();
        let mut last_speech = Instant::now();
        let mut next_refresh = Instant::now();
        let mut was_speaking = false;
        // Speech that Hex is recording by itself must not be sent twice.
        let mut is_hex_dictating = false;
        hud::take_click();
        loop {
            let utterance = self.poll()?;
            if hud::take_click() == Some(Click::Cancel) {
                draft = Draft::default();
                self.segmenter.ignore_current();
                hud::idle();
                tracing::info!("cleared");
                continue;
            }
            let is_speaking = self.is_hearing_speech();
            if is_speaking && !was_speaking {
                is_hex_dictating = self.hex.is_dictating().await?;
                next_refresh = Instant::now() + REFRESH;
            }
            was_speaking = is_speaking;
            if let Some(audio) = utterance {
                last_speech = Instant::now();
                if is_hex_dictating || self.hex.is_dictating().await? {
                    draft = Draft::default();
                    hud::idle();
                    continue;
                }
                let rough = tiny.transcribe(&audio)?;
                let may_be_finished = may_be_finished(&rough, self.config)
                    || (rough.is_empty() && audio.len() < SHORT_CLIP);
                draft.add(Clip { audio, rough }, self.config.max_capture_seconds);
                if may_be_finished {
                    show("Finishing…".into(), false, draft.text(""));
                    if let Some(message) = self.confirm(&draft).await? {
                        return Ok(message);
                    }
                }
                show(waiting.clone(), false, draft.text(""));
            } else if is_speaking && !is_hex_dictating && Instant::now() >= next_refresh {
                let started = Instant::now();
                let current = self.segmenter.current().unwrap_or_default();
                let rough = tiny.transcribe(current)?;
                show("Listening…".into(), true, draft.text(&rough));
                // Long speech takes longer to redo, so do it less often.
                next_refresh = Instant::now() + REFRESH.max(started.elapsed() * 4);
            } else if !is_speaking && !draft.clips.is_empty() && last_speech.elapsed() > gap {
                draft = Draft::default();
                hud::idle();
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// Has Hex transcribe the draft. `None` when it isn't finished after all.
    async fn confirm(&self, draft: &Draft) -> Result<Option<Message>> {
        let config = self.config;
        let is_stop = |text: &str| phrases::strip_stop(text, config).is_some();
        let is_abort = |text: &str| ends_with(text, &config.abort_phrase, config.match_threshold);
        let ends = |text: &str| is_stop(text) || is_abort(text);
        let Some((last, earlier)) = draft.clips.split_last() else {
            return Ok(None);
        };
        let ending = self.hex.transcribe(&last.audio).await?;
        // Don't redo a long message for every cough.
        if !ends(&ending) && (earlier.is_empty() || last.rough.is_empty()) {
            return Ok(None);
        }
        let mut text = ending;
        if !earlier.is_empty() {
            // Hex does better with the whole message than with its pieces,
            // unless it then loses the ending.
            let whole = self.hex.transcribe(&audio_of(&draft.clips)).await?;
            text = if ends(&whole) || !ends(&text) {
                whole
            } else {
                format!("{} {text}", self.hex.transcribe(&audio_of(earlier)).await?)
            };
        }
        if is_abort(&text) {
            return Ok(Some(Message::Aborted));
        }
        Ok(is_stop(&text).then(|| {
            Message::Finished(phrases::match_start(&text, config).unwrap_or(Wake {
                alias: None,
                rest: text,
            }))
        }))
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
                audio: vec![n; 4 * RATE],
                rough: format!("part {n}"),
            };
            draft.add(clip, 10);
        }
        let audio = audio_of(&draft.clips);
        assert_eq!((audio.len(), audio[0]), (8 * RATE, 2.0));
        assert_eq!(draft.text("and now"), "part 2 part 3 and now");
        assert_eq!(draft.text(""), "part 2 part 3");
    }

    #[test]
    fn rough_transcripts_are_matched_loosely() {
        let config = Config::parse("").unwrap();
        for text in [
            "Yeah, done.",
            "Fix the login bug, you're done.",
            "Fix the login box, ya done.",
            "Delete it. Cancel prompt.",
        ] {
            assert!(may_be_finished(text, &config), "{text}");
        }
        for text in ["", "Should we get lunch now?", "Please check the parser."] {
            assert!(!may_be_finished(text, &config), "{text}");
        }
    }
}

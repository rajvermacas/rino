//! Listens through the microphone for the start phrase and short commands.

use crate::{
    audio::{Mic, RATE},
    config::Config,
    hex::Hex,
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

/// TinyASR writes "here it's done" for "yeah it's done", so a loose match is
/// enough to ask Hex, which then has to match properly.
const LOOSE_MATCH: f64 = 0.6;

/// What has been said since the last long silence, kept only in memory.
#[derive(Default)]
struct Draft {
    clips: Vec<Vec<f32>>,
}

impl Draft {
    /// Someone may talk all day without the stop phrase, so only the newest
    /// `max_seconds` are kept.
    fn add(&mut self, clip: Vec<f32>, max_seconds: u64) {
        self.clips.push(clip);
        let mut total: usize = self.clips.iter().map(Vec::len).sum();
        while total > max_seconds as usize * RATE && self.clips.len() > 1 {
            total -= self.clips.remove(0).len();
        }
    }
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

    /// Waits for the stop phrase and returns all that was said before it.
    pub async fn wait_for_message(&mut self, tiny: &Tiny) -> Result<Message> {
        let gap = Duration::from_secs(self.config.message_gap_seconds);
        let mut draft = Draft::default();
        let mut last_speech = Instant::now();
        let mut was_speaking = false;
        // Speech that Hex is recording by itself must not be sent twice.
        let mut is_hex_dictating = false;
        loop {
            let utterance = self.poll()?;
            let is_speaking = self.is_hearing_speech();
            if is_speaking && !was_speaking {
                if last_speech.elapsed() > gap {
                    draft = Draft::default();
                }
                is_hex_dictating = self.hex.is_dictating().await?;
            }
            was_speaking = is_speaking;
            if let Some(clip) = utterance {
                last_speech = Instant::now();
                if is_hex_dictating || self.hex.is_dictating().await? {
                    draft = Draft::default();
                    continue;
                }
                let rough = tiny.transcribe(&clip)?;
                draft.add(clip, self.config.max_capture_seconds);
                if may_be_finished(&rough, self.config)
                    && let Some(message) = self.confirm(&draft).await?
                {
                    return Ok(message);
                }
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// Has Hex transcribe the draft. `None` when it isn't finished after all.
    async fn confirm(&self, draft: &Draft) -> Result<Option<Message>> {
        let config = self.config;
        let is_stop = |text: &str| ends_with(text, &config.stop_phrase, config.match_threshold);
        let is_abort = |text: &str| ends_with(text, &config.abort_phrase, config.match_threshold);
        let mut text = self.hex.transcribe(&draft.clips.concat()).await?;
        if !is_stop(&text)
            && !is_abort(&text)
            && let Some((last, earlier)) = draft.clips.split_last()
            && !earlier.is_empty()
        {
            // Hex hears a short phrase better when it stands alone.
            let last = self.hex.transcribe(last).await?;
            if is_stop(&last) || is_abort(&last) {
                text = format!("{} {last}", self.hex.transcribe(&earlier.concat()).await?);
            }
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
            draft.add(vec![n; 4 * RATE], 10);
        }
        let firsts: Vec<_> = draft.clips.iter().map(|clip| clip[0]).collect();
        assert_eq!(firsts, [2.0, 3.0]);
    }

    #[test]
    fn rough_transcripts_are_matched_loosely() {
        let config = Config::parse("").unwrap();
        for text in [
            "Yeah, it's done.",
            "Fix the login bug, here it's done.",
            "Fix the login bug, yellow it's done.",
            "Fix the loved in bug. You know it's done.",
            "Delete it. Cancel prompt.",
        ] {
            assert!(may_be_finished(text, &config), "{text}");
        }
        for text in ["", "Should we get lunch now?", "Please check the parser."] {
            assert!(!may_be_finished(text, &config), "{text}");
        }
    }
}

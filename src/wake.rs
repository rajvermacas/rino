//! Listens through the microphone for the start phrase and short commands.

use crate::{
    audio::{Mic, RATE},
    config::Config,
    hex::Hex,
    phrases::{self, Wake},
    vad::{FRAME, Segmenter, Silero},
};
use anyhow::Result;
use std::time::{Duration, Instant};

/// Speech this long is checked before it ends. Without the start phrase the
/// rest is never transcribed.
const EARLY_CHECK: usize = RATE * 2;
const POLL: Duration = Duration::from_millis(30);

/// What has been said since the last long silence, kept only in memory.
#[derive(Default)]
struct Draft {
    parts: Vec<(Vec<f32>, String)>,
}

#[derive(Debug, PartialEq)]
enum Said {
    More,
    Finished,
    Aborted,
}

impl Draft {
    fn add(&mut self, audio: Vec<f32>, text: String, config: &Config) -> Said {
        let ends_with =
            |phrase| phrases::strip_suffix(&text, phrase, config.match_threshold).is_some();
        let said = if ends_with(&config.stop_phrase) {
            Said::Finished
        } else if ends_with(&config.abort_phrase) {
            Said::Aborted
        } else {
            Said::More
        };
        self.parts.push((audio, text));
        // Someone may talk all day without the stop phrase: keep the newest.
        let limit = config.max_capture_seconds as usize * RATE;
        let mut total: usize = self.parts.iter().map(|(audio, _)| audio.len()).sum();
        while total > limit && self.parts.len() > 1 {
            total -= self.parts.remove(0).0.len();
        }
        said
    }

    fn audio(&self) -> Vec<f32> {
        self.parts
            .iter()
            .flat_map(|(audio, _)| audio)
            .copied()
            .collect()
    }

    fn text(&self) -> String {
        let texts: Vec<_> = self.parts.iter().map(|(_, text)| text.trim()).collect();
        texts.join(" ")
    }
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

    /// Waits for the stop phrase and returns all that was said before it, with
    /// the phrase still on the end. `None` when the abort phrase dropped it.
    pub async fn wait_for_message(&mut self) -> Result<Option<Wake>> {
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
            if let Some(audio) = utterance {
                last_speech = Instant::now();
                if is_hex_dictating || self.hex.is_dictating().await? {
                    draft = Draft::default();
                    continue;
                }
                let text = self.hex.transcribe(&audio).await?;
                match draft.add(audio, text, self.config) {
                    Said::More => {}
                    Said::Aborted => return Ok(None),
                    Said::Finished => return self.finish(&draft).await.map(Some),
                }
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// Hex does better with the whole message than with its pieces, unless it
    /// then loses the stop phrase.
    async fn finish(&self, draft: &Draft) -> Result<Wake> {
        let whole = self.hex.transcribe(&draft.audio()).await?;
        let stop = &self.config.stop_phrase;
        let has_stop = phrases::strip_suffix(&whole, stop, self.config.match_threshold).is_some();
        let text = if has_stop { whole } else { draft.text() };
        Ok(phrases::match_start(&text, self.config).unwrap_or(Wake {
            alias: None,
            rest: text,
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

    fn draft(texts: &[&str], seconds: usize) -> (Draft, Vec<Said>) {
        let config = Config::parse("max_capture_seconds = 10").unwrap();
        let mut draft = Draft::default();
        let said = texts
            .iter()
            .map(|t| draft.add(vec![0.0; seconds * RATE], (*t).into(), &config))
            .collect();
        (draft, said)
    }

    #[test]
    fn only_the_stop_phrase_finishes_a_message() {
        let (draft, said) = draft(&["Fix the bug.", "It's done now.", "Yeah, it's done."], 1);
        assert_eq!(said, [Said::More, Said::More, Said::Finished]);
        assert_eq!(draft.text(), "Fix the bug. It's done now. Yeah, it's done.");
        assert_eq!(draft.audio().len(), 3 * RATE);
    }

    #[test]
    fn abort_phrase_ends_a_draft() {
        let (_, said) = draft(&["Fix the bug.", "No wait, cancel prompt."], 1);
        assert_eq!(said, [Said::More, Said::Aborted]);
    }

    #[test]
    fn long_talk_keeps_only_the_newest() {
        let (draft, _) = draft(&["one", "two", "three"], 4);
        assert_eq!(draft.text(), "two three");
    }
}

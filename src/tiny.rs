//! TinyASR, small speech models inside Rino. They write down everything that is
//! said, in English or Hindi, without Hex.

use crate::{audio::RATE, config::Config, macos::settings, romanize::romanize};
use anyhow::{Result, anyhow};
use tinyasr::{DEFAULT_BEAM, Files, Models, Transcription, lid};

/// The language is hard to tell from less audio than this.
const ENOUGH_TO_TELL: usize = RATE * 3 / 2;
/// Audio shorter than this may be a single word, pauses included.
const SHORT: usize = RATE * 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    English,
    Hindi,
}

/// What the speaker chose in the settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Languages {
    #[default]
    Both,
    Only(Language),
}

pub struct Tiny {
    english: Models,
    hindi: Models,
    languages: lid::Model,
    expected: Vec<String>,
}

fn load(asr: &[u8]) -> Result<Models> {
    let vad = include_bytes!("../assets/silero_vad.onnx");
    Models::load(Files { asr, vad }).map_err(|e| anyhow!("loading TinyASR: {e}"))
}

impl Tiny {
    /// `None` when a start phrase is required: Hex does the listening then.
    pub fn for_config(config: &Config) -> Result<Option<Self>> {
        if config.require_start_phrase {
            return Ok(None);
        }
        let expected = vec![config.stop_phrase.clone(), config.abort_phrase.clone()];
        Self::new(expected).map(Some)
    }

    /// `expected` holds the phrases to favour when the audio is unclear.
    pub fn new(expected: Vec<String>) -> Result<Self> {
        Ok(Self {
            english: load(include_bytes!("../assets/tinyasr-en.tzf"))?,
            hindi: load(include_bytes!("../assets/tinyasr-hi.tzf"))?,
            languages: lid::Model::from_bytes(include_bytes!("../assets/tinylid.bin"))
                .map_err(|e| anyhow!("loading the language detector: {e}"))?,
            expected,
        })
    }

    /// The language of 16 kHz mono audio, unless the settings name the only one. Short
    /// audio is taken to be in the language spoken just before it.
    pub fn language(&self, samples: &[f32], before: Option<Language>) -> Language {
        if let Languages::Only(language) = settings::languages() {
            return language;
        }
        if let Some(before) = before
            && samples.len() < ENOUGH_TO_TELL
        {
            return before;
        }
        match self.languages.detect(samples, &["en", "hi"]) {
            Some((language, _)) if language == "hi" => Language::Hindi,
            _ => Language::English,
        }
    }

    /// Transcribes 16 kHz mono audio. Hindi comes out in English letters.
    ///
    /// The models, above all the English one, often find nothing in a single word.
    /// Then they get another try, with silence around it and in the other language.
    pub fn transcribe(&self, samples: &[f32], language: Language) -> Result<String> {
        let text = self.transcribe_once(samples, language)?;
        if !text.is_empty() || samples.len() >= SHORT {
            return Ok(text);
        }
        let silence = [0.0; RATE / 2];
        // Louder too, because a quiet word is easily missed.
        let peak = samples.iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
        let gain = (0.3 / peak.max(0.001)).max(1.0);
        let louder: Vec<f32> = samples.iter().map(|s| s * gain).collect();
        let text = self.transcribe_once(&[&silence, &louder[..], &silence].concat(), language)?;
        if !text.is_empty() || settings::languages() != Languages::Both {
            return Ok(text);
        }
        let other = match language {
            Language::Hindi => Language::English,
            Language::English => Language::Hindi,
        };
        self.transcribe_once(samples, other)
    }

    /// The answer to a question with numbered choices.
    pub fn transcribe_answer(&self, samples: &[f32]) -> Result<String> {
        let numbers = [
            "one",
            "two",
            "three",
            "four",
            "five",
            "number one",
            "number two",
            "cancel",
        ];
        // A lone "two" may only be recognised with some silence around it.
        for pause in [0, RATE / 2, RATE / 5] {
            let silence = vec![0.0; pause];
            let padded = [&silence, samples, &silence].concat();
            let text = self.transcribe_expecting(&numbers, &padded, Language::English)?;
            if !text.is_empty() {
                return Ok(text);
            }
        }
        Ok(String::new())
    }

    /// Like `transcribe`, but with a single try, for speech that isn't over.
    pub fn transcribe_once(&self, samples: &[f32], language: Language) -> Result<String> {
        let expected: Vec<&str> = self.expected.iter().map(String::as_str).collect();
        self.transcribe_expecting(&expected, samples, language)
    }

    fn transcribe_expecting(
        &self,
        expected: &[&str],
        samples: &[f32],
        language: Language,
    ) -> Result<String> {
        let (models, code) = match language {
            Language::English => (&self.english, "en"),
            Language::Hindi => (&self.hindi, "hi"),
        };
        let mut run =
            Transcription::new(models, code, DEFAULT_BEAM).map_err(|e| anyhow!("TinyASR: {e}"))?;
        run.set_context_phrases(expected, 0.0);
        run.push(samples);
        run.finish();
        let mut text = String::new();
        for word in run.flatten() {
            if !word.join && !text.is_empty() {
                text.push(' ');
            }
            text += &word.text;
        }
        Ok(romanize(&text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_has_no_words() {
        let tiny = Tiny::new(vec!["yeah done".into()]).unwrap();
        assert_eq!(tiny.transcribe_answer(&[0.0; 16_000]).unwrap(), "");
        for language in [Language::English, Language::Hindi] {
            assert_eq!(tiny.transcribe(&[0.0; 16_000], language).unwrap(), "");
        }
        assert_eq!(
            tiny.language(&[0.0; 100], Some(Language::Hindi)),
            Language::Hindi
        );
    }
}

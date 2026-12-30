//! TinyASR, small speech models inside Rino. They write down everything that is
//! said, in English or Hindi, without Hex.

use crate::{config::Config, romanize::romanize};
use anyhow::{Result, anyhow};
use tinyasr::{DEFAULT_BEAM, Files, Models, Transcription, lid};

/// The language is hard to tell from less audio than this.
const ENOUGH_TO_TELL: usize = crate::audio::RATE * 3 / 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    English,
    Hindi,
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

    /// The language of 16 kHz mono audio. Short audio is taken to be in the
    /// language spoken just before it.
    pub fn language(&self, samples: &[f32], before: Option<Language>) -> Language {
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

    /// Transcribes a short English command. The English model often finds no
    /// words in a single one like "cancel"; the Hindi model does.
    pub fn transcribe_command(&self, samples: &[f32]) -> Result<String> {
        let text = self.transcribe(samples, Language::English)?;
        if text.is_empty() {
            return self.transcribe(samples, Language::Hindi);
        }
        Ok(text)
    }

    /// Transcribes 16 kHz mono audio. Hindi comes out in English letters.
    pub fn transcribe(&self, samples: &[f32], language: Language) -> Result<String> {
        let (models, code) = match language {
            Language::English => (&self.english, "en"),
            Language::Hindi => (&self.hindi, "hi"),
        };
        let mut run =
            Transcription::new(models, code, DEFAULT_BEAM).map_err(|e| anyhow!("TinyASR: {e}"))?;
        let expected: Vec<&str> = self.expected.iter().map(String::as_str).collect();
        run.set_context_phrases(&expected, 0.0);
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
        for language in [Language::English, Language::Hindi] {
            assert_eq!(tiny.transcribe(&[0.0; 16_000], language).unwrap(), "");
        }
        assert_eq!(
            tiny.language(&[0.0; 100], Some(Language::Hindi)),
            Language::Hindi
        );
    }
}

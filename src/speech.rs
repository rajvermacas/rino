//! Writes down everything that is said, without Hex: English with Moonshine, Hindi with
//! TinyASR. Only the model of the chosen language is in memory.

use crate::{audio::RATE, config::Config, macos::settings, moonshine::Moonshine, romanize};
use anyhow::{Result, anyhow};
use std::sync::{Mutex, PoisonError};
use tinyasr::{DEFAULT_BEAM, Files, Models, Transcription};

/// Audio shorter than this may be a single word, pauses included.
const SHORT: usize = RATE * 2;

/// What the speaker chose in the settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    English,
    Hindi,
}

enum Model {
    English(Box<Moonshine>),
    Hindi(Box<Models>),
}

impl Model {
    fn new(language: Language) -> Result<Self> {
        Ok(match language {
            Language::English => Self::English(Box::new(Moonshine::new()?)),
            Language::Hindi => {
                let asr = include_bytes!("../assets/tinyasr-hi.tzf");
                let vad = include_bytes!("../assets/silero_vad.onnx");
                let models = Models::load(Files { asr, vad });
                Self::Hindi(Box::new(
                    models.map_err(|e| anyhow!("loading TinyASR: {e}"))?,
                ))
            }
        })
    }

    fn language(&self) -> Language {
        match self {
            Self::English(_) => Language::English,
            Self::Hindi(_) => Language::Hindi,
        }
    }
}

pub struct Recognizer {
    model: Mutex<Model>,
    /// The phrases to favour when Hindi audio is unclear.
    expected: Vec<String>,
}

impl Recognizer {
    /// `None` when a start phrase is required: Hex does the listening then.
    pub fn for_config(config: &Config) -> Result<Option<Self>> {
        if config.require_start_phrase {
            return Ok(None);
        }
        let expected = vec![config.stop_phrase.clone(), config.abort_phrase.clone()];
        Self::new(expected).map(Some)
    }

    pub fn new(expected: Vec<String>) -> Result<Self> {
        let model = Mutex::new(Model::new(settings::language())?);
        Ok(Self { model, expected })
    }

    /// The words so far in 16 kHz mono audio that still goes on.
    pub fn draft(&self, samples: &[f32]) -> Result<String> {
        self.write(samples, false)
    }

    /// Transcribes 16 kHz mono audio. Hindi comes out in English letters.
    ///
    /// The models often find nothing in a single word. Then they get another try, with
    /// silence around it, and louder too, because a quiet word is easily missed.
    pub fn transcribe(&self, samples: &[f32]) -> Result<String> {
        let text = self.write(samples, true)?;
        if !text.is_empty() || samples.len() >= SHORT {
            return Ok(text);
        }
        let silence = [0.0; RATE / 2];
        let peak = samples.iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
        let gain = (0.3 / peak.max(0.001)).max(1.0);
        let louder: Vec<f32> = samples.iter().map(|s| s * gain).collect();
        self.write(&[&silence, &louder[..], &silence].concat(), true)
    }

    fn write(&self, samples: &[f32], is_over: bool) -> Result<String> {
        let mut model = self.model.lock().unwrap_or_else(PoisonError::into_inner);
        let language = settings::language();
        if model.language() != language {
            *model = Model::new(language)?;
            tracing::info!("listening for {language:?} now");
        }
        self.write_with(&mut model, samples, is_over)
    }

    fn write_with(&self, model: &mut Model, samples: &[f32], is_over: bool) -> Result<String> {
        match model {
            Model::English(moonshine) => moonshine.transcribe(samples, is_over),
            Model::Hindi(models) => self.write_hindi(models, samples),
        }
    }

    fn write_hindi(&self, models: &Models, samples: &[f32]) -> Result<String> {
        let mut run =
            Transcription::new(models, "hi", DEFAULT_BEAM).map_err(|e| anyhow!("TinyASR: {e}"))?;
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
        Ok(romanize::romanize(&text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_has_no_words() {
        for language in [Language::English, Language::Hindi] {
            let recognizer = Recognizer {
                model: Mutex::new(Model::new(language).unwrap()),
                expected: vec!["yeah done".into()],
            };
            let mut model = recognizer.model.lock().unwrap();
            for is_over in [false, true] {
                let text = recognizer.write_with(&mut model, &[0.0; RATE], is_over);
                assert_eq!(text.unwrap(), "", "{language:?}");
            }
        }
    }

    #[test]
    fn runs_next_to_the_speech_detector() {
        let detector = crate::vad::Silero::new();
        let model = Model::new(Language::English);
        assert!(detector.is_ok() && model.is_ok());
    }
}

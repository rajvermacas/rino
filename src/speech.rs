//! Writes down everything that is said, without Hex. TinyASR, which is small, writes the
//! words while somebody speaks. English that is over is written by Cohere, which is big but
//! makes fewer mistakes. Only the models of the chosen language are in memory.

use crate::{
    audio::RATE,
    cohere::OnDemand,
    config::Config,
    finish::{self, Finish},
    macos::settings,
    phrases, romanize,
    sounds::{Example, Print, Sounds, Told},
    turn::Turn,
};
use anyhow::{Result, anyhow};
use std::sync::{Mutex, MutexGuard, PoisonError};
use tinyasr::{DEFAULT_BEAM, Files, Models, Transcription};

/// Audio shorter than this may be a single word, pauses included.
const SHORT: usize = RATE * 2;

/// What the speaker chose in the settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    English,
    Hindi,
}

/// Anything longer is more than a sound.
const LONGEST_SOUND: usize = RATE * 4;
/// Speech that may be just "mute", with the silence around it.
const LONGEST_MUTE: usize = RATE * 5 / 2;

/// TinyASR for one language.
struct Tiny {
    language: Language,
    models: Models,
}

impl Tiny {
    fn new(language: Language) -> Result<Self> {
        let asr: &[u8] = match language {
            Language::English => include_bytes!("../assets/tinyasr-en.tzf"),
            Language::Hindi => include_bytes!("../assets/tinyasr-hi.tzf"),
        };
        let vad = include_bytes!("../assets/silero_vad.onnx");
        let models = Models::load(Files { asr, vad });
        let models = models.map_err(|e| anyhow!("loading TinyASR: {e}"))?;
        Ok(Self { language, models })
    }

    /// The words in 16 kHz mono audio, above all the `expected` phrases when it is unclear.
    fn write(&self, samples: &[f32], expected: &[String]) -> Result<String> {
        let code = match self.language {
            Language::English => "en",
            Language::Hindi => "hi",
        };
        let mut run = Transcription::new(&self.models, code, DEFAULT_BEAM)
            .map_err(|e| anyhow!("TinyASR: {e}"))?;
        let expected: Vec<&str> = expected.iter().map(String::as_str).collect();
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
        Ok(match self.language {
            Language::English => text,
            Language::Hindi => romanize::romanize(&text),
        })
    }
}

/// How finished the speaker sounds at the end, from 0 to 1.
#[derive(Clone, Copy, Debug)]
pub struct Voice {
    pub score: f32,
    /// Whether that is low for them.
    pub is_unfinished: bool,
}

pub struct Recognizer {
    tiny: Mutex<Tiny>,
    cohere: OnDemand,
    /// The speaker's sounds that are no words.
    sounds: Mutex<Sounds>,
    /// How they sound when they have finished, if Rino has learned that.
    finish: Option<(Finish, Turn)>,
    /// The phrases that TinyASR favours when audio is unclear.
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
        Ok(Self {
            tiny: Mutex::new(Tiny::new(settings::language())?),
            cohere: OnDemand::default(),
            sounds: Mutex::new(Sounds::load()),
            finish: match Finish::load() {
                Some(finish) => Some((finish, Turn::new()?)),
                None => None,
            },
            expected,
        })
    }

    /// The words so far in 16 kHz mono audio that still goes on.
    pub fn draft(&self, samples: &[f32]) -> Result<String> {
        let tiny = self.tiny()?;
        if tiny.language == Language::English {
            // It is needed as soon as the speaker pauses.
            self.cohere.prepare();
        }
        // Its soft end is easily missed. In a longer sentence, this would put in a "mute"
        // that nobody said.
        let mut expected = self.expected.clone();
        if tiny.language == Language::English && samples.len() < LONGEST_MUTE {
            expected.push("mute".into());
        }
        tiny.write(samples, &expected)
    }

    /// Whether this is only the wish to be unmuted. The big model never runs for it, and
    /// nobody learns what else was said.
    pub fn is_unmute(&self, samples: &[f32]) -> Result<bool> {
        let text = self.tiny()?.write(samples, &["unmute".to_owned()])?;
        Ok(phrases::is_unmute(&text))
    }

    /// Whether this is one of the speaker's sounds without words, such as a cough. `rough`
    /// is what `draft` made of it: with words in it, it is none.
    pub fn is_sound(&self, samples: &[f32], rough: &str) -> Result<bool> {
        let is_possible = rough.is_empty() && samples.len() < LONGEST_SOUND;
        Ok(is_possible && self.sounds().is_ready() && {
            let print = self.print(samples)?;
            self.sounds().has(&print)
        })
    }

    pub fn print(&self, samples: &[f32]) -> Result<Print> {
        self.cohere.print(samples)
    }

    /// Learns the speaker's sounds and words. Returns how well it tells them apart.
    pub fn learn(&self, examples: Vec<Example>) -> Result<Told> {
        let mut sounds = self.sounds();
        sounds.learn(examples)?;
        Ok(sounds.check())
    }

    fn sounds(&self) -> MutexGuard<'_, Sounds> {
        self.sounds.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Transcribes 16 kHz mono audio. Hindi comes out in English letters.
    ///
    /// The models often find nothing in a single word. Then they get another try, with
    /// silence around it, and louder too, because a quiet word is easily missed.
    pub fn transcribe(&self, samples: &[f32]) -> Result<String> {
        Ok(self.hear(samples, &[])?.0)
    }

    /// The words, and how finished the speaker sounds if Rino can tell. `before` is what they
    /// said earlier in the same message.
    pub fn hear(&self, samples: &[f32], before: &[f32]) -> Result<(String, Option<Voice>)> {
        let (text, voice) = self.write(samples, before)?;
        if !text.is_empty() || samples.len() >= SHORT {
            return Ok((text, voice));
        }
        let silence = [0.0; RATE / 2];
        let peak = samples.iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
        let gain = (0.3 / peak.max(0.001)).max(1.0);
        let louder: Vec<f32> = samples.iter().map(|s| s * gain).collect();
        let (text, _) = self.write(&[&silence, &louder[..], &silence].concat(), before)?;
        // The voice is judged as it was, without the silence that was added.
        Ok((text, voice))
    }

    fn write(&self, samples: &[f32], before: &[f32]) -> Result<(String, Option<Voice>)> {
        let tiny = self.tiny()?;
        if tiny.language == Language::Hindi {
            return Ok((tiny.write(samples, &self.expected)?, None));
        }
        let (text, ending) = self.cohere.transcribe(samples)?;
        let Some((finish, turn)) = &self.finish else {
            return Ok((text, None));
        };
        let turn = turn.score(&finish::until_the_end(before, samples))?;
        let voice = finish.score(&ending, turn).map(|score| Voice {
            score,
            is_unfinished: finish.sounds_unfinished(score),
        });
        Ok((text, voice))
    }

    /// TinyASR for the language in the settings, which may have changed.
    fn tiny(&self) -> Result<MutexGuard<'_, Tiny>> {
        let mut tiny = self.tiny.lock().unwrap_or_else(PoisonError::into_inner);
        let language = settings::language();
        if tiny.language != language {
            *tiny = Tiny::new(language)?;
            tracing::info!("listening for {language:?} now");
        }
        Ok(tiny)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_has_no_words() {
        for language in [Language::English, Language::Hindi] {
            let tiny = Tiny::new(language).unwrap();
            let text = tiny.write(&[0.0; RATE], &["yeah done".into()]);
            assert_eq!(text.unwrap(), "");
        }
    }

    #[test]
    fn runs_next_to_the_speech_detector() {
        let detector = crate::vad::Silero::new();
        let text = OnDemand::default().transcribe(&[0.0; RATE]);
        assert!(detector.is_ok());
        assert_eq!(text.unwrap().0, "");
    }
}

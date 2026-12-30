//! TinyASR, a small speech model inside Rino. It listens all the time for the
//! end of a message, so Hex only transcribes speech that is about to be sent.

use anyhow::{Result, anyhow};
use tinyasr::{DEFAULT_BEAM, Files, Models, Transcription};

pub struct Tiny {
    models: Models,
    expected: Vec<String>,
}

impl Tiny {
    /// `expected` holds the phrases to favour when the audio is unclear.
    pub fn new(expected: Vec<String>) -> Result<Self> {
        let models = Models::load(Files {
            asr: include_bytes!("../assets/tinyasr-en.tzf"),
            vad: include_bytes!("../assets/silero_vad.onnx"),
        })
        .map_err(|e| anyhow!("loading TinyASR: {e}"))?;
        Ok(Self { models, expected })
    }

    /// Transcribes 16 kHz mono audio, roughly.
    pub fn transcribe(&self, samples: &[f32]) -> Result<String> {
        let mut run = Transcription::new(&self.models, "en", DEFAULT_BEAM)
            .map_err(|e| anyhow!("TinyASR: {e}"))?;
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
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn silence_has_no_words() {
        let tiny = super::Tiny::new(vec!["yeah it's done".into()]).unwrap();
        assert_eq!(tiny.transcribe(&[0.0; 16_000]).unwrap(), "");
    }
}

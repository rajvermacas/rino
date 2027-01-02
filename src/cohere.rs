//! Cohere Transcribe 2 Nano, which writes down English speech that is over.
//! It takes hundreds of MB, so it is only in memory around the time that somebody speaks.

use crate::{audio::RATE, finish, mel::Features, onnx, sounds::Print};
use anyhow::{Context, Result, anyhow};
use half::f16;
use ort::{
    ep,
    session::{Session, SessionInputValue, builder::SessionBuilder},
    value::{DynValue, Tensor},
};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    thread,
    time::{Duration, Instant},
};

/// How long it stays in memory after it was last needed.
const KEPT: Duration = Duration::from_secs(5 * 60);
/// The model was made for at most this much audio at once.
const MAX_SAMPLES: usize = RATE * 35;
/// Longer audio is cut at the quietest moment in this much before the limit.
const CUT_WITHIN: usize = RATE * 5;
const CUT_WINDOW: usize = RATE / 10;
/// Asks for English as it was spoken, with punctuation.
const PROMPT: [i64; 6] = [13764, 7, 4, 5, 221, 62];
const END: usize = 3;
/// The tokens before this one are signs for the model, not text.
const FIRST_TEXT: usize = 255;
/// Nobody speaks faster. It ends a text that repeats itself forever.
const MAX_TOKENS_PER_SECOND: usize = 10;
const LAYERS: usize = 4;

/// The model, loaded when it is needed and dropped when it hasn't been for a while.
#[derive(Clone, Default)]
pub struct OnDemand(Arc<Mutex<Option<Loaded>>>);

struct Loaded {
    model: Cohere,
    used: Instant,
}

impl OnDemand {
    /// Starts to load the model, if it isn't there, without waiting for it.
    pub fn prepare(&self) {
        // When it is locked, it is being loaded or used.
        let is_missing = self.0.try_lock().is_ok_and(|loaded| loaded.is_none());
        if is_missing {
            let this = self.clone();
            thread::spawn(move || {
                // `transcribe` reports the error, when the text is really needed.
                if let Err(e) = this.with(|_| Ok(())) {
                    tracing::warn!("loading the English model: {e:#}");
                }
            });
        }
    }

    /// The words, and how the voice ends, for `Finish`.
    pub fn transcribe(&self, audio: &[f32]) -> Result<(String, Print)> {
        self.with(|model| model.transcribe(audio))
    }

    /// What it makes of a short sound, to compare it with others.
    pub fn print(&self, audio: &[f32]) -> Result<Print> {
        self.with(|model| {
            let Some((shape, values)) = model.listen(audio)? else {
                return Ok(Print::new());
            };
            let size = shape.last().map_or(1, |size| (*size).max(1) as usize);
            let moments = values.len() / size;
            let mut print = vec![0.0; size];
            for moment in values.chunks_exact(size) {
                for (sum, value) in print.iter_mut().zip(moment) {
                    *sum += value / moments as f32;
                }
            }
            Ok(print)
        })
    }

    fn with<T>(&self, work: impl FnOnce(&mut Cohere) -> Result<T>) -> Result<T> {
        let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.is_none() {
            let started = Instant::now();
            let model = Cohere::new()?;
            tracing::info!("loaded the English model in {:?}", started.elapsed());
            *slot = Some(Loaded {
                model,
                used: Instant::now(),
            });
            let this = self.clone();
            thread::spawn(move || this.drop_when_unused(KEPT));
        }
        let loaded = slot.as_mut().context("no English model")?;
        let result = work(&mut loaded.model);
        loaded.used = Instant::now();
        result
    }

    fn drop_when_unused(&self, kept: Duration) {
        loop {
            let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(loaded) = &*slot else { return };
            let left = kept.saturating_sub(loaded.used.elapsed());
            if left.is_zero() {
                *slot = None;
                tracing::info!("dropped the English model, unused for {kept:?}");
                return;
            }
            drop(slot);
            thread::sleep(left);
        }
    }
}

struct Cohere {
    encoder: Session,
    decoder: Session,
    vocabulary: Vec<Vec<u8>>,
    features: Features,
}

/// In Rino.app, or in the source folder for a bare program.
fn folder() -> PathBuf {
    let app = std::env::current_exe().ok();
    let app = app.and_then(|exe| Some(exe.parent()?.parent()?.join("Resources/cohere")));
    app.filter(|folder| folder.is_dir())
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("models/cohere"))
}

fn load(mut builder: SessionBuilder, folder: &Path, name: &str) -> Result<Session> {
    builder
        .commit_from_file(folder.join(name))
        .with_context(|| format!("no English model: {name}. Run scripts/cohere.sh"))
}

/// The part that listens, on the GPU.
// The error holds the whole builder, which is only made once for each model.
#[allow(clippy::result_large_err)]
fn encoder(folder: &Path) -> Result<Session> {
    let gpu = ep::WebGPU::default().build().error_on_failure();
    let builder = onnx::builder()?
        .with_execution_providers([gpu])
        .map_err(|e| anyhow!("using the GPU: {e}"))?;
    load(builder, folder, "encoder_model_q4f16.onnx")
}

/// The part that writes, on the processor: its steps are so small that handing each one to
/// the GPU takes three times as long.
#[allow(clippy::result_large_err)]
fn decoder(folder: &Path) -> Result<Session> {
    let builder = onnx::builder()?
        .with_intra_threads(4)
        .and_then(|b| b.with_intra_op_spinning(false))
        .map_err(|e| anyhow!("setting up the English model: {e}"))?;
    load(builder, folder, "decoder_model_merged_q4.onnx")
}

/// The bytes of each token, from the file `tokenizer.json`.
fn vocabulary(file: &[u8]) -> Result<Vec<Vec<u8>>> {
    let file: serde_json::Value = serde_json::from_slice(file)?;
    let known = file["model"]["vocab"].as_object().context("no words")?;
    let mut words = vec![Vec::new(); known.len()];
    for (word, id) in known {
        let id = id.as_u64().context("a word without a number")? as usize;
        let byte = word.strip_prefix("<0x").and_then(|w| w.strip_suffix('>'));
        let byte = byte.and_then(|hex| u8::from_str_radix(hex, 16).ok());
        *words.get_mut(id).context("a number that is too high")? = match byte {
            Some(byte) => vec![byte],
            None => word.replace('▁', " ").into_bytes(),
        };
    }
    Ok(words)
}

/// Cuts audio that is too long for the model where it is the quietest.
fn pieces(mut audio: &[f32]) -> Vec<&[f32]> {
    let mut pieces = Vec::new();
    while audio.len() > MAX_SAMPLES {
        let from = MAX_SAMPLES - CUT_WITHIN;
        let energy = |w: &[f32; CUT_WINDOW]| w.iter().map(|s| s * s).sum::<f32>();
        let (windows, _) = audio[from..MAX_SAMPLES].as_chunks::<CUT_WINDOW>();
        let quietest = windows
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| energy(a).total_cmp(&energy(b)))
            .map_or(0, |(i, _)| i);
        let (piece, rest) = audio.split_at(from + quietest * CUT_WINDOW + CUT_WINDOW / 2);
        pieces.push(piece);
        audio = rest;
    }
    pieces.push(audio);
    pieces
}

impl Cohere {
    fn new() -> Result<Self> {
        let folder = folder();
        let mut model = Self {
            encoder: encoder(&folder)?,
            decoder: decoder(&folder)?,
            vocabulary: vocabulary(&std::fs::read(folder.join("tokenizer.json"))?)?,
            features: Features::new(),
        };
        // The GPU prepares its programs the first time, which the speaker needn't wait for.
        model.transcribe(&[0.0; RATE])?;
        Ok(model)
    }

    /// The words in 16 kHz mono audio, and how the voice ends.
    fn transcribe(&mut self, audio: &[f32]) -> Result<(String, Print)> {
        let mut text = String::new();
        let mut ending = Print::new();
        for piece in pieces(audio) {
            let words;
            (words, ending) = self.write(piece)?;
            if !text.is_empty() && !words.is_empty() {
                text.push(' ');
            }
            text += &words;
        }
        Ok((text, ending))
    }

    /// What the sound is like at each moment, and the shape of that. Nothing if it is too
    /// short.
    fn listen(&mut self, audio: &[f32]) -> Result<Option<(Vec<i64>, Vec<f32>)>> {
        let features = self.features.of(audio);
        let count = features.len() / Features::SIZE;
        // With less, there is nothing to tell apart.
        if count < 3 {
            return Ok(None);
        }
        let features = Tensor::from_array(([1, count, Features::SIZE], features))?;
        let mut encoded = self
            .encoder
            .run(ort::inputs!["input_features" => features])?;
        let encoded = encoded.remove("last_hidden_state").context("no sound")?;
        // The GPU works with half the digits.
        let (shape, values) = encoded.try_extract_tensor::<f16>()?;
        let values = values.iter().map(|v| v.to_f32()).collect();
        Ok(Some((shape.to_vec(), values)))
    }

    fn write(&mut self, audio: &[f32]) -> Result<(String, Print)> {
        let Some(encoded) = self.listen(audio)? else {
            return Ok((String::new(), Print::new()));
        };
        let size = encoded.0.last().map_or(1, |size| (*size).max(1) as usize);
        let ending = finish::ending(&encoded.1, size, audio);
        let encoded = Tensor::from_array(encoded)?;

        let mut past = Vec::new();
        for layer in 0..LAYERS {
            for (part, heads) in [("decoder", 4), ("encoder", 8)] {
                for kind in ["key", "value"] {
                    let allocator = ort::memory::Allocator::default();
                    let nothing = Tensor::<f32>::new(&allocator, [1usize, heads, 0, 128])?;
                    past.push((format!("{layer}.{part}.{kind}"), nothing.into_dyn()));
                }
            }
        }
        let mut tokens = PROMPT.to_vec();
        let mut text = Vec::new();
        for _ in 0..(audio.len() / RATE + 1) * MAX_TOKENS_PER_SECOND {
            let ids = Tensor::from_array(([1, tokens.len()], tokens))?;
            let mut inputs: Vec<(String, SessionInputValue)> = vec![
                ("input_ids".into(), ids.into()),
                ("encoder_hidden_states".into(), (&encoded).into()),
            ];
            for (name, value) in &past {
                inputs.push((format!("past_key_values.{name}"), value.into()));
            }
            let mut outputs = self.decoder.run(inputs)?;
            let token = {
                let (_, scores) = outputs["logits"].try_extract_tensor::<f32>()?;
                let last = &scores[scores.len().saturating_sub(self.vocabulary.len())..];
                let best = last.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1));
                best.context("no scores")?.0
            };
            if token == END {
                break;
            }
            if token >= FIRST_TEXT {
                text.extend(&self.vocabulary[token]);
            }
            for (name, value) in &mut past {
                let new = outputs.remove(format!("present.{name}"));
                // What it knows of the sound comes only once, and is empty after that.
                if let Some(new) = new.filter(|new| !is_empty(new)) {
                    *value = new;
                }
            }
            tokens = vec![token as i64];
        }
        Ok((String::from_utf8_lossy(&text).trim().into(), ending))
    }
}

fn is_empty(value: &DynValue) -> bool {
    value.shape().contains(&0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_vocabulary() {
        let words = vocabulary(br#"{"model":{"vocab":{"<0x2D>":1,"\u2581an":0,"x":2}}}"#);
        assert_eq!(
            words.unwrap(),
            [b" an".to_vec(), b"-".to_vec(), b"x".to_vec()]
        );
        assert!(vocabulary(br#"{"model":{"vocab":{"a":1}}}"#).is_err());
    }

    #[test]
    fn long_audio_is_cut_where_it_is_quiet() {
        let mut audio = vec![0.5; RATE * 50];
        audio[RATE * 32..RATE * 32 + CUT_WINDOW].fill(0.0);
        let pieces = pieces(&audio);
        assert_eq!(pieces.len(), 2);
        assert_eq!(pieces[0].len(), RATE * 32 + CUT_WINDOW / 2);
        assert_eq!(pieces[0].len() + pieces[1].len(), audio.len());
    }

    #[test]
    fn leaves_memory_when_unused_and_comes_back() {
        let model = OnDemand::default();
        assert_eq!(model.transcribe(&[0.0; RATE]).unwrap().0, "");
        model.drop_when_unused(Duration::ZERO);
        assert!(model.0.lock().unwrap().is_none());
        assert_eq!(model.transcribe(&[0.0; RATE]).unwrap().0, "");
    }
}

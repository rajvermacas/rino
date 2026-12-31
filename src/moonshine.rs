//! Moonshine Medium, which writes down English. It takes the audio in as it comes, so
//! showing the words while someone speaks doesn't start over each time.

use crate::{audio::RATE, macos::file};
use anyhow::{Context, Result, anyhow, ensure};
use ort::{
    environment::Environment,
    ep,
    session::builder::AutoDevicePolicy,
    session::{InMemorySession, OutputSelector, RunOptions, Session},
    value::{DynValue, Tensor},
};
use std::path::{Path, PathBuf};

/// The audio goes in 80 ms at a time and makes a feature for each 20 ms.
const CHUNK: usize = 1280;
const FEATURES_PER_SECOND: usize = 50;
const FEATURE: usize = 768;
/// The encoder gives a better result for a feature once it knows this many after it.
const AHEAD: usize = 16;
/// How many features before the new ones the encoder needs to see again.
const BEHIND: usize = 224;
const MEMORY: usize = 640;
const DEPTH: usize = 14;
const HEADS: usize = 10;
const HEAD: usize = 64;
const START: usize = 1;
const END: usize = 2;
/// The tokens from here on, and before 259, mark bytes or something other than text.
const FIRST_SPECIAL: usize = 32_000;
/// Speech has fewer tokens a second than this. A model that repeats itself has more.
const MAX_TOKENS_PER_SECOND: f32 = 6.5;
const THREADS: usize = 4;
/// Audio shorter than this is only written down when it is over, and then as a whole.
const SHORT: usize = RATE * 3 / 2;

/// What the frontend keeps between two chunks, by name.
const STATE: [&str; 5] = [
    "sample_buffer",
    "sample_len",
    "conv1_buffer",
    "conv2_buffer",
    "frame_count",
];

type Model = InMemorySession<'static>;

pub struct Moonshine {
    frontend: Model,
    /// The weights of the frontend, which come as inputs.
    weights: Vec<(String, DynValue)>,
    encoder: Model,
    adapter: Model,
    cross: Model,
    decoder: Model,
    vocabulary: Vec<Vec<u8>>,
    heard: Heard,
}

/// The audio so far and what the models made of it.
struct Heard {
    audio: Vec<f32>,
    /// How much of the audio the frontend has had.
    taken: usize,
    state: Vec<DynValue>,
    features: Vec<f32>,
    /// How many features the encoder is done with.
    encoded: usize,
    memory: Vec<f32>,
}

impl Heard {
    fn new() -> Result<Self> {
        let state = vec![
            Tensor::from_array(([1usize, 79], vec![0f32; 79]))?.into_dyn(),
            Tensor::from_array(([1usize], vec![0i64]))?.into_dyn(),
            Tensor::from_array(([1usize, 768, 4], vec![0f32; 768 * 4]))?.into_dyn(),
            Tensor::from_array(([1usize, 1536, 4], vec![0f32; 1536 * 4]))?.into_dyn(),
            Tensor::from_array(([1usize], vec![0i64]))?.into_dyn(),
        ];
        Ok(Self {
            audio: Vec::new(),
            taken: 0,
            state,
            features: Vec::new(),
            encoded: 0,
            memory: Vec::new(),
        })
    }
}

/// In Rino.app, or in the source folder for a bare program.
fn folder() -> PathBuf {
    let app = std::env::current_exe().ok();
    let app = app.and_then(|exe| Some(exe.parent()?.parent()?.join("Resources/moonshine")));
    app.filter(|folder| folder.is_dir())
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("models/moonshine"))
}

// The error holds the whole builder, which is only made once for each model.
#[allow(clippy::result_large_err)]
fn load(env: &Environment, folder: &Path, name: &str) -> Result<Model> {
    // The model stays in its file and macOS reads what is needed. Prepacking would copy it
    // to memory, 200 MB more, to save a tenth of a second. CoreML can't run these models.
    let bytes = file::map(&folder.join(name))
        .with_context(|| format!("no English model: {name}. Run scripts/moonshine.sh"))?;
    let no_arena = ep::CPU::default().with_arena_allocator(false).build();
    let mut builder = Session::builder(env)?
        .with_auto_device(AutoDevicePolicy::PreferCPU)
        .and_then(|b| b.with_execution_providers([no_arena]))
        .and_then(|b| b.with_intra_threads(THREADS))
        .and_then(|b| b.with_intra_op_spinning(false))
        .and_then(|b| b.with_memory_pattern(false))
        .and_then(|b| b.with_prepacking(false))
        .map_err(|e| anyhow!("setting up {name}: {e}"))?;
    Ok(builder.commit_from_memory_directly(bytes)?)
}

/// The words of a vocabulary file: a length, in one or two bytes, before each.
fn vocabulary(file: &[u8]) -> Result<Vec<Vec<u8>>> {
    let mut words = Vec::new();
    let mut rest = file;
    while let [first, after @ ..] = rest {
        let (length, after) = match after {
            [second, after @ ..] if *first >= 128 => (
                usize::from(*second) * 128 + usize::from(*first) - 128,
                after,
            ),
            _ => (usize::from(*first), after),
        };
        let (word, after) = after.split_at_checked(length).context("a cut vocabulary")?;
        words.push(word.to_vec());
        rest = after;
    }
    ensure!(words.len() > FIRST_SPECIAL, "a cut vocabulary");
    Ok(words)
}

impl Moonshine {
    pub fn new() -> Result<Self> {
        let folder = folder();
        let env = ort::init().with_telemetry(false).build()?;
        let load = |name| load(&env, &folder, name);
        let mut weights = load("frontend.weights.ort")?;
        let names: Vec<String> = weights.outputs().iter().map(|o| o.name().into()).collect();
        let mut values = weights.run(Vec::<(String, DynValue)>::new())?;
        let weights = names.into_iter().map(|name| {
            let value = values.remove(&name).context("a weight is missing")?;
            Ok((name, value))
        });
        let weights = weights.collect::<Result<_>>()?;
        Ok(Self {
            frontend: load("frontend.model.ort")?,
            weights,
            encoder: load("encoder.ort")?,
            adapter: load("adapter.ort")?,
            cross: load("cross_kv.ort")?,
            decoder: load("decoder_kv.ort")?,
            vocabulary: vocabulary(&std::fs::read(folder.join("tokenizer.bin"))?)?,
            heard: Heard::new()?,
        })
    }

    /// The words in 16 kHz mono audio. Without `is_over` more of the same audio follows.
    pub fn transcribe(&mut self, audio: &[f32], is_over: bool) -> Result<String> {
        // From a piece of a word the model makes up another one, such as "Yeah".
        let is_short = audio.len() < SHORT;
        if !audio.starts_with(&self.heard.audio) || (is_over && is_short) {
            self.heard = Heard::new()?;
        }
        let new = &audio[self.heard.audio.len()..];
        self.heard.audio.extend(new);
        let text = self
            .take_in(is_over)
            .and_then(|()| match is_over || !is_short {
                true => self.write(),
                false => Ok(String::new()),
            });
        if is_over || text.is_err() {
            self.heard = Heard::new()?;
        }
        text
    }

    fn take_in(&mut self, is_over: bool) -> Result<()> {
        let heard = &mut self.heard;
        loop {
            let rest = &heard.audio[heard.taken..];
            if rest.is_empty() || (rest.len() < CHUNK && !is_over) {
                break;
            }
            let mut chunk = rest[..rest.len().min(CHUNK)].to_vec();
            heard.taken += chunk.len();
            chunk.resize(CHUNK, 0.0);
            let mut inputs = ort::inputs![
                "audio_chunk" => Tensor::from_array(([1usize, CHUNK], chunk))?,
            ];
            for (name, value) in STATE.iter().zip(&heard.state) {
                inputs.push(((*name).into(), value.into()));
            }
            for (name, value) in &self.weights {
                inputs.push((name.as_str().into(), value.into()));
            }
            let mut outputs = self.frontend.run(inputs)?;
            let (_, features) = outputs["features"].try_extract_tensor::<f32>()?;
            heard.features.extend(features);
            let state = STATE.iter().map(|name| {
                let value = outputs.remove(format!("{name}_out"));
                value.with_context(|| format!("no {name}"))
            });
            heard.state = state.collect::<Result<_>>()?;
        }
        let known = heard.features.len() / FEATURE;
        let end = if is_over {
            known
        } else {
            known.saturating_sub(AHEAD)
        };
        if end <= heard.encoded {
            return Ok(());
        }
        let from = heard.encoded.saturating_sub(BEHIND);
        let features = heard.features[from * FEATURE..].to_vec();
        let features = Tensor::from_array(([1usize, known - from, FEATURE], features))?;
        let outputs = self.encoder.run(ort::inputs!["features" => features])?;
        let (_, encoded) = outputs["encoded"].try_extract_tensor::<f32>()?;
        let new = &encoded[(heard.encoded - from) * FEATURE..(end - from) * FEATURE];
        let count = end - heard.encoded;
        let outputs = self.adapter.run(ort::inputs![
            "encoded" => Tensor::from_array(([1usize, count, FEATURE], new.to_vec()))?,
            "pos_offset" => Tensor::from_array(([1usize], vec![heard.encoded as i64]))?,
        ])?;
        let (_, memory) = outputs["memory"].try_extract_tensor::<f32>()?;
        heard.memory.extend(memory);
        heard.encoded = end;
        Ok(())
    }

    fn write(&mut self) -> Result<String> {
        let length = self.heard.encoded;
        if length == 0 {
            return Ok(String::new());
        }
        let memory = Tensor::from_array(([1, length, MEMORY], self.heard.memory.clone()))?;
        let cross = self.cross.run(ort::inputs!["memory" => memory])?;
        let nothing = || -> Result<DynValue> {
            let allocator = ort::memory::Allocator::default();
            Ok(Tensor::<f32>::new(&allocator, [DEPTH, 1, HEADS, 0, HEAD])?.into_dyn())
        };
        let (mut keys, mut values) = (nothing()?, nothing()?);
        let wanted = OutputSelector::no_default()
            .with("logits")
            .with("out_k_self")
            .with("out_v_self");
        let options = RunOptions::new()?.with_outputs(wanted);
        let seconds = length as f32 / FEATURES_PER_SECOND as f32;
        let mut token = START;
        let mut text = Vec::new();
        for _ in 0..(seconds * MAX_TOKENS_PER_SECOND).ceil() as usize + 1 {
            let inputs = ort::inputs![
                "token" => Tensor::from_array(([1usize, 1], vec![token as i64]))?,
                "k_self" => &keys,
                "v_self" => &values,
                "out_k_cross" => &cross["k_cross"],
                "out_v_cross" => &cross["v_cross"],
            ];
            let mut outputs = self.decoder.run_with_options(inputs, &options)?;
            let (_, scores) = outputs["logits"].try_extract_tensor::<f32>()?;
            let best = scores.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1));
            token = best.context("no scores")?.0;
            if token == END {
                break;
            }
            if token < FIRST_SPECIAL {
                text.extend(&self.vocabulary[token]);
            }
            let mut next = |name| outputs.remove(name).with_context(|| format!("no {name}"));
            (keys, values) = (next("out_k_self")?, next("out_v_self")?);
        }
        let text = String::from_utf8_lossy(&text).replace('▁', " ");
        Ok(text.trim().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_vocabulary() {
        let long = vec![b'x'; 200];
        let mut file = vec![1, b'a', 0, 200 - 128 + 128, 1];
        file.extend(&long);
        file.extend([1; 2 * FIRST_SPECIAL]);
        let words = vocabulary(&file).unwrap();
        assert_eq!(words[..3], [b"a".to_vec(), vec![], long]);
        assert!(vocabulary(&[2, b'a']).is_err());
    }
}

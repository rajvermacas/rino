//! Hears from the voice whether a sentence is finished, with Smart Turn v3.2.
//! It can't know whether another sentence follows, so Rino waits after it.

use crate::{audio::RATE, vad};
use anyhow::{Result, anyhow, ensure};
use ort::{session::Session, value::Tensor};
use realfft::{RealFftPlanner, num_complex::Complex32};
use std::cell::RefCell;

const MODEL: &[u8] = include_bytes!("../assets/smart_turn.onnx");
/// The model looks at the last 8 seconds.
const SAMPLES: usize = RATE * 8;
const WINDOW: usize = 400;
const HOP: usize = 160;
const BANDS: usize = 80;
const FRAMES: usize = SAMPLES / HOP;

/// Loads its model when first asked, because most people never turn it on.
#[derive(Default)]
pub struct Turn {
    session: RefCell<Option<Session>>,
}

impl Turn {
    pub fn is_finished(&self, audio: &[f32]) -> Result<bool> {
        Ok(self.probability(audio)? > 0.5)
    }

    fn probability(&self, audio: &[f32]) -> Result<f32> {
        let mut slot = self.session.borrow_mut();
        if slot.is_none() {
            *slot = Some(load()?);
        }
        let session = slot.as_mut().ok_or_else(|| anyhow!("not loaded"))?;
        let input = Tensor::from_array(([1, BANDS, FRAMES], features(audio)?))?;
        let outputs = session.run(ort::inputs!["input_features" => input])?;
        let (_, values) = outputs[0].try_extract_tensor::<f32>()?;
        ensure!(!values.is_empty(), "Smart Turn gave no answer");
        Ok(values[0])
    }
}

fn load() -> Result<Session> {
    let env = vad::environment()?;
    Ok(Session::builder(&env)?
        .with_intra_threads(2)
        .map_err(|e| anyhow!("{e}"))?
        .commit_from_memory(MODEL)?)
}

/// Whisper's log-mel spectrogram, which the model was trained on, band by band.
fn features(audio: &[f32]) -> Result<Vec<f32>> {
    let audio = &audio[audio.len().saturating_sub(SAMPLES)..];
    let mut samples = vec![0.0; SAMPLES - audio.len()];
    samples.extend(audio);
    let mean = samples.iter().sum::<f32>() / SAMPLES as f32;
    let variance = samples.iter().map(|x| (x - mean).powi(2)).sum::<f32>() / SAMPLES as f32;
    let scale = (variance + 1e-7).sqrt();
    // Mirrored at both ends, so that the first frame is centred on the start.
    let half = WINDOW / 2;
    let at = |i: usize| {
        let i = (i as isize - half as isize).unsigned_abs();
        let i = if i < SAMPLES { i } else { 2 * SAMPLES - 2 - i };
        (samples[i] - mean) / scale
    };
    let hann: Vec<f32> = (0..WINDOW)
        .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / WINDOW as f32).cos())
        .collect();
    let filters = filters();
    let fft = RealFftPlanner::<f32>::new().plan_fft_forward(WINDOW);
    let mut spectrum = vec![Complex32::default(); half + 1];
    let mut out = vec![0.0_f32; BANDS * FRAMES];
    for frame in 0..FRAMES {
        let mut window: Vec<f32> = (0..WINDOW).map(|i| at(frame * HOP + i) * hann[i]).collect();
        fft.process(&mut window, &mut spectrum)
            .map_err(|e| anyhow!("{e}"))?;
        for (band, filter) in filters.iter().enumerate() {
            let energy: f32 = filter
                .iter()
                .zip(&spectrum)
                .map(|(weight, bin)| weight * bin.norm_sqr())
                .sum();
            out[band * FRAMES + frame] = energy.max(1e-10).log10();
        }
    }
    let loudest = out.iter().copied().fold(f32::MIN, f32::max);
    for value in &mut out {
        *value = (value.max(loudest - 8.0) + 4.0) / 4.0;
    }
    Ok(out)
}

/// Slaney's mel filters: triangles of equal area, evenly spaced up to 1 kHz and
/// logarithmically above.
fn filters() -> Vec<Vec<f32>> {
    let step = 6.4_f64.ln() / 27.0;
    let to_hz = |mel: f64| match mel {
        m if m < 15.0 => m * 200.0 / 3.0,
        m => 1000.0 * (step * (m - 15.0)).exp(),
    };
    let top = 15.0 + (RATE as f64 / 2.0 / 1000.0).ln() / step;
    let edges: Vec<f64> = (0..BANDS + 2)
        .map(|i| to_hz(top * i as f64 / (BANDS + 1) as f64))
        .collect();
    edges
        .windows(3)
        .map(|e| {
            (0..=WINDOW / 2)
                .map(|bin| {
                    let hz = bin as f64 * RATE as f64 / WINDOW as f64;
                    let slope = ((hz - e[0]) / (e[1] - e[0])).min((e[2] - hz) / (e[2] - e[1]));
                    (slope.max(0.0) * 2.0 / (e[2] - e[0])) as f32
                })
                .collect()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The expected values are from the Python code the model's authors publish.
    #[test]
    fn agrees_with_the_reference() {
        let audio: Vec<f32> = (0..50_000_u64)
            .map(|i| {
                let loud = if i % 16_000 < 9000 { 0.3 } else { 0.03 };
                (loud * ((i * i) as f64 * 2e-6).sin()) as f32
            })
            .collect();
        let features = features(&audio).unwrap();
        for (band, frame, expected) in [(0, 799, 0.6288), (5, 600, 1.7209), (20, 700, 0.0213)] {
            let value = features[band * FRAMES + frame];
            assert!((value - expected).abs() < 0.01, "{band} {frame}: {value}");
        }
        let probability = Turn::default().probability(&audio).unwrap();
        // Versions of ONNX Runtime round this quantised model differently.
        assert!((probability - 0.8395).abs() < 0.1, "{probability}");
    }
}

//! Turns sound into what the English model takes: how strong each pitch is, every 10 ms.

use crate::audio::RATE;
use realfft::{RealFftPlanner, RealToComplex};
use std::{f32::consts::PI, sync::Arc};

const FFT: usize = 512;
const WINDOW: usize = 400;
const HOP: usize = 160;
const BINS: usize = FFT / 2 + 1;

pub struct Features {
    fft: Arc<dyn RealToComplex<f32>>,
    window: Vec<f32>,
    /// The first bin of each pitch, and how much that bin and the next ones count.
    filters: Vec<(usize, Vec<f32>)>,
}

/// The Slaney scale: even steps up to 1000 Hz, and even ratios above it.
fn hertz(mel: f32) -> f32 {
    if mel < 15.0 {
        mel * 200.0 / 3.0
    } else {
        1000.0 * ((mel - 15.0) * 6.4f32.ln() / 27.0).exp()
    }
}

fn filters() -> Vec<(usize, Vec<f32>)> {
    let top = 15.0 + (RATE as f32 / 2.0 / 1000.0).ln() * 27.0 / 6.4f32.ln();
    let edge = |i: usize| hertz(top * i as f32 / (Features::SIZE + 1) as f32);
    let filter = |i: usize| {
        let (low, middle, high) = (edge(i), edge(i + 1), edge(i + 2));
        let weight = |bin: usize| {
            let at = (bin * RATE) as f32 / FFT as f32;
            let slope = ((at - low) / (middle - low)).min((high - at) / (high - middle));
            slope.max(0.0) * 2.0 / (high - low)
        };
        let weights: Vec<f32> = (0..BINS).map(weight).collect();
        let first = weights.iter().position(|w| *w > 0.0).unwrap_or(0);
        let end = weights.iter().rposition(|w| *w > 0.0).map_or(0, |i| i + 1);
        (first, weights[first..end.max(first)].to_vec())
    };
    (0..Features::SIZE).map(filter).collect()
}

impl Features {
    /// How many pitches there are.
    pub const SIZE: usize = 128;

    pub fn new() -> Self {
        let angle = |i: usize| 2.0 * PI * i as f32 / (WINDOW - 1) as f32;
        Self {
            fft: RealFftPlanner::new().plan_fft_forward(FFT),
            window: (0..WINDOW).map(|i| 0.5 - 0.5 * angle(i).cos()).collect(),
            filters: filters(),
        }
    }

    /// `SIZE` numbers for each 10 ms of 16 kHz mono audio, each pitch evened out.
    pub fn of(&self, audio: &[f32]) -> Vec<f32> {
        // The model learned with a faint noise, without which silence has no level at all.
        let mut seed = 1u32;
        let mut noise = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed as f32 / u32::MAX as f32 - 0.5) * 3.4e-5
        };
        let noisy: Vec<f32> = audio.iter().map(|s| s + noise()).collect();
        let before = [0.0].into_iter().chain(noisy.iter().copied());
        let sharp = noisy
            .iter()
            .zip(before)
            .map(|(s, before)| s - 0.97 * before);
        let mut sound = vec![0.0; WINDOW / 2];
        sound.extend(sharp);
        sound.resize(sound.len() + WINDOW, 0.0);

        // One more than there is sound for, which stays 0, as the model is used to.
        let count = audio.len() / HOP;
        let mut features = vec![0.0; (count + 1) * Self::SIZE];
        let mut frame = self.fft.make_input_vec();
        let mut spectrum = self.fft.make_output_vec();
        let (rows, _) = features.as_chunks_mut::<{ Self::SIZE }>();
        for (i, row) in rows.iter_mut().take(count).enumerate() {
            frame.fill(0.0);
            let samples = sound[i * HOP..].iter().zip(&self.window);
            for (to, (sample, weight)) in frame.iter_mut().zip(samples) {
                *to = sample * weight;
            }
            self.fft
                .process(&mut frame, &mut spectrum)
                .expect("the sizes are the plan's own");
            for (to, (first, weights)) in row.iter_mut().zip(&self.filters) {
                let bins = spectrum[*first..].iter().zip(weights);
                let strength: f32 = bins.map(|(bin, w)| bin.norm_sqr() * w).sum();
                *to = (strength + 2f32.powi(-24)).ln();
            }
        }
        for pitch in 0..Self::SIZE {
            let all = (0..count).map(|i| features[i * Self::SIZE + pitch]);
            let mean = all.clone().sum::<f32>() / count.max(1) as f32;
            let spread = all.map(|v| (v - mean).powi(2)).sum::<f32>();
            let spread = (spread / count.saturating_sub(1).max(1) as f32).sqrt();
            for i in 0..count {
                let value = &mut features[i * Self::SIZE + pitch];
                *value = (*value - mean) / (spread + 1e-5);
            }
        }
        features
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tone_is_strongest_at_its_pitch() {
        // Silence first, because each pitch is compared with itself over time.
        let tone = (0..RATE).map(|i| (2.0 * PI * 1000.0 * i as f32 / RATE as f32).sin());
        let audio: Vec<f32> = vec![0.0; RATE].into_iter().chain(tone).collect();
        let features = Features::new();
        let all = features.of(&audio);
        assert_eq!(all.len(), 201 * Features::SIZE);
        let middle = |(first, weights): &(usize, Vec<f32>)| {
            (first + weights.len() / 2) as f32 * RATE as f32 / FFT as f32
        };
        let near = features.filters.iter().position(|f| middle(f) >= 1000.0);
        let value = |second: usize| all[(second * 100 + 50) * Features::SIZE + near.unwrap()];
        assert!(value(1) > 0.5 && value(0) < -0.5);
        assert!(all[200 * Features::SIZE..].iter().all(|v| *v == 0.0));
    }

    #[test]
    fn every_pitch_hears_something() {
        assert!(filters().iter().all(|(_, weights)| !weights.is_empty()));
    }
}

//! Finds stretches of speech, so only those are ever transcribed.

use crate::{audio::RATE, config::VadConfig, loudness, onnx};
use anyhow::{Result, anyhow};
use ort::{session::Session, value::Tensor};
use std::collections::VecDeque;

/// Silero reads 32 ms at a time, preceded by the last 4 ms of the frame before.
pub const FRAME: usize = 512;
const CONTEXT: usize = 64;
const MODEL: &[u8] = include_bytes!("../assets/silero_vad.onnx");

pub struct Silero {
    session: Session,
    state: Vec<f32>,
    context: Vec<f32>,
}

impl Silero {
    pub fn new() -> Result<Self> {
        let session = Session::builder(&onnx::environment()?)?
            .with_intra_threads(1)
            // This error carries the builder, which can't cross threads.
            .map_err(|e| anyhow!("{e}"))?
            .commit_from_memory(MODEL)?;
        Ok(Self {
            session,
            state: vec![0.0; 256],
            context: vec![0.0; CONTEXT],
        })
    }

    /// Starts afresh. After speech and then silence, it hardly notices a short word.
    pub fn forget(&mut self) {
        self.state.fill(0.0);
    }

    /// How likely this frame is speech, 0.0 to 1.0.
    pub fn score(&mut self, frame: &[f32]) -> Result<f32> {
        let input = [&self.context[..], frame].concat();
        self.context = frame[FRAME - CONTEXT..].to_vec();
        let outputs = self.session.run(ort::inputs![
            "input" => Tensor::from_array(([1, CONTEXT + FRAME], input))?,
            "state" => Tensor::from_array(([2usize, 1, 128], self.state.clone()))?,
            "sr" => Tensor::from_array(([1usize], vec![RATE as i64]))?,
        ])?;
        self.state = outputs["stateN"].try_extract_tensor::<f32>()?.1.to_vec();
        Ok(outputs["output"].try_extract_tensor::<f32>()?.1[0])
    }
}

/// Turns frame scores into utterances.
pub struct Segmenter {
    threshold: f32,
    silence_frames: usize,
    /// Anything shorter is taken for a noise.
    min_voiced: usize,
    is_brief: bool,
    preroll_frames: usize,
    preroll: VecDeque<Vec<f32>>,
    speech: Option<Speech>,
}

/// A stretch of speech that has ended.
pub struct Utterance {
    pub audio: Vec<f32>,
    /// How loud its voice is, in dB.
    pub level: f32,
    /// How many frames have a voice in them.
    pub voiced: usize,
}

struct Speech {
    audio: Vec<f32>,
    /// How loud each frame with a voice in it is. The silence around them doesn't count.
    voiced: Vec<f32>,
    quiet: usize,
    ignored: bool,
}

/// Shorter bursts are clicks and coughs, not words.
const MIN_VOICED: usize = 5;
/// A single utterance held in memory: 30 seconds.
const MAX_AUDIO: usize = RATE * 30;

fn frames(ms: u64) -> usize {
    (ms as usize * RATE / 1000).div_ceil(FRAME)
}

impl Segmenter {
    pub fn new(config: &VadConfig) -> Self {
        Self {
            threshold: config.threshold,
            silence_frames: frames(config.silence_ms).max(1),
            min_voiced: MIN_VOICED,
            is_brief: false,
            preroll_frames: frames(config.preroll_ms),
            preroll: VecDeque::new(),
            speech: None,
        }
    }

    /// Lets through a single short word, such as "two".
    pub fn expect_short_answer(&mut self) {
        self.min_voiced = 2;
    }

    /// Lets through every sound that may be speech. `is_brief` tells the doubtful ones.
    pub fn hear_all(&mut self) {
        self.min_voiced = 1;
    }

    /// Whether the last utterance was so short that it may have been a noise.
    pub fn is_brief(&self) -> bool {
        self.is_brief
    }

    /// Adds a frame. Returns the whole utterance once it has ended.
    pub fn push(&mut self, frame: &[f32], score: f32) -> Option<Utterance> {
        // Ending needs a lower score than starting, so soft syllables don't cut.
        let voiced = score >= self.threshold;
        let quiet = score < self.threshold - 0.15;
        let Some(speech) = &mut self.speech else {
            self.preroll.push_back(frame.to_vec());
            if voiced {
                self.speech = Some(Speech {
                    audio: self.preroll.drain(..).flatten().collect(),
                    voiced: vec![loudness::decibels(frame)],
                    quiet: 0,
                    ignored: false,
                });
            } else if self.preroll.len() > self.preroll_frames {
                self.preroll.pop_front();
            }
            return None;
        };
        if !speech.ignored {
            speech.audio.extend(frame);
        }
        if voiced {
            speech.voiced.push(loudness::decibels(frame));
        }
        speech.quiet = if quiet { speech.quiet + 1 } else { 0 };
        if speech.quiet < self.silence_frames && speech.audio.len() < MAX_AUDIO {
            return None;
        }
        let speech = self.speech.take()?;
        let voiced = speech.voiced.len();
        self.is_brief = voiced < MIN_VOICED;
        (!speech.ignored && voiced >= self.min_voiced).then(|| Utterance {
            audio: speech.audio,
            level: loudness::level(&speech.voiced),
            voiced,
        })
    }

    /// The utterance in progress, if it isn't being ignored.
    pub fn current(&self) -> Option<&[f32]> {
        let speech = self.speech.as_ref().filter(|s| !s.ignored)?;
        Some(&speech.audio)
    }

    /// How loud the utterance in progress is so far, in dB.
    pub fn current_level(&self) -> Option<f32> {
        let speech = self.speech.as_ref().filter(|s| !s.ignored)?;
        Some(loudness::level(&speech.voiced))
    }

    /// Drops the utterance in progress, including what is still to come.
    pub fn ignore_current(&mut self) {
        if let Some(speech) = &mut self.speech {
            speech.ignored = true;
            speech.audio = Vec::new();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segmenter() -> Segmenter {
        Segmenter::new(&VadConfig {
            threshold: 0.5,
            silence_ms: 96, // 3 frames
            preroll_ms: 64, // 2 frames
        })
    }

    fn feed(s: &mut Segmenter, scores: &[f32]) -> Vec<usize> {
        scores
            .iter()
            .filter_map(|&p| s.push(&[p; FRAME], p))
            .map(|speech| speech.audio.len() / FRAME)
            .collect()
    }

    #[test]
    fn utterance_has_preroll_and_ends_after_silence() {
        let scores = [[0.0; 9].as_slice(), &[0.9; 6], &[0.0; 3]].concat();
        assert_eq!(feed(&mut segmenter(), &scores), [2 + 6 + 3]);
    }

    #[test]
    fn short_noise_is_dropped_and_dips_do_not_cut() {
        let mut s = segmenter();
        assert!(feed(&mut s, &[0.9, 0.9, 0.0, 0.0, 0.0]).is_empty());
        let dip = [0.9, 0.9, 0.9, 0.0, 0.0, 0.9, 0.9, 0.0, 0.0, 0.0];
        assert_eq!(feed(&mut s, &dip).len(), 1);
    }

    #[test]
    fn a_short_answer_counts_only_when_one_is_expected() {
        let config = VadConfig {
            threshold: 0.5,
            silence_ms: 96,
            preroll_ms: 0,
        };
        let is_heard = |mut s: Segmenter| {
            let scores = [0.9, 0.9, 0.9, 0.0, 0.0, 0.0, 0.0];
            scores.iter().any(|&p| s.push(&[0.0; FRAME], p).is_some())
        };
        assert!(!is_heard(Segmenter::new(&config)));
        let mut expecting = Segmenter::new(&config);
        expecting.expect_short_answer();
        assert!(is_heard(expecting));
    }

    #[test]
    fn ignored_speech_is_not_returned_but_the_next_is() {
        let mut s = segmenter();
        feed(&mut s, &[0.9; 6]);
        s.ignore_current();
        assert!(s.current().is_none());
        assert!(feed(&mut s, &[0.9, 0.0, 0.0, 0.0]).is_empty());
        let next = [[0.9; 6].as_slice(), &[0.0; 3]].concat();
        assert_eq!(feed(&mut s, &next).len(), 1);
    }

    #[test]
    fn the_level_leaves_out_the_silence_around_the_voice() {
        let mut s = segmenter();
        let mut ended = None;
        for (volume, score) in [(0.0, 0.0), (0.1, 0.9), (0.001, 0.0)] {
            for _ in 0..6 {
                ended = ended.or(s.push(&[volume; FRAME], score));
            }
            if score > 0.5 {
                assert!((s.current_level().unwrap() + 20.0).abs() < 0.01);
            }
        }
        let speech = ended.unwrap();
        assert!((speech.level + 20.0).abs() < 0.01);
        assert_eq!(speech.voiced, 6);
    }

    #[test]
    fn silero_ignores_silence() {
        let mut vad = Silero::new().unwrap();
        for _ in 0..20 {
            assert!(vad.score(&[0.0; FRAME]).unwrap() < 0.2);
        }
    }
}

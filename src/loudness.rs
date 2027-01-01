//! Tells the speaker from voices and noises that are much further away, by how loud they
//! are next to what the speaker usually sounds like. Microphones differ too much for a
//! fixed volume.

use crate::vad::Utterance;
use std::time::{Duration, Instant};

/// How far below the speaker's usual level, in dB, speech is skipped. Smaller skips more.
/// The log has the level of all that was heard, and of all that was skipped.
const MARGIN: f32 = 12.0;
/// In the middle of a message, losing words is worse than a noise, and a voice often
/// trails off. So more is let through then.
const MARGIN_IN_MESSAGE: f32 = MARGIN * 1.5;
/// How many stretches of speech to learn from before anything is skipped.
const ENOUGH: usize = 10;
/// Only the newest count, so that a new microphone or seat is soon the usual.
const KEPT: usize = 20;
/// Half a second of voice. Anything shorter may be a door or a cough, and says nothing
/// about who is there.
const LONG: usize = 16;
/// After skipping this many long stretches in a row, the learned level may be wrong.
const DOUBTS: usize = 5;
/// It takes more of them each time that hearing everything led to no quiet message, as
/// with a television that is on all day.
const MOST_DOUBTS: usize = 20;
/// For how long everything is heard then.
const TRIAL: Duration = Duration::from_secs(2 * 60);
/// The same, once a quiet message was sent: that was the speaker.
const LONG_TRIAL: Duration = Duration::from_secs(30 * 60);

/// How loud `samples` are, in dB. Full scale is 0.
pub fn decibels(samples: &[f32]) -> f32 {
    let power = samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32;
    10.0 * power.max(1e-10).log10()
}

/// The level of a stretch of speech from those of its voiced frames: that of its loud
/// syllables, without the very loudest, which may be a knock on the desk.
pub fn level(voiced: &[f32]) -> f32 {
    percentile(voiced, 0.8)
}

fn percentile(levels: &[f32], part: f32) -> f32 {
    let mut sorted = levels.to_vec();
    sorted.sort_by(f32::total_cmp);
    let place = (sorted.len().saturating_sub(1) as f32 * part).round() as usize;
    sorted.get(place).copied().unwrap_or(f32::NEG_INFINITY)
}

/// How loud the speaker usually is, learned from the messages that were sent.
pub struct Usual {
    /// Of the newest stretches of speech that were sent, the oldest first.
    levels: Vec<f32>,
    /// How many long stretches were skipped since the speaker was last heard.
    skipped: usize,
    /// How many of them it takes to doubt the learned level.
    doubts: usize,
    /// Until then, everything is heard.
    trial: Option<Instant>,
}

impl Usual {
    /// Goes on with the `levels` of an earlier launch.
    pub fn new(levels: Vec<f32>) -> Self {
        let mut usual = Self {
            levels: Vec::new(),
            skipped: 0,
            doubts: DOUBTS,
            trial: None,
        };
        usual.add(&levels);
        usual
    }

    pub fn levels(&self) -> &[f32] {
        &self.levels
    }

    /// The usual level, once enough has been learned.
    pub fn level(&self) -> Option<f32> {
        (self.levels.len() >= ENOUGH).then(|| percentile(&self.levels, 0.5))
    }

    fn add(&mut self, levels: &[f32]) {
        self.levels.extend(levels.iter().filter(|l| l.is_finite()));
        let extra = self.levels.len().saturating_sub(KEPT);
        self.levels.drain(..extra);
    }

    fn is_below(&self, level: f32, margin: f32) -> bool {
        self.level().is_some_and(|usual| level < usual - margin)
    }

    /// Whether speech at `level` is too quiet to be the speaker's.
    pub fn is_distant(&self, level: f32, in_message: bool, now: Instant) -> bool {
        let margin = if in_message {
            MARGIN_IN_MESSAGE
        } else {
            MARGIN
        };
        self.trial.is_none_or(|end| now >= end) && self.is_below(level, margin)
    }

    /// Like `is_distant`, for speech that is over. Someone who is skipped again and again
    /// may be the speaker after all, with another microphone for example. Then everything
    /// is heard for a while, so that a message can correct the level.
    pub fn skips(&mut self, speech: &Utterance, in_message: bool, now: Instant) -> bool {
        let is_long = speech.voiced >= LONG;
        if !self.is_distant(speech.level, in_message, now) {
            if is_long && !self.is_below(speech.level, MARGIN) {
                // The speaker is here, and as loud as ever.
                self.skipped = 0;
                self.trial = None;
            }
            return false;
        }
        self.skipped += usize::from(is_long);
        if self.skipped >= self.doubts {
            tracing::info!("skipped {} in a row, hearing all for now", self.skipped);
            self.skipped = 0;
            self.doubts = (self.doubts * 2).min(MOST_DOUBTS);
            self.trial = Some(now + TRIAL);
        }
        true
    }

    /// Learns from the stretches of speech of a message that was sent.
    pub fn learn(&mut self, sent: &[f32], now: Instant) {
        if sent.is_empty() {
            return;
        }
        if self.is_below(percentile(sent, 0.5), MARGIN) {
            self.doubts = DOUBTS;
            self.trial = Some(now + LONG_TRIAL);
        }
        self.add(sent);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn speech(level: f32) -> Utterance {
        Utterance {
            audio: Vec::new(),
            level,
            voiced: LONG,
        }
    }

    fn learned(level: f32) -> Usual {
        Usual::new(vec![level; KEPT])
    }

    #[test]
    fn the_level_is_that_of_the_loud_syllables() {
        assert!((decibels(&[0.1; 512]) + 20.0).abs() < 0.01);
        assert_eq!(decibels(&[0.0; 512]), -100.0);
        let mut frames = [[-50.0; 4], [-30.0; 4]].concat();
        frames.push(-3.0);
        assert_eq!(level(&frames), -30.0);
        assert_eq!(level(&[-30.0]), -30.0);
    }

    #[test]
    fn nothing_is_skipped_before_enough_is_learned() {
        let now = Instant::now();
        let mut usual = Usual::new(vec![-30.0; ENOUGH - 1]);
        assert!(!usual.skips(&speech(-80.0), false, now));
        usual.learn(&[-30.0], now);
        assert!(usual.skips(&speech(-80.0), false, now));
    }

    #[test]
    fn only_far_quieter_speech_is_skipped() {
        let now = Instant::now();
        let mut usual = learned(-30.0);
        assert!(!usual.skips(&speech(-10.0), false, now));
        assert!(!usual.skips(&speech(-30.5 - MARGIN + 1.0), false, now));
        let quiet = speech(-30.5 - MARGIN);
        assert!(!usual.skips(&quiet, true, now));
        assert!(usual.skips(&quiet, false, now));
        assert!(usual.skips(&speech(-30.5 - MARGIN_IN_MESSAGE), true, now));
    }

    #[test]
    fn a_few_odd_messages_hardly_change_the_level() {
        let now = Instant::now();
        let mut usual = learned(-30.0);
        usual.learn(&[-60.0, -5.0, -60.0, f32::NAN], now);
        assert_eq!(usual.level(), Some(-30.0));
        usual.learn(&[-28.0; 100], now);
        assert_eq!(usual.levels(), [-28.0; KEPT]);
    }

    #[test]
    fn a_speaker_who_became_quieter_is_heard_again() {
        let now = Instant::now();
        let mut usual = learned(-20.0);
        for _ in 0..DOUBTS {
            assert!(usual.skips(&speech(-50.0), false, now));
        }
        assert!(!usual.skips(&speech(-50.0), false, now));
        // What is sent meanwhile becomes the usual level.
        let mut now = now;
        while usual.level() != Some(-50.0) {
            usual.learn(&[-50.0, -50.0], now);
            now += TRIAL * 2;
            assert!(!usual.skips(&speech(-50.0), false, now));
        }
        assert!(!usual.skips(&speech(-50.0), false, now + LONG_TRIAL));
    }

    #[test]
    fn a_distant_voice_is_heard_ever_less() {
        let start = Instant::now();
        let mut usual = learned(-20.0);
        let mut now = start;
        for doubts in [DOUBTS, DOUBTS * 2, MOST_DOUBTS, MOST_DOUBTS] {
            for _ in 0..doubts {
                assert!(usual.skips(&speech(-50.0), false, now));
            }
            assert!(!usual.skips(&speech(-50.0), false, now));
            // The speaker, as loud as ever, ends the trial.
            assert!(!usual.skips(&speech(-20.0), false, now));
            assert!(usual.skips(&speech(-50.0), false, now));
            assert!(!usual.skips(&speech(-20.0), false, now));
            now += TRIAL;
        }
    }

    #[test]
    fn short_noises_raise_no_doubts() {
        let mut usual = learned(-20.0);
        let click = Utterance {
            voiced: 2,
            ..speech(-50.0)
        };
        for _ in 0..MOST_DOUBTS * 2 {
            assert!(usual.skips(&click, false, Instant::now()));
        }
    }
}

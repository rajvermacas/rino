//! Tells from how a piece of speech ends whether the speaker sounds finished. Two opinions
//! count the same: that of a logistic regression on what Cohere's encoder makes of the last
//! second of their voice, learned from their own labelled recordings, and that of Smart Turn,
//! which knows many voices and hears all of the message. Without the recordings, there is none.

use crate::{
    audio::RATE,
    cohere::OnDemand,
    config, recordings,
    turn::{self, Turn},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{fs, io::Write, os::unix::fs::OpenOptionsExt, path::PathBuf};

/// The numbers mean something else in another model.
const MODEL: &str = "cohere-transcribe-2.0-nano-q4f16 and smart-turn-v3.2-cpu";
/// How many of the encoder's moments, 80 ms each, are looked at.
const MOMENTS: usize = 12;
/// How much it may learn from each example. Little, as there are far more numbers than
/// examples.
const TRUST: f32 = 1e-3;
const ROUNDS: usize = 1500;
const FOLDS: usize = 10;
/// Fewer examples of either kind teach nothing.
const ENOUGH: usize = 30;
/// This share of finished pieces may sound unfinished. Those are sent a bit later.
const MISTAKEN: f32 = 0.05;
/// How often it must rank a finished piece above an unfinished one. 0.5 is guessing.
const GOOD: f32 = 0.65;

#[derive(Serialize, Deserialize)]
pub struct Finish {
    model: String,
    regression: Regression,
    /// What the regression and Smart Turn usually say, so that both count the same.
    usual: [Usual; 2],
    /// Below this, the speaker sounds like they have more to say.
    limit: f32,
}

#[derive(Serialize, Deserialize)]
struct Regression {
    mean: Vec<f32>,
    spread: Vec<f32>,
    weights: Vec<f32>,
    bias: f32,
}

#[derive(Serialize, Deserialize)]
struct Usual {
    mean: f32,
    spread: f32,
}

struct Example {
    message: u64,
    is_finished: bool,
    ending: Vec<f32>,
    /// What Smart Turn says, as odds.
    turn: f32,
}

/// The mean of the encoder's numbers over the last second of the voice, without the silence
/// after it. `values` has `size` numbers for each moment of `audio`.
pub fn ending(values: &[f32], size: usize, audio: &[f32]) -> Vec<f32> {
    let moments = values.len() / size.max(1);
    if moments == 0 || audio.is_empty() {
        return Vec::new();
    }
    let end = (voice_end(audio) * moments).div_ceil(audio.len());
    let end = end.clamp(1, moments);
    let start = end.saturating_sub(MOMENTS);
    let mut mean = vec![0.0; size];
    for moment in values[start * size..end * size].chunks_exact(size) {
        for (sum, value) in mean.iter_mut().zip(moment) {
            *sum += value / (end - start) as f32;
        }
    }
    mean
}

/// What Smart Turn is given: the last of what was said before, and `audio` without most of the
/// silence after it, which would tell nothing about the voice.
pub fn until_the_end(before: &[f32], audio: &[f32]) -> Vec<f32> {
    let end = (voice_end(audio) + RATE / 5).min(audio.len());
    let room = turn::SAMPLES.saturating_sub(end);
    let before = &before[before.len().saturating_sub(room)..];
    [before, &audio[..end]].concat()
}

/// The sample at which the voice ends: where it is last well above the silence after it.
fn voice_end(audio: &[f32]) -> usize {
    const WINDOW: usize = RATE / 50;
    let level = |w: &[f32]| {
        let power = w.iter().map(|s| s * s).sum::<f32>() / w.len() as f32;
        10.0 * (power + 1e-10).log10()
    };
    let levels: Vec<f32> = audio
        .as_chunks::<WINDOW>()
        .0
        .iter()
        .map(|w| level(w))
        .collect();
    if levels.is_empty() {
        return audio.len();
    }
    let silence = share(&levels[levels.len().saturating_sub(20)..], 0.5);
    let voice = share(&levels, 0.95);
    let limit = silence + 0.4 * (voice - silence);
    let last = levels.iter().rposition(|l| *l > limit);
    last.map_or(audio.len(), |last| (last + 1) * WINDOW)
}

/// The value that this share of `values` is at most.
fn share(values: &[f32], share: f32) -> f32 {
    let mut sorted = values.to_vec();
    sorted.sort_by(f32::total_cmp);
    sorted[((sorted.len() - 1) as f32 * share).round() as usize]
}

fn path() -> Result<PathBuf> {
    Ok(config::data_dir()?.join("voice-finish.json"))
}

impl Finish {
    /// What was learned, if anything was.
    pub fn load() -> Option<Self> {
        let file = fs::read(path().ok()?).ok()?;
        let saved: Self = serde_json::from_slice(&file).ok()?;
        let Regression {
            mean,
            spread,
            weights,
            ..
        } = &saved.regression;
        let size = weights.len();
        let fits = saved.model == MODEL && mean.len() == size && spread.len() == size;
        fits.then_some(saved)
    }

    fn save(&self) -> Result<()> {
        let path = path()?;
        // Nobody else who uses this Mac may read it, and a crash can't leave half of it.
        let new = path.with_extension("new");
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&new)?;
        file.write_all(&serde_json::to_vec(self)?)?;
        Ok(fs::rename(new, path)?)
    }

    /// How finished it sounds, from 0 to 1. `turn` is Smart Turn's score. `None` if nothing
    /// was heard.
    pub fn score(&self, ending: &[f32], turn: f32) -> Option<f32> {
        let regression = self.regression.odds(ending)?;
        Some(together(&self.usual, [regression, odds(turn)]))
    }

    pub fn sounds_unfinished(&self, score: f32) -> bool {
        score < self.limit
    }
}

/// Both opinions as one score from 0 to 1.
fn together(usual: &[Usual; 2], opinions: [f32; 2]) -> f32 {
    let compared = usual.iter().zip(opinions);
    part(compared.map(|(u, o)| (o - u.mean) / u.spread).sum())
}

/// The share from 0 to 1 that these odds stand for.
fn part(odds: f32) -> f32 {
    1.0 / (1.0 + (-odds).exp())
}

/// The opposite of `part`. It can't be endless.
fn odds(part: f32) -> f32 {
    let part = part.clamp(1e-4, 1.0 - 1e-4);
    (part / (1.0 - part)).ln()
}

impl Usual {
    fn of(values: &[f32]) -> Self {
        let count = values.len().max(1) as f32;
        let mean = values.iter().sum::<f32>() / count;
        let spread = values.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / count;
        Self {
            mean,
            spread: spread.sqrt() + 1e-6,
        }
    }
}

impl Regression {
    /// Above 0 if it sounds finished. `None` if nothing was heard.
    fn odds(&self, ending: &[f32]) -> Option<f32> {
        if ending.is_empty() || ending.len() != self.weights.len() {
            return None;
        }
        let numbers = ending.iter().zip(&self.mean).zip(&self.spread);
        let sum: f32 = numbers
            .zip(&self.weights)
            .map(|(((value, mean), spread), weight)| (value - mean) / spread * weight)
            .sum();
        Some(sum + self.bias)
    }

    /// Both kinds count the same, however many examples there are of each.
    fn learn(examples: &[&Example]) -> Self {
        let count = examples.len() as f32;
        let size = examples.first().map_or(0, |e| e.ending.len());
        let finished = examples.iter().filter(|e| e.is_finished).count() as f32;
        // These add up to 1 over all examples.
        let share = |e: &Example| {
            let of_kind = if e.is_finished {
                finished
            } else {
                count - finished
            };
            0.5 / of_kind
        };
        let mut mean = vec![0.0; size];
        for e in examples {
            for (sum, value) in mean.iter_mut().zip(&e.ending) {
                *sum += value * share(e);
            }
        }
        let mut spread = vec![0.0; size];
        for e in examples {
            for ((sum, value), mean) in spread.iter_mut().zip(&e.ending).zip(&mean) {
                *sum += (value - mean).powi(2) * share(e);
            }
        }
        for s in &mut spread {
            *s = s.sqrt() + 1e-6;
        }
        let mut this = Self {
            weights: vec![0.0; size],
            mean,
            spread,
            bias: 0.0,
        };
        let trust = TRUST * count;
        // The steepest the curve can be, as each example has `size` numbers of about 1.
        let step = 1.0 / (1.0 + trust * size as f32 / 4.0);
        for _ in 0..ROUNDS {
            let mut slope = this.weights.clone();
            let mut tilt = 0.0;
            for e in examples {
                let score = this.odds(&e.ending).map_or(0.5, part);
                let wanted = if e.is_finished { 1.0 } else { 0.0 };
                let miss = share(e) * (score - wanted);
                tilt += miss;
                let numbers = e.ending.iter().zip(&this.mean).zip(&this.spread);
                for (sum, ((value, mean), spread)) in slope.iter_mut().zip(numbers) {
                    *sum += trust * miss * (value - mean) / spread;
                }
            }
            for (weight, slope) in this.weights.iter_mut().zip(&slope) {
                *weight -= step * slope;
            }
            // It is only one number, so it can take bigger steps.
            this.bias -= tilt * 4.0;
        }
        this
    }
}

/// The odds for each example by a model that knows no pause of the same message.
fn odds_when_new(examples: &[Example]) -> Vec<f32> {
    let mut messages: Vec<u64> = examples.iter().map(|e| e.message).collect();
    messages.sort_unstable();
    messages.dedup();
    let fold = |e: &Example| messages.partition_point(|m| *m < e.message) % FOLDS;
    let mut scores = vec![0.0; examples.len()];
    for now in 0..FOLDS {
        let known: Vec<_> = examples.iter().filter(|e| fold(e) != now).collect();
        let model = Regression::learn(&known);
        for (score, e) in scores.iter_mut().zip(examples) {
            if fold(e) == now {
                *score = model.odds(&e.ending).unwrap_or(0.0);
            }
        }
    }
    scores
}

/// The scores of the finished examples, and of the others.
fn by_kind(examples: &[Example], scores: &[f32]) -> (Vec<f32>, Vec<f32>) {
    let (finished, more): (Vec<_>, Vec<_>) = examples
        .iter()
        .zip(scores)
        .partition(|(e, _)| e.is_finished);
    let scores = |all: Vec<(&Example, &f32)>| all.into_iter().map(|(_, s)| *s).collect();
    (scores(finished), scores(more))
}

/// How often a finished piece scores higher than an unfinished one.
fn ranking(finished: &[f32], more: &[f32]) -> f32 {
    let wins = finished.iter().flat_map(|f| {
        more.iter().map(move |m| match f.total_cmp(m) {
            std::cmp::Ordering::Greater => 1.0,
            std::cmp::Ordering::Equal => 0.5,
            std::cmp::Ordering::Less => 0.0,
        })
    });
    wins.sum::<f32>() / (finished.len() * more.len()).max(1) as f32
}

#[derive(Deserialize)]
struct Label {
    file: String,
    message: u64,
    pause: u64,
    meant: String,
    /// What a person should look at first, if anything.
    check: String,
    language: String,
}

/// What was said in the message before this pause's piece.
fn before(label: &Label) -> Vec<f32> {
    let pieces = recordings::of(label.message);
    let names = pieces.iter().filter_map(|p| p.file_stem()?.to_str());
    let is_before = |name: &&str| {
        let pause = name.split('-').nth(1).and_then(|p| p.parse().ok());
        pause.is_some_and(|pause: u64| pause < label.pause)
    };
    let earlier = names.filter(is_before);
    earlier
        .filter_map(|name| recordings::read(name).ok())
        .flatten()
        .collect()
}

/// Learns from the labels that `scripts/label_recordings.py` wrote, and says how well it
/// went. Saves it only if it is good enough to be of use.
pub fn learn_from_recordings() -> Result<String> {
    let labels = config::data_dir()?.join("recordings-labels.json");
    let labels = fs::read(&labels)
        .with_context(|| format!("reading {}; label the recordings first", labels.display()))?;
    let labels: Vec<Label> = serde_json::from_slice(&labels)?;
    let cohere = OnDemand::default();
    let smart_turn = Turn::new()?;
    let mut examples = Vec::new();
    for label in labels {
        let is_finished = match label.meant.as_str() {
            "finished" => true,
            "more-to-come" => false,
            _ => continue,
        };
        // Cohere doesn't hear Hindi.
        if !label.check.is_empty() || label.language != "English" {
            continue;
        }
        let Ok(audio) = recordings::read(&label.file) else {
            continue;
        };
        let (_, ending) = cohere.transcribe(&audio)?;
        if !ending.is_empty() {
            examples.push(Example {
                message: label.message,
                is_finished,
                ending,
                turn: odds(smart_turn.score(&until_the_end(&before(&label), &audio))?),
            });
        }
    }
    let finished = examples.iter().filter(|e| e.is_finished).count();
    let more = examples.len() - finished;
    ensure!(
        finished >= ENOUGH && more >= ENOUGH,
        "only {finished} finished and {more} unfinished pauses; {ENOUGH} of each are needed"
    );
    let regression = odds_when_new(&examples);
    let turn: Vec<f32> = examples.iter().map(|e| e.turn).collect();
    let usual = [Usual::of(&regression), Usual::of(&turn)];
    let both = regression.iter().zip(&turn);
    let scores: Vec<f32> = both.map(|(r, t)| together(&usual, [*r, *t])).collect();
    let alone = |scores: &[f32]| {
        let (finished, more) = by_kind(&examples, scores);
        ranking(&finished, &more) * 100.0
    };
    let (finished, more) = by_kind(&examples, &scores);
    let good = ranking(&finished, &more);
    let limit = share(&finished, MISTAKEN);
    let below = |scores: &[f32]| scores.iter().filter(|s| **s < limit).count();
    let report = format!(
        "{} finished and {} unfinished pauses, each judged without knowing its message\n\
         ranked right: {:.0}% (guessing: 50%; the classifier alone {:.0}%, Smart Turn alone {:.0}%)\n\
         sounds unfinished below {limit:.2}: {} of {} unfinished, and wrongly {} of {} finished",
        finished.len(),
        more.len(),
        good * 100.0,
        alone(&regression),
        alone(&turn),
        below(&more),
        more.len(),
        below(&finished),
        finished.len(),
    );
    ensure!(
        good >= GOOD,
        "{report}\nNot good enough, so nothing was changed"
    );
    Finish {
        model: MODEL.into(),
        regression: Regression::learn(&examples.iter().collect::<Vec<_>>()),
        usual,
        limit,
    }
    .save()?;
    Ok(format!("{report}\nSaved. Rino uses it after a restart."))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Number 3 is higher in finished ones, if it `shows`. The others are noise.
    fn examples(shows: bool) -> Vec<Example> {
        let mut seed = 7u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 16) as f32 / 65_536.0 - 0.5
        };
        let example = |i: u64| {
            let is_finished = i.is_multiple_of(3);
            let mut ending: Vec<f32> = (0..40).map(|_| noise()).collect();
            if shows && is_finished {
                ending[3] += 1.5;
            }
            Example {
                message: i / 2,
                is_finished,
                ending,
                turn: 0.0,
            }
        };
        (0..150).map(example).collect()
    }

    fn ranking_of(examples: &[Example]) -> f32 {
        let (finished, more) = by_kind(examples, &odds_when_new(examples));
        ranking(&finished, &more)
    }

    #[test]
    fn finds_what_shows_it_and_nothing_in_noise() {
        assert!(ranking_of(&examples(true)) > 0.85);
        assert!(ranking_of(&examples(false)) < GOOD);
    }

    #[test]
    fn looks_only_at_the_end_of_the_voice() {
        let tone = (0..RATE * 2).map(|i| (i as f32 * 0.3).sin() * 0.3);
        let audio: Vec<f32> = tone.chain(vec![0.0; RATE]).collect();
        let end = voice_end(&audio);
        assert!(end.abs_diff(RATE * 2) <= RATE / 50, "{end}");
        // One number for each of 30 moments: only 8 to 19 are the last of the voice.
        let values: Vec<f32> = (0..30).map(|i| i as f32).collect();
        let mean = ending(&values, 1, &audio);
        assert!((mean[0] - 13.5).abs() < 0.01, "{mean:?}");
    }

    #[test]
    fn both_opinions_count_the_same() {
        let usual = || Usual {
            mean: 1.0,
            spread: 2.0,
        };
        let usual = [usual(), usual()];
        assert_eq!(together(&usual, [3.0, -1.0]), 0.5);
        assert!(together(&usual, [3.0, 1.0]) > 0.7);
        assert!((odds(part(1.5)) - 1.5).abs() < 0.01);
        assert!(odds(0.0).is_finite() && odds(1.0).is_finite());
    }

    #[test]
    fn smart_turn_hears_the_last_of_the_message() {
        let tone = |seconds| (0..RATE * seconds).map(|i| (i as f32 * 0.3).sin() * 0.3);
        let audio: Vec<f32> = tone(2).chain(vec![0.0; RATE]).collect();
        let heard = until_the_end(&vec![0.7; RATE * 20], &audio);
        assert_eq!(heard.len(), turn::SAMPLES);
        assert_eq!(heard[0], 0.7);
        assert!(until_the_end(&[], &audio).len().abs_diff(RATE * 11 / 5) <= RATE / 50);
    }
}

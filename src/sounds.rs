//! Tells sounds such as clearing one's throat from short words, by comparing them with
//! examples that the speaker recorded.

use crate::config;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// The model that the examples were made with. Another one hears differently.
const MODEL: &str = "cohere-transcribe-2.0-nano-q4f16";
/// With fewer examples of either kind, nothing is taken for a sound.
const ENOUGH: usize = 5;
/// The newest examples of each kind that are kept.
const KEPT: usize = 100;
/// How many of the most similar examples of each kind count.
const NEAREST: usize = 3;
/// How much more like a sound than any known word something must be.
const MARGIN: f32 = 0.05;

/// What the model made of a sound or a word, in numbers.
pub type Print = Vec<f32>;

#[derive(Clone, Serialize, Deserialize)]
pub struct Example {
    pub is_word: bool,
    pub print: Print,
}

#[derive(Default, Serialize, Deserialize)]
pub struct Sounds {
    model: String,
    examples: Vec<Example>,
    /// Anything above this is a sound.
    #[serde(skip)]
    limit: f32,
}

/// How many examples would be told right if they were new.
#[derive(Debug, PartialEq, Eq)]
pub struct Told {
    pub sounds: (usize, usize),
    pub words: (usize, usize),
}

fn path() -> Result<PathBuf> {
    Ok(config::data_dir()?.join("sounds.json"))
}

impl Sounds {
    /// What was learned before, or nothing.
    pub fn load() -> Self {
        let file = path().and_then(|path| Ok(std::fs::read(path)?));
        let saved = file
            .ok()
            .and_then(|f| serde_json::from_slice::<Self>(&f).ok());
        let saved = saved.filter(|s| s.model == MODEL).unwrap_or_default();
        Self::new(saved.examples)
    }

    fn new(examples: Vec<Example>) -> Self {
        let mut sounds = Self {
            model: MODEL.into(),
            examples,
            limit: 0.0,
        };
        // No word that is known may be lost, also if it is a little like a sound.
        let words = sounds.scores_when_new().filter(|(is_word, _)| *is_word);
        sounds.limit = words.map(|(_, s)| s + MARGIN).fold(0.0, f32::max);
        sounds
    }

    /// Adds examples to those from earlier times, and keeps them for the next start.
    pub fn learn(&mut self, new: Vec<Example>) -> Result<()> {
        let mut all = std::mem::take(&mut self.examples);
        all.extend(new);
        for is_word in [true, false] {
            let extra = all.iter().filter(|e| e.is_word == is_word).count();
            let mut extra = extra.saturating_sub(KEPT);
            all.retain(|e| {
                let is_old = e.is_word == is_word && extra > 0;
                extra -= usize::from(is_old);
                !is_old
            });
        }
        *self = Self::new(all);
        let path = path()?;
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        Ok(std::fs::write(path, serde_json::to_vec(self)?)?)
    }

    /// Whether there is enough to compare with.
    pub fn is_ready(&self) -> bool {
        let words = self.examples.iter().filter(|e| e.is_word).count();
        words >= ENOUGH && self.examples.len() - words >= ENOUGH
    }

    /// Whether this is a sound without words.
    pub fn has(&self, print: &Print) -> bool {
        self.is_ready() && score(print, &self.examples, None) > self.limit
    }

    pub fn check(&self) -> Told {
        let mut result = Told {
            sounds: (0, 0),
            words: (0, 0),
        };
        for (is_word, score) in self.scores_when_new() {
            let of = if is_word {
                &mut result.words
            } else {
                &mut result.sounds
            };
            of.0 += usize::from((score > self.limit) != is_word);
            of.1 += 1;
        }
        result
    }

    /// The score of each example next to all others, and whether it is a word.
    fn scores_when_new(&self) -> impl Iterator<Item = (bool, f32)> {
        let examples = self.examples.iter().enumerate();
        examples.map(|(i, e)| (e.is_word, score(&e.print, &self.examples, Some(i))))
    }
}

/// How much more `print` is like the sounds than like the words, without the example
/// `except`.
fn score(print: &Print, examples: &[Example], except: Option<usize>) -> f32 {
    let others = examples.iter().enumerate();
    let others: Vec<&Example> = others
        .filter(|(i, e)| Some(*i) != except && e.print.len() == print.len())
        .map(|(_, e)| e)
        .collect();
    if others.is_empty() {
        return 0.0;
    }
    // What all have in common says nothing.
    let mut common = vec![0.0; print.len()];
    for example in &others {
        for (sum, value) in common.iter_mut().zip(&example.print) {
            *sum += value / others.len() as f32;
        }
    }
    let likeness = |other: &Print| {
        let (mut both, mut a, mut b) = (0.0, 0.0, 0.0);
        for ((x, y), c) in print.iter().zip(other).zip(&common) {
            let (x, y) = (x - c, y - c);
            both += x * y;
            a += x * x;
            b += y * y;
        }
        both / (a * b).sqrt().max(f32::MIN_POSITIVE)
    };
    let nearest = |is_word: bool| {
        let of_kind = others.iter().filter(|e| e.is_word == is_word);
        let mut all: Vec<f32> = of_kind.map(|e| likeness(&e.print)).collect();
        all.sort_by(|a, b| b.total_cmp(a));
        all.truncate(NEAREST);
        all.iter().sum::<f32>() / all.len().max(1) as f32
    };
    nearest(false) - nearest(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn examples(is_word: bool, count: usize) -> Vec<Example> {
        let print = |i: usize| {
            let (a, b) = if is_word { (1.0, 0.0) } else { (0.0, 1.0) };
            vec![a, b, 5.0, i as f32 * 0.01]
        };
        let example = |i| Example {
            is_word,
            print: print(i),
        };
        (0..count).map(example).collect()
    }

    #[test]
    fn tells_sounds_from_words() {
        let sounds = Sounds::new([examples(true, 6), examples(false, 6)].concat());
        assert!(sounds.has(&vec![0.1, 0.9, 5.0, 0.0]));
        assert!(!sounds.has(&vec![0.9, 0.1, 5.0, 0.0]));
        let all_right = Told {
            sounds: (6, 6),
            words: (6, 6),
        };
        assert_eq!(sounds.check(), all_right);
    }

    #[test]
    fn takes_nothing_for_a_sound_before_it_knows_enough() {
        let sounds = Sounds::new([examples(true, 6), examples(false, 4)].concat());
        assert!(!sounds.has(&vec![0.0, 1.0, 5.0, 0.0]));
        assert!(!Sounds::default().has(&vec![1.0]));
    }

    #[test]
    fn a_word_that_is_like_a_sound_is_never_lost() {
        let odd = Example {
            is_word: true,
            print: vec![0.2, 0.8, 5.0, 0.0],
        };
        let sounds = Sounds::new([examples(true, 6), examples(false, 6), vec![odd]].concat());
        let words = sounds.check().words;
        assert_eq!(words.0, words.1);
    }
}

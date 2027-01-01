//! Asks the speaker for sounds to ignore and for short words, one at a time, and learns
//! to tell them apart.

use crate::{
    config::Config,
    hex::Hex,
    macos::hud::{self, Click, View},
    sounds::Example,
    speech::Recognizer,
    vad::Silero,
    wake::Listener,
};
use anyhow::Result;
use std::time::{Duration, Instant};

const SOUNDS: [&str; 14] = [
    "Clear your throat",
    "Clear your throat again, louder",
    "Cough",
    "Say “mm-hmm”",
    "Say “hmm”, as if thinking",
    "Say “uh”",
    "Clear your throat quietly",
    "Sigh",
    "Cough twice",
    "Say “mm-hmm” again",
    "Laugh briefly",
    "Yawn",
    "Hum a few notes",
    "Make any other sound that Rino mistakes for words",
];
/// Not what Rino listens for: they only show how this speaker's short words sound.
const WORDS: [&str; 10] = [
    "Yes",
    "No",
    "Okay",
    "Thank you",
    "Yeah",
    "Done",
    "Stop",
    "Continue",
    "Go ahead",
    "Merge it",
];
/// A sound that isn't noticed in this time does no harm either.
const PATIENCE: Duration = Duration::from_secs(8);
/// A cough may have a second part.
const REST: Duration = Duration::from_millis(1200);

/// Returns what to tell the speaker.
pub async fn teach(
    config: &Config,
    hex: &Hex,
    recognizer: &Recognizer,
    vad: &mut Silero,
) -> Result<String> {
    let mut listener = Listener::open(config, hex, Some(recognizer), vad)?;
    let mut examples = Vec::new();
    // Mixed, so that the speaker's tone doesn't tell them apart.
    let mut asked: Vec<(&str, bool)> = Vec::new();
    for i in 0..SOUNDS.len().max(WORDS.len()) {
        asked.extend(SOUNDS.get(i).map(|s| (*s, false)));
        asked.extend(WORDS.get(i).map(|w| (*w, true)));
    }
    hud::take_click();
    for (i, (what, is_word)) in asked.iter().enumerate() {
        hud::show(View {
            status: format!("Your sounds · {} of {}", i + 1, asked.len()),
            is_live: true,
            text: if *is_word {
                format!("Say “{what}”")
            } else {
                (*what).to_owned()
            },
            why: "Rino goes on by itself once it has heard you.".into(),
            choices: vec!["Skip".into()],
            cancel: "Stop",
            is_notice: true,
            ..View::default()
        });
        let started = Instant::now();
        let mut heard_at = None;
        loop {
            match hud::take_click() {
                Some(Click::Cancel) => return Ok("Stopped. Nothing was changed.".into()),
                Some(_) => break,
                None => {}
            }
            if let Some(speech) = listener.next_utterance().await? {
                // Somebody spoke instead of making the sound.
                let is_mix_up = !is_word && !recognizer.draft(&speech)?.is_empty();
                if !is_mix_up {
                    examples.push(Example {
                        is_word: *is_word,
                        print: recognizer.print(&speech)?,
                    });
                    heard_at = Some(Instant::now());
                }
            }
            let is_busy = listener.is_hearing_speech();
            let is_over = heard_at.is_some_and(|at| *is_word || at.elapsed() > REST);
            let is_silent = !is_word && heard_at.is_none() && started.elapsed() > PATIENCE;
            if !is_busy && (is_over || is_silent) {
                break;
            }
        }
    }
    let told = recognizer.learn(examples)?;
    tracing::info!("learned the speaker's sounds: {told:?}");
    let ((sounds, all_sounds), (words, all_words)) = (told.sounds, told.words);
    Ok(format!(
        "Rino now tells apart {sounds} of {all_sounds} sounds and {words} of {all_words} words."
    ))
}

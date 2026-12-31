//! Asks a small model on this Mac whether the speaker's last words mean "that
//! was all, send it", for wordings that the rules don't know.

use crate::request;
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Command, Stdio},
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::{Duration, Instant},
};

const SCRIPT: &str = include_str!("judge.py");
/// A check takes about 40 ms. After this long, Rino goes on listening.
const PATIENCE: Duration = Duration::from_millis(400);
/// Sending too early is worse than having to press Send, so be quite sure.
const MIN_PROBABILITY: f64 = 0.7;
const MAX_WORDS: usize = 8;
/// With one of these, words like "done" and "send" are part of the message:
/// "once you are done, commit", "don't send it".
const PART_OF_MESSAGE: &[&str] = &[
    "when", "once", "after", "before", "until", "if", "not", "don't", "dont", "never", "mat",
    "nahi", "jab", "agar",
];

pub struct Judge {
    requests: Sender<String>,
    replies: Receiver<Value>,
    asked: Cell<u64>,
    answered: Cell<u64>,
}

impl Judge {
    /// Starts the model in `folder`, which holds `venv` with the jev-style package
    /// and `model` with the weights. `None` if they aren't there.
    pub fn start(folder: &Path) -> Option<Self> {
        let (python, model) = (folder.join("venv/bin/python"), folder.join("model"));
        if !python.exists() || !model.exists() {
            tracing::info!("no closing-remark model in {}", folder.display());
            return None;
        }
        let (requests, to_model) = mpsc::channel();
        let (from_model, replies) = mpsc::channel();
        thread::spawn(move || {
            if let Err(e) = serve(&python, &model, &to_model, &from_model) {
                tracing::warn!("closing-remark model stopped: {e:#}");
            }
        });
        Some(Self {
            requests,
            replies,
            asked: Cell::new(0),
            answered: Cell::new(0),
        })
    }

    /// The text before the remark that the message is finished, if it ends with
    /// one. "Okay, that's it from me. Thanks, go for it." is two.
    pub fn strip<'a>(&self, text: &'a str) -> Option<&'a str> {
        let mut rest = None;
        while let Some(shorter) = Some(rest.unwrap_or(text))
            .filter(|t| self.is_finished(t))
            .and_then(before_remark)
        {
            rest = Some(shorter);
        }
        rest
    }

    fn is_finished(&self, text: &str) -> bool {
        let Some(tail) = worth_asking(text) else {
            return false;
        };
        while let Ok(reply) = self.replies.try_recv() {
            self.note(&reply);
        }
        // Still busy with an earlier one, so it would only add delay.
        if self.answered.get() < self.asked.get() {
            return false;
        }
        let id = self.asked.get() + 1;
        if self.requests.send(request(id, &tail)).is_err() {
            return false;
        }
        self.asked.set(id);
        let started = Instant::now();
        let Ok(reply) = self.replies.recv_timeout(PATIENCE) else {
            return false;
        };
        self.note(&reply);
        let probability = reply["answers"]["ending"]["probabilities"]["send"].as_f64();
        tracing::info!(
            "finished? {:.2} in {} ms",
            probability.unwrap_or(0.0),
            started.elapsed().as_millis()
        );
        probability.is_some_and(|p| p >= MIN_PROBABILITY)
    }

    fn note(&self, reply: &Value) {
        if let Some(id) = reply["id"].as_u64() {
            self.answered.set(id);
        }
        if let Some(error) = reply["error"].as_str() {
            tracing::warn!("closing-remark model: {error}");
        }
    }
}

/// Runs the model until Rino drops its end. The model then ends too, as it does
/// if Rino is killed, because its stdin closes.
fn serve(
    python: &Path,
    model: &Path,
    requests: &Receiver<String>,
    replies: &Sender<Value>,
) -> Result<()> {
    let mut child = Command::new(python)
        .args(["-I", "-c", SCRIPT])
        .arg(model)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut input = child.stdin.take().context("no stdin")?;
    let mut output = BufReader::new(child.stdout.take().context("no stdout")?);
    let result = requests.iter().try_for_each(|request| {
        writeln!(input, "{request}")?;
        let mut line = String::new();
        output.read_line(&mut line)?;
        let reply = serde_json::from_str(&line).context("no reply")?;
        // An error only means that Rino is ending.
        let _ = replies.send(reply);
        Ok(())
    });
    drop(input);
    child.wait()?;
    result
}

fn request(id: u64, tail: &str) -> String {
    json!({"id": id, "body": {
        "state": {"dictation": tail},
        "questions": {"ending": {
            "type": "choice",
            "instructions": "Someone dictates a message to an assistant by voice. Words may be \
                             misheard. Do the last words tell the dictation app that the message \
                             is finished and should be sent now, or are they part of the message \
                             itself?",
            "criteria": {
                "send": "The last words are a closing remark: the speaker says they are done, or \
                         asks to send the message now, possibly misheard, such as 'yeh dan' for \
                         'yeah done'.",
                "keep": "The last words belong to the message, or the speaker has not finished.",
            },
        }},
    }})
    .to_string()
}

/// `text` without its last sentence. If that opens with more than an "okay,", as
/// in "make it blue, that should do it", only the part after the comma goes.
fn before_remark(text: &str) -> Option<&str> {
    let body = text.trim_end_matches(|c: char| !c.is_alphanumeric());
    let start = body.rfind(is_end).map_or(0, |i| {
        i + body[i..].chars().next().map_or(0, char::len_utf8)
    });
    let cut = body[start..]
        .rfind(',')
        .map(|i| start + i)
        .filter(|&i| !request::is_filler(&body[start..i]))
        .unwrap_or(start);
    let rest = text[..cut].trim_end();
    (!rest.is_empty()).then_some(rest)
}

fn is_end(c: char) -> bool {
    matches!(c, '.' | '!' | '?' | '…' | '।')
}

/// The last two sentences, if the last one could be a closing remark. It must
/// be short and follow something to send.
fn worth_asking(text: &str) -> Option<String> {
    let text = text.trim();
    if text.ends_with(['?', ',']) {
        return None;
    }
    let sentences: Vec<&str> = text
        .split_inclusive(is_end)
        .map(str::trim)
        .filter(|s| s.contains(char::is_alphanumeric))
        .collect();
    let [.., before, last] = sentences.as_slice() else {
        return None;
    };
    let is_part = |word: &str| {
        let word = word.replace('’', "'").to_lowercase();
        PART_OF_MESSAGE.contains(&word.trim_matches(|c: char| !c.is_alphanumeric()))
    };
    let mut words = last.split_whitespace();
    (words.clone().count() <= MAX_WORDS && !words.any(is_part)).then(|| format!("{before} {last}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_short_last_sentence_after_another_is_worth_asking_about() {
        assert_eq!(
            worth_asking("Hi. Fix the bug. Okay, that should do it.").as_deref(),
            Some("Fix the bug. Okay, that should do it.")
        );
        for text in [
            "",
            "Okay, that should do it.",
            "Fix the bug. Is it done?",
            "Fix the bug. Once you are done, commit and push.",
            "Fix the bug. Don’t send it.",
            "Fix the bug. Abhi mat bhejo.",
            "Fix the bug. Then tell me what you changed and why you did it that way.",
        ] {
            assert_eq!(worth_asking(text), None, "{text}");
        }
    }

    #[test]
    fn only_the_remark_is_cut() {
        for (text, rest) in [
            ("Fix the bug. Okay, that should do it.", "Fix the bug."),
            ("Fix the bug. That's it from me", "Fix the bug."),
            (
                "Open it. Make it blue, that should do it.",
                "Open it. Make it blue",
            ),
            ("Is it ok? Go for it…", "Is it ok?"),
        ] {
            assert_eq!(before_remark(text), Some(rest), "{text}");
        }
        assert_eq!(before_remark("Go for it."), None);
    }

    #[test]
    #[ignore = "needs the model"]
    fn model_recognises_closing_remarks() {
        let judge = Judge::start(&crate::config::data_dir().unwrap().join("jev-style")).unwrap();
        thread::sleep(Duration::from_secs(4));
        for remark in [
            "Yeah, my message is complete.",
            "That's everything from my side.",
        ] {
            let text = format!("Fix the parser bug. {remark}");
            assert_eq!(judge.strip(&text), Some("Fix the parser bug."), "{text}");
        }
        assert_eq!(
            judge.strip("Fix the parser bug. Then update the callers."),
            None
        );
    }
}

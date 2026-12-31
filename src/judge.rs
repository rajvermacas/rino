//! A small model on this Mac. It says whether the speaker's last words mean "that
//! was all, send it", and answers the router's questions.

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
const MIN_PROBABILITY: f64 = 0.6;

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
        let Some((before, last)) = last_two(text) else {
            return false;
        };
        let started = Instant::now();
        // The first knows better what is part of the message, the second which
        // wordings and mishearings are remarks.
        let whole = json!({"dictation": format!("{before} {last}")});
        let whole = self.probability(&whole, &ending_in_context(), "send");
        let alone = self.probability(&json!({"last_words": last}), &ending_alone(), "send");
        let (Some(whole), Some(alone)) = (whole, alone) else {
            return false;
        };
        let elapsed = started.elapsed().as_millis();
        tracing::info!("finished? {whole:.2} and {alone:.2} in {elapsed} ms");
        (whole + alone) / 2.0 >= MIN_PROBABILITY
    }

    /// How likely `option` is the answer to `question`. `None` if the model is
    /// starting, busy or gone.
    fn probability(&self, state: &Value, question: &Value, option: &str) -> Option<f64> {
        let answers = self.ask(state, &json!({"q": question}), PATIENCE)?;
        answers["q"]["probabilities"][option].as_f64()
    }

    /// The model's answers to `questions` about `state`.
    pub fn ask(&self, state: &Value, questions: &Value, patience: Duration) -> Option<Value> {
        while let Ok(reply) = self.replies.try_recv() {
            self.note(&reply);
        }
        // Still busy with an earlier one, so it would only add delay.
        if self.answered.get() < self.asked.get() {
            return None;
        }
        let id = self.asked.get() + 1;
        let request = json!({"id": id, "body": {"state": state, "questions": questions}});
        self.requests.send(request.to_string()).ok()?;
        self.asked.set(id);
        let mut reply = self.replies.recv_timeout(patience).ok()?;
        self.note(&reply);
        Some(reply["answers"].take()).filter(|a| !a.is_null())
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

fn ending_in_context() -> Value {
    json!({
        "type": "choice",
        "instructions": "Someone dictates a message to an assistant by voice. Words may be \
                         misheard. Do the last words tell the dictation app that the message is \
                         finished and should be sent now, or are they part of the message itself?",
        "criteria": {
            "send": "The last words are a closing remark: the speaker says they are done, or \
                     asks to send the message now, possibly misheard, such as 'yeh dan' for \
                     'yeah done'.",
            "keep": "The last words belong to the message, or the speaker has not finished.",
        },
    })
}

fn ending_alone() -> Value {
    json!({
        "type": "choice",
        "instructions": "Someone dictates a message to an assistant by voice. Are the last words \
                         a closing remark to the dictation app, or part of the message?",
        "criteria": {
            "send": "A closing remark, in English or Hindi: 'yeah done', 'yes, it's done', 'send \
                     it now', 'the prompt is completed', 'end of prompt', 'I have completed the \
                     prompt', 'that's all', 'go ahead and submit', 'ab bhej do', 'ho gaya'. It \
                     may be misheard: 'yeh dan', 'yes, one', 'sell it now', 'send the pront'.",
            "keep": "Part of the message: a request, question or fact, even if it mentions \
                     sending or being done, such as 'don't send it', 'is it done?', 'once you are \
                     done, commit it', 'send it to Dana', or thinking aloud, such as 'let me \
                     think'.",
        },
    })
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

/// The last two sentences. Without an earlier one there is nothing to send.
fn last_two(text: &str) -> Option<(&str, &str)> {
    let sentences: Vec<&str> = text
        .split_inclusive(is_end)
        .map(str::trim)
        .filter(|s| s.contains(char::is_alphanumeric))
        .collect();
    let [.., before, last] = sentences.as_slice() else {
        return None;
    };
    Some((before, last))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_remark_must_follow_something_to_send() {
        assert_eq!(
            last_two("Hi. Fix the bug. Is it done?"),
            Some(("Fix the bug.", "Is it done?"))
        );
        for text in ["", "Okay, that should do it."] {
            assert_eq!(last_two(text), None, "{text}");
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
        let text = "Fix the parser bug. Yeah, my message is complete.";
        assert_eq!(judge.strip(text), Some("Fix the parser bug."));
        assert_eq!(
            judge.strip("Fix the parser bug. Then update the callers."),
            None
        );
    }
}

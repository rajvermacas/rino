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
/// Mean probabilities from which Rino asks whether to send, and sends.
const ASK_FROM: f64 = 0.55;
const SEND_FROM: f64 = 0.65;
/// Closing remarks are short. A longer sentence more likely quotes one.
const MAX_WORDS: usize = 6;
const MAX_ANSWER_WORDS: usize = 4;
/// How many sentences before the last one the model sees.
const CONTEXT: usize = 5;

/// A closing remark at the end of a text.
pub struct Remark<'a> {
    pub before: &'a str,
    /// If not, the speaker should be asked.
    pub is_sure: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    No,
    Unsure,
    Yes,
}

fn verdict(score: f64, last: &str) -> Verdict {
    if score < ASK_FROM {
        Verdict::No
    } else if score < SEND_FROM || last.split_whitespace().count() > MAX_WORDS {
        Verdict::Unsure
    } else {
        Verdict::Yes
    }
}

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
    pub fn strip<'a>(&self, text: &'a str) -> Option<Remark<'a>> {
        let verdict = self.is_finished(text);
        let mut rest = before_remark(text).filter(|_| verdict != Verdict::No)?;
        if verdict == Verdict::Yes {
            while let Some(shorter) = Some(rest)
                .filter(|t| self.is_finished(t) == Verdict::Yes)
                .and_then(before_remark)
            {
                rest = shorter;
            }
        }
        Some(Remark {
            before: rest,
            is_sure: verdict == Verdict::Yes,
        })
    }

    fn is_finished(&self, text: &str) -> Verdict {
        let Some((all, last)) = last_sentences(text) else {
            return Verdict::No;
        };
        let started = Instant::now();
        // The first two know better what is part of the message, the third which
        // wordings and mishearings are remarks.
        let questions = json!({"a": ending_in_context(), "b": ending_or_talk()});
        let Some(answers) = self.ask(&json!({"dictation": all}), &questions, PATIENCE) else {
            return Verdict::No;
        };
        let send = |q: &str| answers[q]["probabilities"]["send"].as_f64().unwrap_or(0.0);
        let in_context = send("a") + send("b");
        // Not even a certain third answer could change this.
        let is_hopeless = in_context + 1.0 < 3.0 * ASK_FROM;
        let alone = if is_hopeless {
            0.0
        } else {
            self.probability(&json!({"last_words": last}), &ending_alone(), "send")
                .unwrap_or(0.0)
        };
        let score = (in_context + alone) / 3.0;
        let verdict = verdict(score, last);
        let elapsed = started.elapsed().as_millis();
        tracing::info!("finished? {verdict:?}, {score:.2} in {elapsed} ms");
        verdict
    }

    /// Which of the numbered `choices` the speaker picks by saying `said`.
    pub fn picked(&self, said: &str, choices: &[String]) -> Option<usize> {
        // Longer than an answer, it is the next message.
        if said.split_whitespace().count() > MAX_ANSWER_WORDS {
            return None;
        }
        const POSITIONS: [&str; 5] = [
            "'first', 'one', 'pehla'",
            "'second', 'two', 'doosra'",
            "'third', 'three', 'teesra'",
            "'fourth', 'four', 'chautha'",
            "'fifth', 'five', 'paanchva'",
        ];
        let mut options = serde_json::Map::new();
        for (i, (name, position)) in choices.iter().zip(POSITIONS).enumerate() {
            let is_last = i + 1 == choices.len();
            let last = if is_last { " or 'last'" } else { "" };
            let text = format!("They say {position}{last}, or name this: {name}");
            options.insert(format!("n{}", i + 1), text.into());
        }
        options.insert(
            "none".into(),
            "Something else: a question, a thought or a new message".into(),
        );
        let question = json!({
            "type": "choice",
            "instructions": "The speaker sees a numbered list and is asked which one. Which one \
                             does the answer pick?",
            "criteria": options,
        });
        let answers = self.ask(&json!({"answer": said}), &json!({"q": question}), PATIENCE)?;
        let choice = answers["q"]["choice"].as_str()?;
        let is_sure = answers["q"]["probabilities"][choice].as_f64()? >= 0.4;
        let number: usize = choice.strip_prefix('n')?.parse().ok()?;
        (is_sure && number <= choices.len()).then(|| number - 1)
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
                     asks to send the message now, \
                     such as 'send it', possibly misheard, such as 'yeh dan' for \
                     'yeah done'.",
            "keep": "The last words belong to the message, or the speaker has not finished.",
        },
    })
}

fn ending_or_talk() -> Value {
    json!({
        "type": "choice",
        "instructions": "Someone dictates a message to an assistant by voice. Does the speaker \
                         use the last words to end the dictation, or do the last words say \
                         something in the message?",
        "criteria": {
            "send": "Used to end the dictation: the last words stand alone and only say that the \
                     speaker is done or that the message should be sent, such as 'yeah done', \
                     'send it', 'send it now', 'send the \
                     prompt', 'the prompt is completed', 'ab bhej do', or misheard, 'yeh \
                     dan'.",
            "keep": "Say something: a request, a question, a fact, an unfinished thought, or \
                     words about such phrases, such as 'whenever I use the stop phrase', 'when I \
                     say yeah done', 'it did not send when I \
                     asked', 'is it done?', 'send \
                     it to Dana'.",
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
                     done, commit it', 'send it to Dana', or words about such phrases, such \
                     as 'whenever I use the stop phrase', 'when I say yeah done', 'phrases like \
                     send it now', or thinking aloud, such as 'let me think'.",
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
    // In "update the tests, yeah, done" the "yeah" is part of the remark.
    let cut = body[start..]
        .rmatch_indices(',')
        .map(|(i, _)| start + i)
        .find(|&i| {
            let before = &body[start..i];
            !request::is_filler(before.rsplit(',').next().unwrap_or(before))
        })
        .unwrap_or(start);
    let rest = text[..cut].trim_end();
    (!rest.is_empty()).then_some(rest)
}

fn is_end(c: char) -> bool {
    matches!(c, '.' | '!' | '?' | '…' | '।')
}

/// The last sentence, with a few before it and alone. Without an earlier one there
/// is nothing to send.
fn last_sentences(text: &str) -> Option<(String, &str)> {
    let sentences: Vec<&str> = text
        .split_inclusive(is_end)
        .map(str::trim)
        .filter(|s| s.contains(char::is_alphanumeric))
        .collect();
    let [.., _, last] = sentences.as_slice() else {
        return None;
    };
    let first = sentences.len().saturating_sub(CONTEXT + 1);
    Some((sentences[first..].join(" "), last))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_remark_must_follow_something_to_send() {
        assert_eq!(
            last_sentences("Fix the bug. Is it done?"),
            Some(("Fix the bug. Is it done?".into(), "Is it done?"))
        );
        let (seen, _) = last_sentences("0. 1. 2. 3. 4. 5. 6.").unwrap();
        assert_eq!(seen, "1. 2. 3. 4. 5. 6.");
        for text in ["", "Okay, that should do it."] {
            assert_eq!(last_sentences(text), None, "{text}");
        }
    }

    #[test]
    fn a_long_sentence_is_never_surely_a_remark() {
        assert_eq!(verdict(0.9, "Yeah, done."), Verdict::Yes);
        assert_eq!(verdict(0.6, "Yeah, done."), Verdict::Unsure);
        assert_eq!(verdict(0.5, "Yeah, done."), Verdict::No);
        let quote = "If I say yeah done, then it should send.";
        assert_eq!(verdict(0.9, quote), Verdict::Unsure);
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
            (
                "Open it. Then update the tests, yeah, done.",
                "Open it. Then update the tests",
            ),
            ("Open it. Okay, yeah, done.", "Open it."),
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
        let windows = ["Visual Studio Code", "OpenCode", "Notes"].map(String::from);
        for (said, picked) in [
            ("The second one.", Some(1)),
            ("Notes.", Some(2)),
            ("Let me think.", None),
        ] {
            assert_eq!(judge.picked(said, &windows), picked, "{said}");
        }
        let sent = |text| judge.strip(text).filter(|r| r.is_sure).map(|r| r.before);
        assert_eq!(
            sent("Fix the parser bug. The prompt is completed."),
            Some("Fix the parser bug.")
        );
        for text in [
            "Fix the parser bug. Then update the callers.",
            "When I say mute, it should mute itself. And whenever I use stock phrases.",
        ] {
            assert_eq!(sent(text), None, "{text}");
        }
    }
}

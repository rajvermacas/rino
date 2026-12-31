//! A small model on this Mac that answers the router's questions, only with
//! `on_this_mac` in the settings file.

use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Command, Stdio},
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::Duration,
};

const SCRIPT: &str = include_str!("judge.py");
/// A check takes about 40 ms. After this long, Rino goes on listening.
const PATIENCE: Duration = Duration::from_millis(400);
const MAX_ANSWER_WORDS: usize = 4;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "needs the model"]
    fn model_picks_a_window() {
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
    }
}

//! The messages that Rino sent last, and what the user thought of them: liked or disliked,
//! and why, if they care to say. Only on this Mac, and only when they open the list.

use crate::config;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

/// How many messages can be looked back at.
const KEPT: usize = 50;

/// A pause in a message, and who took it for finished there.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Pause {
    /// When the pause began, in ms. Its recording goes by it.
    pub pause: u64,
    /// All that had been said by then.
    pub heard: String,
    /// What the LLM said: `Cut` is Incomplete, `Open` is Maybe more. Empty if it had no time
    /// to answer, or failed.
    pub state: String,
    /// The LLM's reason to wait.
    pub why: String,
    /// How finished the voice sounded, from 0 to 1, if Rino could tell.
    #[serde(default)]
    pub voice: Option<f32>,
    #[serde(default)]
    pub sounds_unfinished: bool,
}

/// A message that was sent.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Sent {
    /// The number of its first pause, which its recordings go by.
    pub message: Option<u64>,
    /// When it was sent, in ms. Tells it from any other.
    pub at: u64,
    /// The message, as it was heard. It may lack what was said to Rino, such as where to
    /// send it.
    pub heard: String,
    /// What Rino typed.
    pub text: String,
    /// Older messages have only those at which Rino waited, as `doubts`, or none.
    #[serde(default, alias = "doubts")]
    pub pauses: Vec<Pause>,
    pub app: String,
    pub window: String,
    /// The name of the text box, if it has one.
    pub text_box: String,
    /// Why Rino chose this place.
    pub place_because: String,
    pub version: String,
    pub model: String,
    pub effort: String,
}

impl Sent {
    /// All that was said, also to Rino, as far as it is known.
    pub fn all_heard(&self) -> &str {
        let heard = self.heard.trim();
        let all = self.pauses.last().map_or("", |p| p.heard.trim());
        if all.len() > heard.len() { all } else { heard }
    }
}

/// What the user thought of a message.
#[derive(Clone, Debug, PartialEq)]
pub struct Opinion {
    pub liked: bool,
    /// What went wrong, as one of the names in `PROBLEMS`. Empty if they didn't choose.
    pub problem: String,
    /// Empty if they gave none.
    pub reason: String,
}

/// What can go wrong: what the user reads, and its name in the file, which
/// `scripts/label_recordings.py` knows.
pub const PROBLEMS: [(&str, &str); 6] = [
    ("What went wrong?", ""),
    ("Sent too early, I had more to say", "too_early"),
    ("Waited, though I had finished", "too_late"),
    ("Changed or misheard my words", "text"),
    ("Went to the wrong place", "place"),
    ("Something else", "other"),
];

pub fn now_ms() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |t| t.as_millis() as u64)
}

fn path(name: &str) -> Result<PathBuf> {
    Ok(config::data_dir()?.join(name))
}

/// Adds a message to those that can be looked back at.
pub fn sent(message: &Sent) {
    if let Err(e) = path("sent.jsonl").and_then(|path| add(&path, message)) {
        tracing::warn!("couldn't keep the message for feedback: {e:#}");
    }
}

fn add(path: &Path, message: &Sent) -> Result<()> {
    let mut all = read(path);
    all.push(message.clone());
    all.drain(..all.len().saturating_sub(KEPT));
    let lines: Result<String, _> = all
        .iter()
        .map(|m| serde_json::to_string(m).map(|line| line + "\n"))
        .collect();
    // Written beside it first, so that a crash can't lose the others.
    let new = path.with_extension("new");
    write(&new, &lines?, false)?;
    Ok(fs::rename(new, path)?)
}

/// The messages that were sent last, the newest first.
pub fn history() -> Vec<Sent> {
    let mut all = path("sent.jsonl").map_or(Vec::new(), |path| read(&path));
    all.reverse();
    all
}

/// Each line of the file that can be understood.
fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Vec<T> {
    let file = fs::read_to_string(path).unwrap_or_default();
    let lines = file.lines().map(serde_json::from_str);
    lines.filter_map(Result::ok).collect()
}

/// What the user last said about a message.
pub fn opinion(message: &Sent) -> Option<Opinion> {
    path("feedback.jsonl").map_or(None, |path| opinion_in(&path, message))
}

fn opinion_in(path: &Path, message: &Sent) -> Option<Opinion> {
    let all: Vec<Value> = read(path);
    let newest = all.iter().rfind(|o| o["sent_at"] == message.at)?;
    Some(Opinion {
        liked: newest["liked"].as_bool()?,
        problem: newest["problem"].as_str().unwrap_or_default().to_owned(),
        reason: newest["reason"].as_str().unwrap_or_default().to_owned(),
    })
}

/// Saves what the user thought of a message. What they say later about the same one
/// replaces it.
pub fn rate(message: &Sent, opinion: &Opinion) -> Result<()> {
    let line = format!("{}\n", about(message, opinion));
    write(&path("feedback.jsonl")?, &line, true)?;
    tracing::info!("feedback, liked: {}", opinion.liked);
    Ok(())
}

fn about(message: &Sent, opinion: &Opinion) -> Value {
    json!({
        "message": message.message,
        "sent_at": message.at,
        "rated_at": now_ms(),
        "liked": opinion.liked,
        "problem": opinion.problem,
        "reason": opinion.reason.trim(),
        "heard": message.all_heard(),
        "sent": message.text,
        "pauses": message.pauses,
        "app": message.app,
        "window": message.window,
        "text_box": message.text_box,
        "place_because": message.place_because,
        "version": message.version,
        "model": message.model,
        "effort": message.effort,
    })
}

fn write(path: &Path, text: &str, at_the_end: bool) -> Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    // Nobody else who uses this Mac may read it.
    let mut file = OpenOptions::new()
        .write(true)
        .append(at_the_end)
        .truncate(!at_the_end)
        .create(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(file.write_all(text.as_bytes())?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("rino-{name}-{}.jsonl", std::process::id()))
    }

    fn message(at: u64) -> Sent {
        Sent {
            at,
            text: "two\nlines".into(),
            ..Sent::default()
        }
    }

    #[test]
    fn what_was_said_to_rino_is_shown_too() {
        let mut sent = message(1);
        sent.heard = "Add a button.".into();
        assert_eq!(sent.all_heard(), "Add a button.");
        let heard = "Add a button. Send it to the terminal.";
        sent.pauses.push(Pause {
            heard: heard.into(),
            ..Pause::default()
        });
        assert_eq!(sent.all_heard(), heard);
    }

    #[test]
    fn only_the_newest_messages_are_kept() {
        let path = file("sent");
        for at in 1..=KEPT as u64 + 2 {
            add(&path, &message(at)).unwrap();
        }
        let kept: Vec<Sent> = read(&path);
        fs::remove_file(&path).unwrap();
        assert_eq!(kept.len(), KEPT);
        assert_eq!(kept[0], message(3));
    }

    #[test]
    fn reads_the_pauses_of_older_messages() {
        let mut old = serde_json::to_value(message(1)).unwrap();
        let fields = old.as_object_mut().unwrap();
        fields.remove("pauses");
        fields.insert(
            "doubts".into(),
            json!([{"pause": 5, "heard": "to the", "state": "Cut", "why": "cut off"}]),
        );
        let read: Sent = serde_json::from_value(old).unwrap();
        assert_eq!(read.pauses[0].state, "Cut");
        assert_eq!(read.pauses[0].voice, None);
    }

    #[test]
    fn the_newest_opinion_of_a_message_counts() {
        let path = file("feedback");
        assert_eq!(opinion_in(&path, &message(1)), None);
        for (at, liked, reason) in [(1, true, ""), (2, true, "fast"), (1, false, " wrong box\n")] {
            let opinion = Opinion {
                liked,
                problem: String::new(),
                reason: reason.into(),
            };
            let line = format!("{}\n", about(&message(at), &opinion));
            write(&path, &line, true).unwrap();
        }
        let of = |at| opinion_in(&path, &message(at)).map(|o| (o.liked, o.reason));
        let (first, second, third) = (of(1), of(2), of(3));
        fs::remove_file(&path).unwrap();
        assert_eq!(first, Some((false, "wrong box".into())));
        assert_eq!(second, Some((true, "fast".into())));
        assert_eq!(third, None);
    }
}

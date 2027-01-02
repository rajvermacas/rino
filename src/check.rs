//! What the LLM and the voice say at a pause, and what becomes of the message there.

use crate::{
    config::Config,
    feedback::now_ms,
    macos::{
        ax::{Focus, Target},
        settings, window,
    },
    phrases::{self, Exact},
    recordings::{self, Recording},
    speech::Voice,
    writer::{self, Kind, Reading, Scene, State},
};
use anyhow::Result;
use serde::Serialize;
use serde_json::json;
use std::time::{Duration, Instant};
use tokio::{sync::oneshot, task::JoinSet};

/// How long the speaker is silent before a message is sent by itself, on top of the
/// pause that ends a stretch of speech. Most pauses to think are shorter.
const DONE_SILENCE: Duration = Duration::from_millis(2000);
const OPEN_SILENCE: Duration = Duration::from_millis(5000);
/// Why Rino waits when only the voice says so.
const VOICE_GOES_ON: &str = "Your voice sounds like there is more to come.";
/// What the panel says when silence alone sends nothing.
pub const BY_REMARK: &str = "Say “send it now” to send";

/// What the LLM is told about `window` and the boxes in it.
pub fn scene(window: Option<&Focus>, targets: &[Target]) -> Scene {
    Scene {
        app: window.map_or("", Focus::app_name).to_owned(),
        title: window.map(Focus::title).unwrap_or_default(),
        boxes: targets.iter().map(|t| t.info.option()).collect(),
        apps: window::installed_apps()
            .into_iter()
            .map(|a| a.name)
            .collect(),
    }
}

/// What became of the message after a pause, which shows whether its state was right.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Fate {
    /// The speaker went on before it was sent.
    WentOn,
    /// Sent because the speaker was silent.
    SentBySilence,
    /// Sent because the speaker said so.
    SentByVoice,
    SentByClick,
    /// It was for Rino, which did it or tried to.
    CarriedOut,
    /// It had nothing but closing words.
    Nothing,
    Cleared,
    Canceled,
    /// The panel was muted, for example.
    Dropped,
}

/// What a click on Send does.
#[derive(Debug, PartialEq)]
pub enum Clicked {
    /// Sends the message.
    Send,
    /// Takes the note.
    Note,
    /// Has the LLM read all of it first, because it may go on with a note.
    Read,
}

/// The LLM's view of the message at a pause.
pub struct Check {
    /// Stands for this pause in the log: when it was, in ms.
    pub pause: u64,
    fate: Option<Fate>,
    /// All that was said.
    pub heard: String,
    /// The message, if it ends with well-known closing words. Only for when the LLM fails.
    ended: Option<String>,
    pub targets: Vec<Target>,
    /// Whether it may be a request: nothing said before it was a message.
    pub may_ask: bool,
    /// Lets `task` ask the LLM. `None` once it may.
    ask: Option<oneshot::Sender<()>>,
    /// Stops when this is dropped.
    pub task: JoinSet<Result<Reading>>,
    pub reading: Option<Reading>,
    /// Why Notes didn't take the note. It then waits for Send.
    pub problem: Option<String>,
    /// The note that was waiting when the speaker went on, with all that was said until then.
    pub earlier: Option<(String, Reading)>,
    /// What was said after that note, if it wasn't a part of it. It is read by itself then.
    pub rest: Option<String>,
    /// How long after the pause the LLM answered or failed, in ms.
    answered_after: Option<u64>,
    /// How finished the speaker sounded, if Rino has learned that.
    pub voice: Option<Voice>,
    pub quiet_since: Instant,
    /// What was said before the pause, if the speaker wants it kept.
    pub recording: Option<Recording>,
}

impl Drop for Check {
    fn drop(&mut self) {
        // `scripts/rino_eval.py collect` learns from these lines.
        let end = json!({
            "pause": self.pause,
            "fate": self.fate.unwrap_or(Fate::Dropped),
            "after_ms": now_ms().saturating_sub(self.pause),
        });
        tracing::info!("pause {end}");
        self.keep_recording();
    }
}

/// Notes what became of the message at the last pause, if there was one.
pub fn end(check: &mut Option<Check>, fate: Fate) {
    if let Some(check) = check {
        check.end(fate);
    }
}

impl Check {
    pub fn start(
        config: &Config,
        heard: String,
        window: Option<&Focus>,
        quiet_since: Instant,
        may_ask: bool,
        voice: Option<Voice>,
    ) -> Self {
        let targets = window.map(Focus::targets).unwrap_or_default();
        let scene = scene(window, &targets);
        let mut task = JoinSet::new();
        let (ask, go) = oneshot::channel();
        let ended = phrases::strip_stop(&heard, config).map(str::to_owned);
        let (config, text) = (config.llm.clone(), heard.clone());
        let pause = now_ms();
        task.spawn(async move {
            go.await?;
            match writer::read(&config, &text, &scene, Some(pause)).await {
                Ok(reading) => Ok(reading),
                Err(e) => {
                    tracing::info!("asking again: {e:#}");
                    writer::read(&config, &text, &scene, Some(pause)).await
                }
            }
        });
        Self {
            pause,
            fate: None,
            heard,
            ended,
            targets,
            may_ask,
            ask: Some(ask),
            task,
            reading: None,
            problem: None,
            earlier: None,
            rest: None,
            answered_after: None,
            voice,
            quiet_since,
            recording: None,
        }
    }

    /// Keeps the speech if it shows whether the speaker had finished.
    fn keep_recording(&self) {
        let (Some(recording), Some(fate)) = (&self.recording, self.fate) else {
            return;
        };
        if matches!(
            fate,
            Fate::Nothing | Fate::Cleared | Fate::Canceled | Fate::Dropped
        ) {
            return;
        }
        let reading = self.reading.as_ref();
        // What the speaker wanted shows in what they did next. The rest is what Rino did.
        let about = json!({
            "message": recording.message,
            "pause": self.pause,
            "fate": fate,
            "after_ms": now_ms().saturating_sub(self.pause),
            "text": recording.text,
            "heard": self.heard,
            "state": reading.map(|r| format!("{:?}", r.state)),
            "why": reading.and_then(|r| r.why.as_deref()),
            "kind": reading.map(|r| format!("{:?}", r.kind)),
            "would_send": reading.map(|r| r.message(&self.heard)),
            "only_closing": self.is_only_closing(),
            // Without a state, this tells a failed LLM from one that had no time to answer.
            "answered_after_ms": self.answered_after,
            "voice": self.voice.map(|v| v.score),
            "waits_for_voice": self.waits_for_voice(),
            "language": format!("{:?}", settings::language()),
            "version": settings::version(),
            "model": settings::model(),
            "effort": settings::effort(),
        });
        if let Err(e) = recordings::keep(recording, self.pause, &about) {
            tracing::warn!("couldn't keep a recording: {e:#}");
        }
    }

    /// Notes what became of it. The first time counts.
    pub fn end(&mut self, fate: Fate) {
        self.fate.get_or_insert(fate);
    }

    /// Asks the LLM, unless that was done already.
    pub fn ask_now(&mut self) {
        if let Some(ask) = self.ask.take() {
            // It only fails if the task is gone, and then there is nothing to ask for.
            let _ = ask.send(());
        }
    }

    /// Whether an answer came just now, or the LLM failed.
    /// Only for while nobody speaks.
    pub fn poll(&mut self) -> bool {
        if self.quiet_since.elapsed() >= wait_to_ask(self.voice) {
            self.ask_now();
        }
        let Some(answer) = self.task.try_join_next() else {
            return false;
        };
        self.answered_after = Some(now_ms().saturating_sub(self.pause));
        match answer {
            Ok(Ok(mut reading)) => {
                tracing::info!("{reading:?} after {:?}", self.quiet_since.elapsed());
                // A note may be asked for after the words to note.
                let may_be_said = matches!(reading.kind, Kind::Message | Kind::Note);
                if !may_be_said && self.put_note_first() {
                    return true;
                }
                if !may_be_said && !self.may_ask {
                    reading.make_message();
                }
                self.reading = Some(reading);
                return true;
            }
            Ok(Err(e)) => tracing::warn!("only a closing remark sends this: {e:#}"),
            Err(e) => tracing::warn!("only a closing remark sends this: {e}"),
        }
        if self.earlier.is_some() {
            // It may be a note, so it isn't sent as a message.
            self.problem = Some("The LLM didn't answer. Press Send to try again.".into());
        }
        true
    }

    /// Goes back to the note that was waiting before a request, and leaves the request for
    /// afterwards. Whether there was such a note.
    fn put_note_first(&mut self) -> bool {
        let Some((heard, mut note)) = self.earlier.take() else {
            return false;
        };
        let rest = self.heard.strip_prefix(&heard).map(str::trim);
        let Some(rest) = rest.filter(|_| !note.message(&heard).is_empty()) else {
            return false;
        };
        self.rest = Some(rest.to_owned());
        // The speaker is done with it.
        note.state = State::Send;
        self.heard = heard;
        self.reading = Some(note);
        true
    }

    /// The note that the speaker may be going on with, with all that was said for it.
    pub fn note(&self) -> Option<(String, Reading)> {
        match &self.reading {
            Some(reading) if reading.kind == Kind::Note => {
                Some((self.heard.clone(), reading.clone()))
            }
            Some(_) => None,
            None => self.earlier.clone(),
        }
    }

    /// What a click on Send does once `said` is all that was said.
    pub fn clicked(&self, said: &str) -> Clicked {
        let is_all = self.heard == said;
        let is_asked = !self.task.is_empty();
        match self.note() {
            Some(_) if is_all && self.is_note() => Clicked::Note,
            Some(_) if !is_all || !is_asked => Clicked::Read,
            _ => Clicked::Send,
        }
    }

    /// Whether what comes next may still make a request of it.
    pub fn is_undecided(&self) -> bool {
        // A note with words in it is taken before any request.
        let is_cut = |r: &Reading| match r.kind {
            Kind::Note => r.message(&self.heard).is_empty(),
            _ => r.state == State::Cut,
        };
        self.may_ask && self.reading.as_ref().is_none_or(is_cut)
    }

    /// Whether it is for Apple Notes. It waits like a message, because what is said after the
    /// pause may belong to it.
    pub fn is_note(&self) -> bool {
        self.reading.as_ref().is_some_and(|r| r.kind == Kind::Note)
    }

    /// Whether it asks Rino to do something at once, and is finished.
    pub fn is_request(&self) -> bool {
        let is_request = |r: &Reading| r.kind != Kind::Message && r.state != State::Cut;
        self.may_ask && !self.is_note() && self.reading.as_ref().is_some_and(is_request)
    }

    /// Whether there was nothing to send but "send it now".
    pub fn is_only_closing(&self) -> bool {
        let Some(reading) = &self.reading else {
            return self.task.is_empty() && self.ended.as_deref() == Some("");
        };
        // Naming a box is no closing remark.
        reading.state == State::Send
            && !self.is_note()
            && reading.place.is_none()
            && !reading.has_instruction()
            && reading.message(&self.heard).is_empty()
    }

    /// Whether the LLM is done with it and there is something to send.
    pub fn is_sendable(&self) -> bool {
        if self.problem.is_some() {
            return false;
        }
        let message = self.reading.as_ref().map(|r| r.message(&self.heard));
        self.task.is_empty() && message.is_none_or(|m| !m.is_empty())
    }

    /// What becomes of it if the speaker stays silent, for the panel.
    pub fn status(&self) -> String {
        if self.problem.is_some() {
            return "Not noted".to_owned();
        }
        let Some(reading) = &self.reading else {
            let is_asked = !self.task.is_empty();
            return if is_asked {
                "Understanding…"
            } else {
                BY_REMARK
            }
            .to_owned();
        };
        let is_empty = reading.message(&self.heard).is_empty();
        let state = self.state().filter(|_| !is_empty).unwrap_or(State::Cut);
        let name = state.name();
        match state {
            State::Cut => format!("{name} · go on"),
            State::Done | State::Send => name.to_owned(),
            State::Open => {
                let left = OPEN_SILENCE.saturating_sub(self.quiet_since.elapsed());
                format!("{name} · {} s", left.as_millis().div_ceil(1000))
            }
        }
    }

    /// Whether only the voice makes Rino wait longer: the words sound finished to the LLM.
    fn waits_for_voice(&self) -> bool {
        let reading = self.reading.as_ref();
        reading.is_some_and(|r| is_held_by_voice(r.kind, r.state, self.voice))
    }

    /// What the words and the voice say together.
    fn state(&self) -> Option<State> {
        if self.waits_for_voice() {
            return Some(State::Open);
        }
        self.reading.as_ref().map(|r| r.state)
    }

    /// Why it isn't sent at once. Empty if it is, or if that is unknown.
    pub fn why(&self) -> String {
        if let Some(problem) = &self.problem {
            return problem.clone();
        }
        if self.waits_for_voice() {
            return VOICE_GOES_ON.to_owned();
        }
        self.reason()
    }

    /// The LLM's reason to wait, if it has one.
    pub fn reason(&self) -> String {
        let reading = self.reading.as_ref();
        let reading = reading.filter(|r| matches!(r.state, State::Cut | State::Open));
        let why = reading.and_then(|r| r.why.as_deref());
        why.map_or("", str::trim).to_owned()
    }

    /// Whether to send the message now.
    pub fn is_due(&self) -> bool {
        if self.problem.is_some() {
            return false;
        }
        let Some(reading) = &self.reading else {
            let is_message = self.ended.as_ref().is_some_and(|m| !m.is_empty());
            return self.task.is_empty() && is_message;
        };
        // Only words for Rino so far, such as "send this to the terminal". A request to note
        // nothing gets an answer.
        let is_empty = !self.is_note() && reading.message(&self.heard).is_empty();
        if is_empty {
            return false;
        }
        let silence = match self.state().unwrap_or(reading.state) {
            State::Send => return true,
            State::Cut => return false,
            State::Open => OPEN_SILENCE,
            State::Done => DONE_SILENCE,
        };
        self.quiet_since.elapsed() >= silence
    }

    /// What was said, without closing words at the end.
    pub fn said(&self) -> &str {
        match (&self.reading, &self.ended) {
            (Some(reading), _) => reading.without_closing(&self.heard),
            (None, Some(message)) => message,
            (None, None) => &self.heard,
        }
    }

    /// What to type. `None` if the LLM failed, or left nothing over.
    pub fn exact(&self) -> Option<Exact> {
        let reading = self.reading.as_ref()?;
        let text = reading.typed(&self.heard);
        let place = reading.place.and_then(|n| n.checked_sub(1));
        (!text.is_empty()).then(|| Exact {
            text,
            input: place.and_then(|i| self.targets.get(i)?.input.clone()),
            has_instruction: reading.has_instruction(),
        })
    }
}

/// How long it must be quiet before the LLM is asked. Who sounds unfinished mostly goes on at once, and
/// then the answer would come too late. It delays no message: those wait longer then anyway.
fn wait_to_ask(voice: Option<Voice>) -> Duration {
    if voice.is_some_and(|v| v.is_unfinished) {
        Duration::from_millis(500)
    } else {
        Duration::ZERO
    }
}

/// The voice only makes a finished message wait a bit longer. It can't send anything, stop
/// "send it now", or hold up a request to Rino.
fn is_held_by_voice(kind: Kind, state: State, voice: Option<Voice>) -> bool {
    let waits = matches!(kind, Kind::Message | Kind::Note);
    waits && state == State::Done && voice.is_some_and(|v| v.is_unfinished)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_voice_only_holds_up_a_finished_message() {
        let voice = |is_unfinished| {
            Some(Voice {
                score: 0.5,
                is_unfinished,
            })
        };
        assert!(is_held_by_voice(Kind::Message, State::Done, voice(true)));
        assert!(!is_held_by_voice(Kind::Message, State::Done, voice(false)));
        assert!(!is_held_by_voice(Kind::Message, State::Done, None));
        assert!(is_held_by_voice(Kind::Note, State::Done, voice(true)));
        assert!(!is_held_by_voice(Kind::Open, State::Done, voice(true)));
        for state in [State::Send, State::Cut, State::Open] {
            assert!(!is_held_by_voice(Kind::Message, state, voice(true)));
        }
    }

    #[test]
    fn only_an_unfinished_voice_delays_the_question() {
        let voice = |is_unfinished| {
            Some(Voice {
                score: 0.5,
                is_unfinished,
            })
        };
        assert!(wait_to_ask(voice(false)).is_zero() && wait_to_ask(None).is_zero());
        let wait = wait_to_ask(voice(true));
        assert!(!wait.is_zero() && wait < DONE_SILENCE);
    }

    #[tokio::test]
    async fn the_llm_is_not_asked_if_the_speaker_goes_on() {
        let mut held = check("So I", json!({"kind": "message", "state": "cut"}), 0);
        held.voice = Some(Voice {
            score: 0.1,
            is_unfinished: true,
        });
        let (ask, mut go) = oneshot::channel();
        held.ask = Some(ask);
        held.poll();
        assert!(go.try_recv().is_err(), "it was quiet for too short");
        held.quiet_since -= Duration::from_secs(1);
        // They speak again, which starts the silence anew.
        held.quiet_since = Instant::now();
        held.poll();
        assert!(go.try_recv().is_err());
        held.quiet_since -= Duration::from_secs(1);
        held.poll();
        assert!(go.try_recv().is_ok());

        let (ask, mut go) = oneshot::channel();
        held.ask = Some(ask);
        held.quiet_since = Instant::now();
        held.ask_now();
        assert!(go.try_recv().is_ok(), "a click doesn't wait");
    }

    /// A pause `seconds` ago, after words that are no beginning of a message.
    fn check(heard: &str, answer: serde_json::Value, seconds: u64) -> Check {
        Check {
            pause: 0,
            fate: None,
            heard: heard.into(),
            ended: None,
            targets: Vec::new(),
            may_ask: false,
            ask: None,
            task: JoinSet::new(),
            reading: Some(serde_json::from_value(answer).unwrap()),
            problem: None,
            earlier: None,
            rest: None,
            answered_after: None,
            voice: None,
            quiet_since: Instant::now() - Duration::from_secs(seconds),
            recording: None,
        }
    }

    #[test]
    fn a_note_waits_like_a_message() {
        let said = "The cache is too small. Make a note of it.";
        let note = |state: &str, seconds| {
            let text = (state != "cut").then_some("The cache is too small.");
            let answer = json!({"kind": "note", "state": state, "text": text,
                "leave_out": ["Make a note of it"]});
            check(said, answer, seconds)
        };
        assert!(!note("done", 1).is_due() && note("done", 3).is_due());
        assert!(!note("open", 3).is_due() && note("open", 6).is_due());
        assert!(note("send", 0).is_due() && !note("cut", 60).is_due());
        // Nothing else waits, and nothing is done at once.
        assert!(note("done", 3).is_note() && !note("done", 3).is_request());
        let mut failed = note("send", 9);
        failed.problem = Some("Notes didn't take it.".into());
        assert!(!failed.is_due());
        assert_eq!(failed.why(), "Notes didn't take it.");
        // It gets an answer, and isn't dropped as closing words.
        let answer = json!({"kind": "note", "state": "send", "leave_out": ["Make a note of it"]});
        let nothing = check("Make a note of it.", answer, 0);
        assert!(nothing.is_due() && !nothing.is_only_closing());
    }

    #[tokio::test]
    async fn only_a_note_may_follow_a_message() {
        for (kind, expected) in [("note", Kind::Note), ("open", Kind::Message)] {
            let answer = json!({"kind": kind, "state": "done"});
            let mut check = check("Fix it. Now this.", answer, 0);
            let reading = check.reading.take().unwrap();
            check.task.spawn(async { Ok(reading) });
            while !check.poll() {
                tokio::task::yield_now().await;
            }
            assert_eq!(check.reading.as_ref().unwrap().kind, expected);
        }
    }

    fn milk() -> Check {
        let answer = json!({"kind": "note", "state": "done", "text": "Milk is out.",
            "leave_out": ["Make a note that"]});
        check("Make a note that milk is out.", answer, 0)
    }

    /// What is said after `milk` was read, with the LLM's answer, or none if it fails.
    async fn after_milk(more: &str, answer: Option<serde_json::Value>) -> Check {
        let before = milk();
        let heard = format!("{} {more}", before.heard);
        let mut check = check(&heard, json!({"kind": "message", "state": "done"}), 9);
        check.reading = None;
        check.may_ask = before.is_undecided();
        check.earlier = before.note();
        check.task.spawn(async move {
            let answer = answer.ok_or_else(|| anyhow::anyhow!("no answer"))?;
            Ok(serde_json::from_value(answer)?)
        });
        assert_eq!(check.clicked(&heard), Clicked::Send, "it is being read");
        while !check.poll() {
            tokio::task::yield_now().await;
        }
        check
    }

    #[tokio::test]
    async fn a_note_is_taken_before_the_request_after_it() {
        for kind in ["open", "steps", "escape"] {
            let answer = json!({"kind": kind, "state": "done"});
            let check = after_milk("Open Safari.", Some(answer)).await;
            assert!(check.is_note() && check.is_due() && !check.is_request());
            let (heard, note) = check.note().unwrap();
            assert_eq!(note.message(&heard), "Milk is out.");
            assert_eq!(check.rest.as_deref(), Some("Open Safari."));
        }
        // Nothing to lose, so what comes next may be anything.
        let empty = json!({"kind": "note", "state": "cut", "leave_out": ["Make a note"]});
        let mut empty = check("Make a note.", empty, 0);
        empty.may_ask = true;
        assert!(empty.is_undecided());
        let mut milk = milk();
        milk.may_ask = true;
        assert!(!milk.is_undecided());
    }

    #[tokio::test]
    async fn send_reads_again_what_may_be_a_note() {
        let mut milk = milk();
        assert_eq!(milk.clicked("Make a note that milk is out."), Clicked::Note);
        let more = "Make a note that milk is out. And bread.";
        assert_eq!(milk.clicked(more), Clicked::Read);
        milk.problem = Some("Notes didn't take it.".into());
        assert_eq!(milk.clicked(more), Clicked::Read);
        // If the LLM fails then, it isn't sent as a message, and Send asks again.
        let failed = after_milk("And bread.", None).await;
        assert!(!failed.is_due() && !failed.is_sendable());
        assert_eq!(failed.status(), "Not noted");
        assert_eq!(failed.clicked(more), Clicked::Read);
        // It turned out to be a message, which goes out at once.
        let answer = json!({"kind": "message", "state": "done"});
        let message = after_milk("And bread.", Some(answer)).await;
        assert_eq!(message.clicked(more), Clicked::Send);
    }
}

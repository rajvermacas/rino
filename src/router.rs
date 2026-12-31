//! Decides which candidate gets the transcript, and whether that is sure enough
//! to act on without asking.

use crate::{
    config::{Alias, Config, JevConfig},
    judge::Judge,
    macos::settings,
    phrases, setup,
    tiny::{Language, Languages},
    writer,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::time::Duration;

/// A place a transcript could go. Serialised by `list-targets --json`.
#[derive(Debug, Clone, Serialize)]
pub struct Candidate {
    pub id: String,
    pub app_name: String,
    pub bundle_id: String,
    pub window_title: String,
    pub ax_role: String,
    pub ax_label_or_placeholder: String,
    pub is_editable: bool,
    pub is_focused: bool,
    /// 0 is the frontmost window.
    pub recency_rank: usize,
}

impl Candidate {
    /// For the person who has to choose, such as "Notes: window “Shopping”" or
    /// "Code: “Chat with Copilot” in window “Agents”".
    pub fn describe(&self) -> String {
        let short = |text: &str, length: usize| {
            let mut short: String = text.chars().take(length).collect();
            if short.len() < text.len() {
                short = format!("{}…", short.trim_end());
            }
            short
        };
        let label = self.ax_label_or_placeholder.trim();
        // The rest of a long label is a hint: "Chat Input (Agent), edit files".
        let label = match label.split_once(", ") {
            Some((first, _)) if !label.starts_with("Terminal") => first,
            _ => label,
        };
        let app = &self.app_name;
        match (self.window_title.trim(), label) {
            ("", "") => format!("{app}: a window without a title"),
            ("", label) => format!("{app}: “{}”", short(label, 28)),
            (title, "") => format!("{app}: window “{}”", short(title, 36)),
            (title, label) => format!(
                "{app}: “{}” in window “{}”",
                short(label, 28),
                short(title, 20)
            ),
        }
    }

    pub fn display(&self) -> String {
        let title: String = self.window_title.chars().take(48).collect();
        let place = match (self.app_name.as_str(), title.as_str()) {
            (app, "") => app.to_owned(),
            (app, title) => format!("{app} / {title}"),
        };
        match self.ax_label_or_placeholder.as_str() {
            "" => place,
            label => format!("{place} / {}", label.chars().take(32).collect::<String>()),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    pub target_id: String,
    pub confidence: f64,
    pub reason: String,
    /// The transcript without the words that named the target, if there were any.
    pub message: Option<String>,
}

pub trait Router {
    /// `None` means this router has no opinion and the next one should decide.
    async fn route(&self, transcript: &str, candidates: &[Candidate]) -> Result<Option<Decision>>;
}

pub fn alias_matches(alias: &Alias, candidate: &Candidate) -> bool {
    let title = candidate.window_title.to_lowercase();
    alias.bundle_ids.contains(&candidate.bundle_id)
        || alias
            .title_contains
            .iter()
            .any(|part| title.contains(&part.to_lowercase()))
}

/// Tier 1: a named or pinned alias, else the focused input.
pub struct Rules<'a> {
    pub config: &'a Config,
    /// The alias the user said, or else the pinned one.
    pub alias: Option<&'a str>,
}

impl Router for Rules<'_> {
    async fn route(&self, _: &str, candidates: &[Candidate]) -> Result<Option<Decision>> {
        let decide = |c: &Candidate, confidence, reason: String| {
            Ok(Some(Decision {
                target_id: c.id.clone(),
                confidence,
                reason,
                message: None,
            }))
        };
        if let Some(name) = self.alias {
            let alias = self
                .config
                .aliases
                .get(name)
                .with_context(|| format!("unknown alias {name:?}"))?;
            let mut matches: Vec<_> = candidates
                .iter()
                .filter(|c| alias_matches(alias, c))
                .collect();
            if matches.iter().any(|c| c.is_editable) {
                matches.retain(|c| c.is_editable);
            }
            let focused = matches.iter().find(|c| c.is_focused);
            return match (focused, matches.as_slice()) {
                (Some(c), _) => decide(c, 1.0, format!("{name} is focused")),
                (None, [only]) => decide(only, 0.95, format!("the only {name} input")),
                (None, [first, ..]) => {
                    decide(first, 0.5, format!("{} inputs match {name}", matches.len()))
                }
                (None, []) => Ok(None),
            };
        }
        if let Some(c) = candidates.iter().find(|c| c.is_focused) {
            return decide(c, 1.0, "focused input".into());
        }
        let boxes: Vec<_> = candidates
            .iter()
            // Not one in another window.
            .filter(|c| c.is_editable && c.id.starts_with(BOX_ID))
            .collect();
        match boxes.as_slice() {
            [only] => decide(only, 0.95, "the only input".into()),
            _ => Ok(None),
        }
    }
}

/// Tier 2: Jev, a model that answers multiple-choice questions.
pub struct Jev<'a> {
    config: &'a JevConfig,
    http: reqwest::Client,
}

/// Windows offered to Jev, most recent first.
const MAX_OPTIONS: usize = 40;
const NONE: &str = "none";
const OPENROUTER: &str = "https://openrouter.ai/";
const ALL: &str = "all";
/// Apps offered besides, which are opened or brought to the front first.
const APP_ID: &str = "app-";

/// Inputs of the window that the speaker is in.
pub const BOX_ID: &str = "box-";

/// Apps as further candidates. They stand for the window in front of theirs.
pub fn app_choices(apps: &[String]) -> Vec<Candidate> {
    apps.iter()
        .enumerate()
        .map(|(i, app)| Candidate {
            id: format!("{APP_ID}{i}"),
            app_name: app.clone(),
            bundle_id: String::new(),
            window_title: String::new(),
            ax_role: String::new(),
            ax_label_or_placeholder: String::new(),
            is_editable: false,
            is_focused: false,
            recency_rank: usize::MAX,
        })
        .collect()
}

impl Candidate {
    /// How Jev sees it.
    pub fn option(&self) -> String {
        let label: String = self.ax_label_or_placeholder.chars().take(60).collect();
        if self.is_app() {
            format!("The app {}", self.app_name)
        } else if !self.id.starts_with(BOX_ID) {
            self.display()
        } else if label.is_empty() {
            "A text box without a name in the current window".into()
        } else {
            format!("The text box “{label}” in the current window")
        }
    }

    pub fn is_app(&self) -> bool {
        self.id.starts_with(APP_ID)
    }
}

/// `text` from its second word on, its third, and so on.
fn later_words(text: &str) -> impl Iterator<Item = (usize, &str)> {
    text.char_indices()
        .zip(text.chars().skip(1))
        .filter(|((_, a), b)| a.is_whitespace() && !b.is_whitespace())
        .map(|((i, a), _)| &text[i + a.len_utf8()..])
        .take(15)
        .enumerate()
}

fn first_chars(text: &str, count: usize) -> String {
    text.chars().take(count).collect()
}

/// For a server that gets what was said, and a key.
pub fn private_client(url: &str, timeout_ms: u64) -> Result<reqwest::Client> {
    let url = reqwest::Url::parse(url)?;
    let local = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    ensure!(
        url.scheme() == "https" || (url.scheme() == "http" && local),
        "it must be https, or http on this Mac: it receives your dictation"
    );
    let mut http = reqwest::Client::builder()
        .timeout(Duration::from_millis(timeout_ms))
        .redirect(reqwest::redirect::Policy::none());
    if local {
        http = http.no_proxy();
    }
    Ok(http.build()?)
}

impl<'a> Jev<'a> {
    pub fn new(config: &'a JevConfig) -> Result<Self> {
        let http = private_client(&config.url, config.timeout_ms).context("jev.url")?;
        Ok(Self { config, http })
    }

    async fn ask(&self, body: &Value) -> Result<Value> {
        if let Some(llm) = &self.config.llm {
            return writer::choose(llm, &body["state"], &body["questions"]).await;
        }
        let mut body = body.clone();
        if self.config.url.starts_with(OPENROUTER) {
            // Only providers that keep neither the question nor the answer.
            body["provider"] = json!({"zdr": true});
        }
        let mut request = self.http.post(&self.config.url).json(&body);
        if !self.config.api_key_env.is_empty() {
            let key = setup::api_key(&self.config.api_key_env)
                .with_context(|| format!("no {}", self.config.api_key_env))?;
            request = request.bearer_auth(key);
        }
        Ok(request.send().await?.error_for_status()?.json().await?)
    }

    fn questions(&self, transcript: &str, candidates: &[Candidate]) -> Value {
        let mut windows: Map<String, Value> = candidates
            .iter()
            .filter(|c| !c.is_app())
            .take(MAX_OPTIONS)
            .chain(candidates.iter().filter(|c| c.is_app()))
            .map(|c| (c.id.clone(), c.option().into()))
            .collect();
        windows.insert(
            NONE.into(),
            "The dictation does not say which app or text box it should be typed into".into(),
        );
        let mut parts: Map<String, Value> = phrases::instruction_splits(transcript)
            .iter()
            .enumerate()
            .map(|(i, (instruction, _))| (format!("p{i}"), (*instruction).into()))
            .collect();
        parts.insert(NONE.into(), "No words do; all of it is the message".into());
        let mut starts: Map<String, Value> = later_words(transcript)
            .map(|(i, text)| (format!("w{i}"), first_chars(text, 60).into()))
            .collect();
        let all = format!("It is all text: {}", first_chars(transcript, 40));
        starts.insert(ALL.into(), all.into());
        let mut body = json!({
            "state": {"dictation": transcript},
            "questions": {
                "target": {
                    "type": "choice",
                    "instructions": "The user dictated this text to be typed into an app or a \
                                     text box. Which one did they ask for?",
                    "criteria": windows,
                },
                "instruction": {
                    "type": "choice",
                    "instructions": "Which words only tell the assistant which app or text \
                                     box to type into, and are not part of the message itself?",
                    "criteria": parts,
                },
                "text": {
                    "type": "choice",
                    "instructions": "The speaker first says which app or text box to \
                                     use, then the text for it. Where does the text begin? Words such as \
                                     'and ask it to' or 'and write' do not belong to it.",
                    "criteria": starts,
                },
                "kind": {
                    "type": "choice",
                    "instructions": "Someone speaks to a voice app that types what they say into \
                                     apps. What does this ask for?",
                    "criteria": {
                        "type": "To type a text into an app or text box that it names: \
                                 'in Slack, tell the team...', 'open Notes and write...', \
                                 'ask ChatGPT what...', 'in the search box, type...'.",
                        "open": "Only to open or go to an app: 'open Safari'.",
                        "message": "Neither: it is all text to type where the speaker already \
                                    is, even if it mentions an app or a box: 'open Safari \
                                    and check the login page', 'why is Slack slow?', 'the search box is too small'. \
                                    Also when it only talks about using an app, as an example, a \
                                    question or a report: 'if I am in Mail and say write \
                                    hello, what happens?', 'for example, open Maps and search \
                                    for a cafe, that should work'.",
                    },
                },
            },
        });
        if !self.model().is_empty() {
            body["model"] = self.model().into();
        }
        body
    }
}

fn which_app(apps: &[String]) -> Value {
    let mut names: Map<String, Value> = apps
        .iter()
        .enumerate()
        .map(|(i, name)| (format!("a{i}"), name.as_str().into()))
        .collect();
    names.insert(
        NONE.into(),
        "None: no app from this list is asked for".into(),
    );
    json!({
        "type": "choice",
        "instructions": "Which app does the speaker ask to open or go to?",
        "criteria": names,
    })
}

fn app_index(choice: &str) -> Option<usize> {
    choice.strip_prefix('a')?.parse().ok()
}

/// What a sentence asks Rino to do, if it isn't a message.
#[derive(Debug, PartialEq)]
pub enum Command {
    /// Open one of the apps.
    Open(usize),
    /// Click something in the window in front.
    Click,
    /// Put a text into the box with this id.
    Write(String, After),
    /// Do several things in a row, or go to a website.
    Steps,
    /// Listen for these languages from now on. `None` if they didn't say which.
    Language(Option<Languages>),
    /// The speaker only paused, the rest is still to come.
    Unfinished,
    Message,
}

/// What follows once a text is in its box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum After {
    Return,
    /// Click the button that posts or sends it.
    Send,
    Nothing,
}

/// The window that the speaker is in.
#[derive(Default)]
pub struct Scene<'a> {
    pub app: &'a str,
    pub title: &'a str,
    pub boxes: Vec<&'a Candidate>,
}

impl Jev<'_> {
    /// On OpenRouter it is chosen in the settings.
    fn model(&self) -> &str {
        if self.config.url.starts_with(OPENROUTER) {
            settings::jev_model()
        } else {
            &self.config.model
        }
    }

    fn body(&self, state: Value, questions: Value) -> Value {
        let mut body = json!({"state": state, "questions": questions});
        if !self.model().is_empty() {
            body["model"] = self.model().into();
        }
        body
    }

    /// What `said` asks for, or `None` if that isn't clear. If it `is_step`, it is one
    /// complete thing to do.
    pub async fn command(
        &self,
        said: &str,
        is_step: bool,
        apps: &[String],
        scene: &Scene<'_>,
    ) -> Result<Option<Command>> {
        let names: Vec<_> = scene
            .boxes
            .iter()
            .map(|c| &c.ax_label_or_placeholder)
            .collect();
        let mut questions = json!({
            "app": which_app(apps),
            "kind": {
                "type": "choice",
                "instructions": "Someone speaks to a voice app while they are in this window. What \
                                 do they want it to do?",
                "criteria": {
                    "open": "To only open, show or go to an app of this computer, however its \
                             name is spelled, also when the name itself holds a word like 'open' \
                             or 'code': 'open Safari', 'navigate to Open Code', 'switch back to \
                             VS Code', 'take me to Notes', 'Brave kholo'.",
                    "click": "To click one button, link or tab of this window: 'start a new \
                              document', 'nayi chat kholo', 'go to my orders', 'mute the video', \
                              'close the panel'.",
                    "write": "To put only a part of the words, or what they describe, into one of \
                              the text boxes. The rest says what to do or which box: 'look for a \
                              blue lamp' in a shop, 'answer that we agree' in a mail, 'the \
                              postcode is 4021' in a form, 'let him know I called' in a chat \
                              with a person, 'usse kaho theek hai'.",
                    "language": "To change which language this voice app, Rino, itself listens \
                                 for, right now: 'change the Rino language to Hindi', 'switch \
                                 your language to English', 'Rino ki language English kar do', \
                                 'ab se Hindi aur English dono suno'. Not the language of a \
                                 text, a website or another app, and not a wish to build or \
                                 discuss such a feature.",
                    "message": "To type all the words exactly as they are. In a chat with an AI \
                                assistant, a code editor or a terminal nearly everything is \
                                this, also requests to look up, write, answer or comment on \
                                something, because the assistant is to do it: 'look for the \
                                cause of the crash', 'write a letter to my bank', 'review this \
                                text'. In a chat with a person it is what they say to that \
                                person: 'are you home?'. Also everything that only talks about \
                                using an app, as a question, a report or an example: 'if I say \
                                look for a lamp, it should find lamps', 'I opened Chrome'.",
                },
            },
        });
        questions["language"] = json!({
            "type": "choice",
            "instructions": "If they want to change the language that the voice app listens for: \
                             to which one? From one to another means the second.",
            "criteria": {
                "english": "Only English.",
                "hindi": "Only Hindi.",
                "both": "Both English and Hindi, or a mix.",
                "unclear": "They don't say to which, or it is another language.",
            },
        });
        if !is_step {
            questions["kind"]["criteria"]["steps"] =
                "To do two or more different actions one after \
                another, or to go to a website that isn't open here: 'open Chrome, go to \
                wikipedia.org and look up tigers', 'go to amazon.in', 'open the Reddit site', \
                'start a new chat and ask how tides work', 'search for jazz and play the first \
                one', 'Maps kholo aur cafe dhoondo'. Not a task for an assistant in a chat, editor \
                or terminal: 'open the file and fix the bug', 'run the tests and commit'."
                    .into();
            questions["cut"] = json!({
                "type": "choice",
                "instructions": "The speaker made a pause. Are these words complete, or broken off?",
                "criteria": {
                    "complete": "Complete: something could be done with it, or it is a whole \
                                 statement or question.",
                    "cut": "Broken off in the middle, the most important words are still to come: \
                            'search for...', 'can you go to...', 'open Safari and...', 'write a \
                            comment that...'.",
                },
            });
        }
        if !scene.boxes.is_empty() {
            let boxes: Map<String, Value> = scene
                .boxes
                .iter()
                .map(|c| (c.id.clone(), c.option().into()))
                .collect();
            questions["box"] = json!({
                "type": "choice",
                "instructions": "If something is to be written: into which text box?",
                "criteria": boxes,
            });
            questions["after"] = json!({
                "type": "choice",
                "instructions": "If something is to be written: what has to happen after it is in \
                                 the box?",
                "criteria": {
                    "return": "Press Return: it is a search, or a chat message to a person.",
                    "send": "Click a button that posts or sends it: a comment, a reply or a mail.",
                    "nothing": "Nothing: it is a field of a form, a subject, a note or a \
                                document, and more may follow.",
                },
            });
        }
        let state = json!({
            "app": scene.app,
            "window_title": scene.title,
            "text_boxes": names,
            "speech": said,
        });
        let reply = self.ask(&self.body(state, questions)).await?;
        parse_command(&reply, apps.len(), &scene.boxes)
    }

    /// What to click in a window of `app` to do what `said` asks. It is an
    /// index of `controls`.
    pub async fn click(&self, said: &str, app: &str, controls: &[String]) -> Result<Option<usize>> {
        let state = json!({"app": app, "speech": said});
        if controls.is_empty() {
            return Ok(None);
        }
        let mut names: Map<String, Value> = controls
            .iter()
            .enumerate()
            .map(|(i, name)| (format!("c{i}"), name.as_str().into()))
            .collect();
        names.insert(
            NONE.into(),
            "None: it is a message to type, or nothing here does it".into(),
        );
        let questions = json!({"control": {
            "type": "choice",
            "instructions": "Which control of the window would do what the speaker asks?",
            "criteria": names,
        }});
        let reply = self.ask(&self.body(state, questions)).await?;
        let control = Choice::deserialize(&reply["answers"]["control"])?;
        tracing::info!("click? {} {:.2}", control.choice, control.confidence);
        let index = control
            .choice
            .strip_prefix('c')
            .and_then(|i| i.parse().ok());
        Ok(index.filter(|&i| i < controls.len()))
    }

    /// Which of `boxes`, all in one window, the message `text` belongs in. For when none
    /// has the cursor.
    pub async fn box_for(&self, text: &str, boxes: &[&Candidate]) -> Result<Option<Decision>> {
        let names: Map<String, Value> = boxes
            .iter()
            .map(|c| (c.id.clone(), c.option().into()))
            .collect();
        let questions = json!({"box": {
            "type": "choice",
            "instructions": "The user dictated this text in this window, without saying where it \
                             goes. Which text box does it belong in? In a window with an AI \
                             assistant, nearly everything is for the assistant.",
            "criteria": names,
        }});
        let window = boxes
            .first()
            .map(|c| (&c.app_name, &c.window_title))
            .unzip();
        let state = json!({"app": window.0, "window_title": window.1, "dictation": text});
        let reply = self.ask(&self.body(state, questions)).await?;
        let choice = Choice::deserialize(&reply["answers"]["box"])?;
        tracing::info!(
            "box without a cursor: {} {:.2}",
            choice.choice,
            choice.confidence
        );
        let is_known = boxes.iter().any(|c| c.id == choice.choice);
        Ok(is_known.then_some(Decision {
            target_id: choice.choice,
            confidence: choice.confidence,
            reason: "where the message belongs".into(),
            message: None,
        }))
    }
}

fn parse_command(reply: &Value, apps: usize, boxes: &[&Candidate]) -> Result<Option<Command>> {
    let answers = &reply["answers"];
    let app = Choice::deserialize(&answers["app"])?;
    let kind = Choice::deserialize(&answers["kind"])?;
    tracing::info!(
        "a command? {} {:.2}, app {:.2}, box {}, then {}",
        kind.choice,
        kind.confidence,
        app.confidence,
        answers["box"]["choice"],
        answers["after"]["choice"]
    );
    if !answers["cut"].is_null() {
        let cut = Choice::deserialize(&answers["cut"])?;
        if cut.choice == "cut" && cut.confidence >= 0.6 {
            tracing::info!("broken off, {:.2}", cut.confidence);
            return Ok(Some(Command::Unfinished));
        }
    }
    // Rather a message than a guess: that waits for the speaker to send it.
    if kind.confidence < 0.5 {
        return Ok(None);
    }
    Ok(match kind.choice.as_str() {
        "open" => app_index(&app.choice)
            .filter(|&i| i < apps && app.confidence >= 0.5)
            .map(Command::Open),
        "click" => Some(Command::Click),
        "steps" => Some(Command::Steps),
        "message" => Some(Command::Message),
        "language" => {
            let language = Choice::deserialize(&answers["language"])?;
            let is_clear = language.confidence >= 0.5;
            Some(Command::Language(match language.choice.as_str() {
                "english" if is_clear => Some(Languages::Only(Language::English)),
                "hindi" if is_clear => Some(Languages::Only(Language::Hindi)),
                "both" if is_clear => Some(Languages::Both),
                _ => None,
            }))
        }
        "write" if !boxes.is_empty() => {
            let id = Choice::deserialize(&answers["box"])?.choice;
            let after = match Choice::deserialize(&answers["after"])?.choice.as_str() {
                "return" => After::Return,
                "send" => After::Send,
                _ => After::Nothing,
            };
            boxes
                .iter()
                .any(|c| c.id == id)
                .then_some(Command::Write(id, after))
        }
        _ => None,
    })
}

impl Router for Jev<'_> {
    async fn route(&self, transcript: &str, candidates: &[Candidate]) -> Result<Option<Decision>> {
        if candidates.is_empty() {
            return Ok(None);
        }
        let reply = self.ask(&self.questions(transcript, candidates)).await?;
        parse_answers(&reply, transcript, candidates, self.config.min_confidence)
    }
}

#[derive(Deserialize)]
struct Choice {
    choice: String,
    confidence: f64,
}

/// `None` when the user named no window. Naming one takes two agreeing answers:
/// the window, and the words that name it. "The terminal shows an error"
/// mentions a window but holds no instruction, so it must not count as sure.
fn parse_answers(
    reply: &Value,
    transcript: &str,
    candidates: &[Candidate],
    min_confidence: f64,
) -> Result<Option<Decision>> {
    let answer = |question: &str| -> Result<Choice> {
        let answer = Choice::deserialize(&reply["answers"][question])
            .with_context(|| format!("Jev didn't answer {question:?}"))?;
        ensure!(
            (0.0..=1.0).contains(&answer.confidence),
            "Jev sent a confidence outside 0 to 1"
        );
        Ok(answer)
    };
    let target = answer("target")?;
    if target.choice == NONE {
        return Ok(None);
    }
    ensure!(
        candidates.iter().any(|c| c.id == target.choice),
        "Jev chose a window that doesn't exist"
    );
    let (instruction, text, kind) = (answer("instruction")?, answer("text")?, answer("kind")?);
    tracing::info!(
        "Jev: {} {:.2}, instruction {} {:.2}, text {} {:.2}, {} {:.2}",
        target.choice,
        target.confidence,
        instruction.choice,
        instruction.confidence,
        text.choice,
        text.confidence,
        kind.choice,
        kind.confidence
    );
    // It names some window for most texts, so the other answers have to agree.
    if kind.choice != "type" {
        return Ok(None);
    }
    let splits = phrases::instruction_splits(transcript);
    let split = instruction
        .choice
        .strip_prefix('p')
        .and_then(|i| splits.get(i.parse::<usize>().ok()?));
    let split = |min| split.filter(|_| instruction.confidence >= min);
    let is_last = |s: &&(&str, &str)| transcript.trim_end().ends_with(s.0);
    let start = text
        .choice
        .strip_prefix('w')
        .and_then(|i| later_words(transcript).nth(i.parse().ok()?))
        .filter(|_| text.confidence >= 0.5);
    let message = split(0.8)
        .filter(is_last)
        .map(|s| s.1)
        .or(start.map(|(_, text)| text))
        .or(split(min_confidence).map(|s| s.1));
    // Without words that say where to type, the speaker named no window.
    Ok(message.map(|message| Decision {
        target_id: target.choice,
        confidence: target.confidence,
        reason: "chosen by Jev".into(),
        message: Some(message.to_owned()),
    }))
}

/// The same with the model on this Mac. It is good at naming the window, but takes
/// the message for the instruction, so `is_address` finds that.
struct Local<'a>(&'a Judge);

/// Loading the model and reading many windows take longer than a usual check.
const LOCAL_PATIENCE: Duration = Duration::from_secs(4);

impl Router for Local<'_> {
    async fn route(&self, transcript: &str, candidates: &[Candidate]) -> Result<Option<Decision>> {
        // "In Slack, ..." leaves only the question which of Slack's windows.
        let named: Vec<&Candidate> = phrases::instruction_splits(transcript)
            .iter()
            .map(|(address, _)| {
                let names_app = |c: &&Candidate| is_address(address, &c.app_name);
                candidates.iter().filter(names_app).collect::<Vec<_>>()
            })
            .find(|named| !named.is_empty())
            .unwrap_or_default();
        let best = match named[..] {
            [only] => Some((only, 1.0)),
            [] => {
                // In a long text the model overlooks the few words that say where.
                let all: Vec<&Candidate> = candidates.iter().collect();
                let (first, last) = phrases::outer_sentences(transcript);
                let first = self.ask(first, &all, true)?;
                let last = last.map(|l| self.ask(l, &all, true)).transpose()?.flatten();
                [first, last]
                    .into_iter()
                    .flatten()
                    .max_by(|a, b| a.1.total_cmp(&b.1))
            }
            _ => self
                .ask(transcript, &named, false)?
                .or(Some((named[0], 0.0))),
        };
        Ok(best.map(|(chosen, confidence)| Decision {
            target_id: chosen.id.clone(),
            confidence,
            reason: "chosen on this Mac".into(),
            message: phrases::instruction_splits(transcript)
                .into_iter()
                .find(|(address, _)| is_address(address, &chosen.display()))
                .map(|(_, message)| message.to_owned()),
        }))
    }
}

impl Local<'_> {
    /// Which window `text` asks for and how sure that is. `may_be_none` allows for
    /// a text that doesn't say.
    fn ask<'c>(
        &self,
        text: &str,
        candidates: &[&'c Candidate],
        may_be_none: bool,
    ) -> Result<Option<(&'c Candidate, f64)>> {
        if candidates.is_empty() {
            return Ok(None);
        }
        let mut windows: Map<String, Value> = candidates
            .iter()
            .take(MAX_OPTIONS)
            .map(|c| (c.id.clone(), c.display().into()))
            .collect();
        if may_be_none {
            windows.insert(
                NONE.into(),
                "The dictation does not say which app or window it should be typed into".into(),
            );
        }
        let questions = json!({
            "names_one": {
                "type": "choice",
                "instructions": "Does this dictated text say which app or window to write it in, \
                                 or whom to send it to?",
                "criteria": {
                    "yes": "It addresses a place or person: 'in Slack, tell the team...', 'write \
                            this in WhatsApp', 'ask ChatGPT...', 'Claude Code ko bolo...'.",
                    "no": "It is only the message. An app may be its topic: 'add a Slack \
                           integration', 'why is WhatsApp slow?', 'fix the bug'.",
                },
            },
            "target": {
                "type": "choice",
                "instructions": "The user dictated this text to be typed into one of their open \
                                 windows. Which window did they ask for?",
                "criteria": windows,
            },
        });
        let answers = self
            .0
            .ask(&json!({"dictation": text}), &questions, LOCAL_PATIENCE)
            .context("the model on this Mac didn't answer")?;
        let names_one = answers["names_one"]["probabilities"]["yes"].as_f64();
        let target = Choice::deserialize(&answers["target"])?;
        tracing::info!(
            "names a window? {:.2}, sure of which: {:.2}",
            names_one.unwrap_or(0.0),
            target.confidence
        );
        if may_be_none && (target.choice == NONE || names_one.is_none_or(|p| p < 0.5)) {
            return Ok(None);
        }
        let chosen = candidates
            .iter()
            .find(|c| c.id == target.choice)
            .context("the model chose a window that doesn't exist")?;
        Ok(Some((chosen, target.confidence)))
    }
}

/// Whether `words` only say where to type, such as "In Slack," or "Write this in
/// Slack." for a Slack window. "Close Slack," is part of the message.
fn is_address(words: &str, window: &str) -> bool {
    let words_of = |text: &str| -> Vec<String> {
        text.split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(str::to_lowercase)
            .collect()
    };
    let heard = words_of(words);
    let mut rest: Vec<&str> = heard.iter().map(String::as_str).collect();
    if let [
        "write" | "type" | "send" | "put" | "paste",
        "this" | "it",
        ..,
    ] = rest[..]
    {
        rest.drain(..2);
    }
    let ["in" | "on" | "to" | "hey", name @ ..] = &rest[..] else {
        return false;
    };
    // Without spaces, because "Open Code" is "OpenCode".
    let name: String = name
        .iter()
        .filter(|w| !matches!(**w, "the" | "my" | "app" | "window" | "session"))
        .copied()
        .collect();
    words.ends_with([',', '.', ':', ';', '!', '।'])
        && name.len() > 2
        && words_of(window).concat().contains(&name)
}

/// Runs the tiers in order: the alias the user said, the window they described,
/// the pinned alias, then the focused input. If Jev fails they may have named a
/// window nobody understood, so `None` makes the caller ask.
pub async fn decide(
    config: &Config,
    judge: Option<&Judge>,
    spoken: Option<&str>,
    pinned: Option<&str>,
    transcript: &str,
    candidates: &[Candidate],
) -> Result<Option<Decision>> {
    if spoken.is_none() && config.jev.enabled {
        let answer = match judge {
            Some(judge) if config.jev.on_this_mac => {
                Local(judge).route(transcript, candidates).await
            }
            // Never ask online instead.
            None if config.jev.on_this_mac => Ok(None),
            _ => match Jev::new(&config.jev) {
                Ok(jev) => jev.route(transcript, candidates).await,
                Err(e) => Err(e),
            },
        };
        match answer {
            Ok(None) => {}
            // Many messages mention an app. On a guess they stay where the speaker is.
            Ok(Some(d)) if is_guessed_app(config, &d, candidates) => {
                tracing::info!("not sure that another app was meant");
            }
            Ok(Some(d)) => return Ok(Some(prefer_current(config, d, candidates))),
            Err(e) => {
                // Then it goes where the speaker is.
                tracing::warn!("Jev failed: {e:#}");
            }
        }
    }
    let alias = spoken.or(pinned);
    Rules { config, alias }.route(transcript, candidates).await
}

fn is_guessed_app(config: &Config, decision: &Decision, candidates: &[Candidate]) -> bool {
    decision.confidence < config.jev.min_confidence
        && candidates
            .iter()
            .any(|c| c.id == decision.target_id && c.is_app())
}

/// If it is unsure which window of the app the speaker is in was meant, it is the
/// one they are in. Another box of that window is worth asking about.
fn prefer_current(config: &Config, decision: Decision, candidates: &[Candidate]) -> Decision {
    let chosen = candidates.iter().find(|c| c.id == decision.target_id);
    let current = candidates.iter().find(|c| c.is_focused);
    match (chosen, current) {
        (Some(chosen), Some(current))
            if decision.confidence < config.jev.min_confidence
                && !chosen.id.starts_with(BOX_ID)
                && chosen.app_name == current.app_name =>
        {
            Decision {
                target_id: current.id.clone(),
                confidence: 1.0,
                reason: "the window of that app you are in".into(),
                message: decision.message,
            }
        }
        _ => decision,
    }
}

/// Tier 3: whether to go ahead after a preview, rather than hold and ask.
pub fn is_sure(config: &Config, decision: &Decision, candidate: &Candidate) -> bool {
    candidate.is_editable && decision.confidence >= config.jev.min_confidence
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn without_jev_it_goes_where_the_speaker_is() {
        let mut config = Config::parse(include_str!("../config.example.toml")).unwrap();
        // Nothing listens there, so Jev fails.
        config.jev.url = "http://127.0.0.1:9/".into();
        config.jev.api_key_env = String::new();
        config.jev.on_this_mac = false;
        config.jev.enabled = true;
        let mut only = candidate("box-0", "com.a", "A");
        (only.is_focused, only.is_editable) = (false, true);
        let decision = decide(&config, None, None, None, "Fix it.", &[only.clone()]).await;
        assert_eq!(decision.unwrap().unwrap().target_id, "box-0");

        let mut focused = candidate("b", "com.b", "B");
        (focused.is_focused, focused.is_editable) = (true, true);
        let decision = decide(&config, None, None, None, "Fix it.", &[only, focused]).await;
        assert_eq!(decision.unwrap().unwrap().target_id, "b");
    }

    fn candidate(id: &str, bundle: &str, title: &str) -> Candidate {
        Candidate {
            id: id.into(),
            app_name: "App".into(),
            bundle_id: bundle.into(),
            window_title: title.into(),
            ax_role: "AXTextArea".into(),
            ax_label_or_placeholder: String::new(),
            is_editable: true,
            is_focused: false,
            recency_rank: 0,
        }
    }

    fn windows() -> Vec<Candidate> {
        let mut all = vec![
            candidate("term", "com.apple.Terminal", "✳ Claude Code"),
            candidate("slack", "com.tinyspeck.slackmacgap", "general"),
            candidate("chrome", "com.google.Chrome", "Docs"),
            candidate("brave", "com.brave.Browser", "News"),
        ];
        all[0].is_focused = true;
        all
    }

    async fn pick(config: &str, alias: Option<&str>, all: &[Candidate]) -> Option<(String, bool)> {
        let mut config = Config::parse(config).unwrap();
        config.jev.enabled = config.jev.url.contains(":1/");
        let d = decide(&config, None, alias, None, "hi", all)
            .await
            .unwrap()?;
        let c = all.iter().find(|c| c.id == d.target_id).unwrap();
        let sure = is_sure(&config, &d, c);
        Some((d.target_id, sure))
    }

    #[test]
    fn only_words_that_name_the_window_may_be_cut() {
        let slack = "Slack / general / Message to #general";
        for (words, expected) in [
            ("In Slack,", true),
            ("Write this in Slack.", true),
            ("Hey Slack,", true),
            ("In Slack", false),
            ("Close Slack,", false),
            ("In the settings,", false),
            ("tell the team the build is fixed.", false),
            ("The Slack login is broken since the last update.", false),
        ] {
            assert_eq!(is_address(words, slack), expected, "{words}");
        }
        assert!(is_address("Write this in Open Code.", "OpenCode"));
        assert!(!is_address(
            "Write this in Open Code.",
            "Visual Studio Code"
        ));
    }

    #[test]
    fn choices_read_like_sentences() {
        let mut c = candidate("a", "b", "Agents");
        assert_eq!(c.describe(), "App: window “Agents”");
        c.ax_label_or_placeholder = "Chat Input (Agent), edit files i".into();
        assert_eq!(c.describe(), "App: “Chat Input (Agent)” in window “Agents”");
        c.window_title = "Flat no 2A, a very long title".into();
        assert!(c.describe().ends_with("in window “Flat no 2A, a very l…”"));
    }

    #[tokio::test]
    async fn tier_one_rules() {
        let all = windows();
        let yes = |id: &str| Some((id.to_owned(), true));
        assert_eq!(pick("", None, &all).await, yes("term"));
        assert_eq!(pick("", Some("claude"), &all).await, yes("term"));
        assert_eq!(pick("", Some("slack"), &all).await, yes("slack"));
        // Two browsers: a guess, never sent without asking.
        assert_eq!(
            pick("", Some("browser"), &all).await,
            Some(("chrome".into(), false))
        );
        // An alias with no window must not fall back to the focused input.
        assert_eq!(pick("", Some("cursor"), &all).await, None);
    }

    #[tokio::test]
    async fn uneditable_target_is_never_sure() {
        let mut all = windows();
        all[0].is_editable = false;
        assert_eq!(pick("", None, &all).await, Some(("term".into(), false)));
    }

    #[test]
    fn jev_url_must_be_private() {
        for (url, ok) in [
            ("https://example.com/v1", true),
            ("http://localhost:1/v1", true),
            ("http://example.com/v1", false),
            ("http://127.0.0.1.example.com/v1", false),
        ] {
            let mut config = Config::parse("").unwrap().jev;
            config.url = url.into();
            assert_eq!(Jev::new(&config).is_ok(), ok, "{url}");
        }
    }

    fn answers(window: (&str, f64), part: (&str, f64), start: (&str, f64), kind: &str) -> Value {
        let answer =
            |(choice, confidence): (&str, f64)| json!({"choice": choice, "confidence": confidence});
        json!({"answers": {
            "target": answer(window),
            "instruction": answer(part),
            "text": answer(start),
            "kind": answer((kind, 0.9)),
        }})
    }

    #[test]
    fn jev_answers_become_decisions() {
        let text = "Put this in Slack, hello team";
        let all = windows();
        let parse = |reply: &Value| parse_answers(reply, text, &all, 0.55).unwrap();
        let (slack, all_text) = (("slack", 0.9), ("all", 0.9));

        let d = parse(&answers(slack, ("p0", 0.8), all_text, "type")).unwrap();
        assert_eq!((d.target_id.as_str(), d.confidence), ("slack", 0.9));
        assert_eq!(d.message.as_deref(), Some("hello team"));
        let d = parse(&answers(slack, ("none", 0.8), ("w4", 0.8), "type")).unwrap();
        assert_eq!(d.message.as_deref(), Some("team"));

        let none = answers(("none", 0.9), ("p0", 0.8), all_text, "type");
        assert_eq!(parse(&none), None);
        // An app that the message is only about.
        let topic = answers(slack, ("p0", 0.8), ("w4", 0.8), "message");
        assert_eq!(parse(&topic), None);
        // Even when that is only a little more likely.
        let mut unsure = topic;
        unsure["answers"]["kind"]["confidence"] = json!(0.38);
        assert_eq!(parse(&unsure), None);

        // No words say where to type, so it is for the window they are in.
        for part in [("p0", 0.4), ("none", 0.9), ("p99", 0.9)] {
            let reply = answers(slack, part, all_text, "type");
            assert_eq!(parse(&reply), None, "{part:?}");
        }
    }

    #[test]
    fn an_unsure_choice_within_the_current_app_is_the_current_window() {
        let config = Config::parse("").unwrap();
        let mut all = windows();
        all[0].is_focused = true;
        all[1].app_name = all[0].app_name.clone();
        all[2].app_name = "Another".into();
        let choose = |i: usize, confidence| {
            let decision = Decision {
                target_id: all[i].id.clone(),
                confidence,
                reason: String::new(),
                message: None,
            };
            prefer_current(&config, decision, &all).target_id
        };
        assert_eq!(choose(1, 0.4), all[0].id);
        assert_eq!(choose(1, 0.9), all[1].id);
        assert_eq!(choose(2, 0.4), all[2].id);
        all[1].id = format!("{BOX_ID}1");
        let decision = Decision {
            target_id: all[1].id.clone(),
            confidence: 0.4,
            reason: String::new(),
            message: None,
        };
        let kept = prefer_current(&config, decision, &all);
        assert_eq!((kept.target_id, kept.confidence), (all[1].id.clone(), 0.4));
    }

    #[tokio::test]
    async fn on_this_mac_never_asks_online() {
        let config = Config::parse(
            "[jev]\nenabled = true\non_this_mac = true\nurl = \"http://127.0.0.1:9/x\"",
        )
        .unwrap();
        let mut all = windows();
        all[0].is_focused = true;
        // Asking the unreachable server would end in `None`.
        let decision = decide(&config, None, None, None, "Fix the bug.", &all).await;
        assert_eq!(decision.unwrap().unwrap().target_id, all[0].id);
    }

    #[test]
    fn words_before_a_message_can_be_an_instruction_that_follows() {
        let text = "Fix it. Write this in Slack.";
        let reply = answers(("slack", 0.9), ("p1", 0.9), ("w1", 0.6), "type");
        let d = parse_answers(&reply, text, &windows(), 0.55).unwrap();
        assert_eq!(d.unwrap().message.as_deref(), Some("Fix it."));
    }

    #[test]
    fn an_app_is_only_a_guess_below_the_limit() {
        let config = Config::parse("").unwrap();
        let mut all = windows();
        all.extend(app_choices(&["Safari".into()]));
        let is_guessed = |id: &str, confidence| {
            let decision = Decision {
                target_id: id.into(),
                confidence,
                reason: String::new(),
                message: Some("half of it".into()),
            };
            is_guessed_app(&config, &decision, &all)
        };
        let app = all.last().unwrap().id.clone();
        assert!(is_guessed(&app, 0.49));
        assert!(!is_guessed(&app, 0.9));
        assert!(!is_guessed(&all[0].id, 0.49));
    }

    #[test]
    fn a_command_needs_a_clear_kind_and_a_known_place() {
        let one = candidate("box-0", "b", "Shop");
        let parse = |kind: &str, sure: f64, id: &str, boxes: &[&Candidate]| {
            let reply = json!({"answers": {
                "app": {"choice": "a1", "confidence": 0.9},
                "kind": {"choice": kind, "confidence": sure},
                "box": {"choice": id, "confidence": 0.9},
                "after": {"choice": "return", "confidence": 0.9},
            }});
            parse_command(&reply, 2, boxes).unwrap()
        };
        let write = Command::Write("box-0".into(), After::Return);
        assert_eq!(parse("write", 0.9, "box-0", &[&one]), Some(write));
        assert_eq!(parse("write", 0.4, "box-0", &[&one]), None);
        assert_eq!(parse("write", 0.9, "box-7", &[&one]), None);
        assert_eq!(parse("write", 0.9, "box-0", &[]), None);
        assert_eq!(parse("open", 0.9, "", &[]), Some(Command::Open(1)));
        assert_eq!(parse("click", 0.9, "", &[]), Some(Command::Click));
        assert_eq!(parse("message", 0.9, "", &[]), Some(Command::Message));
        assert_eq!(parse("message", 0.4, "", &[]), None);
        assert_eq!(parse("steps", 0.9, "", &[]), Some(Command::Steps));
        let to = |language: &str| {
            let reply = json!({"answers": {
                "app": {"choice": "none", "confidence": 0.9},
                "kind": {"choice": "language", "confidence": 0.9},
                "language": {"choice": language, "confidence": 0.9},
            }});
            parse_command(&reply, 2, &[]).unwrap()
        };
        let hindi = Languages::Only(Language::Hindi);
        assert_eq!(to("hindi"), Some(Command::Language(Some(hindi))));
        assert_eq!(to("both"), Some(Command::Language(Some(Languages::Both))));
        assert_eq!(to("unclear"), Some(Command::Language(None)));
        let cut = json!({"answers": {
            "app": {"choice": "none", "confidence": 0.9},
            "kind": {"choice": "write", "confidence": 0.9},
            "cut": {"choice": "cut", "confidence": 0.9},
        }});
        let unfinished = parse_command(&cut, 2, &[]).unwrap();
        assert_eq!(unfinished, Some(Command::Unfinished));
    }

    #[test]
    fn jev_sees_boxes_of_this_window_and_apps() {
        let mut search = candidate("box-0", "b", "Shop");
        search.ax_label_or_placeholder = "Search products".into();
        let expected = "The text box “Search products” in the current window";
        assert_eq!(search.option(), expected);
        let apps = app_choices(&["Mail".into()]);
        assert_eq!(apps[0].option(), "The app Mail");
        assert!(apps[0].is_app() && !search.is_app());
    }

    #[test]
    fn bad_jev_answers_are_refused() {
        let all = windows();
        for bad in [
            answers(("nope", 0.9), ("p0", 0.9), ("all", 0.9), "type"),
            answers(("slack", 7.0), ("p0", 0.9), ("all", 0.9), "type"),
            json!({"answers": {}}),
            json!("slack"),
        ] {
            assert!(parse_answers(&bad, "a, b", &all, 0.55).is_err(), "{bad}");
        }
    }

    #[test]
    fn candidate_json_has_the_documented_fields() {
        let json = serde_json::to_value(candidate("a", "b", "c")).unwrap();
        let mut keys: Vec<_> = json.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                "app_name",
                "ax_label_or_placeholder",
                "ax_role",
                "bundle_id",
                "id",
                "is_editable",
                "is_focused",
                "recency_rank",
                "window_title"
            ]
        );
    }

    /// Made-up sentences, to compare Jev with an LLM: what was said, and what it asks.
    #[tokio::test]
    #[ignore = "needs both API keys, and costs a little"]
    async fn jev_and_the_llm_decide_alike() {
        let named = |id: &str, name: &str, is_focused: bool| Candidate {
            ax_label_or_placeholder: name.into(),
            is_focused,
            ..candidate(id, "com.example", "A window")
        };
        let code = [
            named("box-0", "Terminal 3, Claude Code", true),
            named("box-1", "Chat with Copilot", false),
        ];
        let video = [
            named("box-0", "Search", false),
            named("box-1", "Add a comment...", false),
        ];
        let apps = ["Safari", "Notes", "OpenCode", "Mail", "Music", "Slack"].map(String::from);
        let commands = [
            ("Open Safari.", "Open(0)"),
            ("Notes khol do.", "Open(1)"),
            ("Switch to Slack.", "Open(5)"),
            ("Can you open the music app?", "Open(4)"),
            ("Play the first video.", "Click"),
            ("Press the subscribe button.", "Click"),
            ("Pehla video chala do.", "Click"),
            ("Go to the next page.", "Click"),
            ("Search for lofi songs.", "Write(\"box-0\", Return)"),
            ("Bollywood gaane search karo.", "Write(\"box-0\", Return)"),
            (
                "Write a nice comment on this video.",
                "Write(\"box-1\", Send)",
            ),
            (
                "Comment that this was very helpful.",
                "Write(\"box-1\", Send)",
            ),
            ("Open YouTube, search for jazz and play one.", "Steps"),
            ("Go to wikipedia and look up tigers.", "Steps"),
            (
                "Change the Rino language to Hindi.",
                "Language(Some(Only(Hindi)))",
            ),
            (
                "Rino ki language English kar do.",
                "Language(Some(Only(English)))",
            ),
        ];
        let messages = [
            "Open a new branch and push the changes.",
            "Search the code for unused functions.",
            "Click handling is broken on the login page, fix it.",
            "Write a comment above that function.",
            "Go to the settings file and change the timeout.",
            "Why does it open Safari when I say open YouTube?",
            "Add a feature to change the language by voice.",
            "Switch to the main branch.",
            "Is line ko delete kar do.",
            "The play button doesn't work.",
        ];
        let controls = [
            "button Back",
            "button Search",
            "link Home",
            "link Shorts",
            "button Sign in",
            "link Lofi beats to study to, 3 hours",
            "link Jazz for rainy days, 1 hour",
            "link Piano covers, 40 minutes",
            "button Subscribe",
            "button Like this video",
            "button Dislike this video",
            "button Share",
            "button Save to playlist",
            "button Settings",
            "button Full screen",
            "button Mute",
            "link Next",
            "link Previous",
            "button Clear",
            "button Comment",
        ]
        .map(String::from);
        let clicks = [
            ("Play the first video.", 5),
            ("Play the jazz one.", 6),
            ("Pehla video chala do.", 5),
            ("Subscribe to this channel.", 8),
            ("Like this.", 9),
            ("Make it full screen.", 14),
            ("Go to the next page.", 16),
            ("Go back.", 0),
            ("Post the comment.", 19),
            ("Awaaz band karo.", 15),
        ];
        let boxes = [
            ("Why does the build fail after the last commit?", "box-0"),
            ("Fix the header and push it.", "box-0"),
            ("Ye test kyun fail ho raha hai?", "box-0"),
        ];
        let desk = [
            named("box-0", "Terminal 3, Claude Code", false),
            named("box-1", "Search files by name", false),
            named("box-2", "Commit message", false),
        ];
        let jev = Config::parse("").unwrap().jev;
        let llm = Config::parse("[jev]\nthrough_llm = true").unwrap().jev;
        for (name, config) in [("Jev", jev), ("LLM", llm)] {
            let jev = Jev::new(&config).unwrap();
            let mut times: Vec<u128> = Vec::new();
            let (mut done, mut typed, mut clicked, mut placed) = (0, 0, 0, 0);
            for (said, wanted) in commands {
                let scene = Scene {
                    app: "Safari",
                    title: "Lofi mix",
                    boxes: video.iter().collect(),
                };
                let start = std::time::Instant::now();
                let got = jev.command(said, false, &apps, &scene).await;
                times.push(start.elapsed().as_millis());
                let got = got.map_or_else(
                    |e| format!("{e:#}"),
                    |c| c.map_or("None".into(), |c| format!("{c:?}")),
                );
                done += usize::from(got == wanted);
                if got != wanted {
                    println!("{name}: {said} -> {got}, not {wanted}");
                }
            }
            for said in messages {
                let scene = Scene {
                    app: "Visual Studio Code",
                    title: "rino",
                    boxes: code.iter().collect(),
                };
                let start = std::time::Instant::now();
                let got = jev.command(said, false, &apps, &scene).await;
                times.push(start.elapsed().as_millis());
                let is_message = matches!(got, Ok(None | Some(Command::Message)));
                typed += usize::from(is_message);
                if !is_message {
                    println!("{name}: {said} -> {got:?}, not a message");
                }
            }
            for (said, wanted) in clicks {
                let start = std::time::Instant::now();
                let got = jev.click(said, "Safari", &controls).await;
                times.push(start.elapsed().as_millis());
                let is_right = matches!(got, Ok(Some(i)) if i == wanted);
                clicked += usize::from(is_right);
                if !is_right {
                    println!("{name}: click {said} -> {got:?}, not {wanted}");
                }
            }
            for (said, wanted) in boxes {
                let start = std::time::Instant::now();
                let got = jev.box_for(said, &desk.iter().collect::<Vec<_>>()).await;
                times.push(start.elapsed().as_millis());
                placed += usize::from(matches!(&got, Ok(Some(d)) if d.target_id == wanted));
            }
            times.sort_unstable();
            println!(
                "{name}: actions {done}/{}, messages {typed}/{}, clicks {clicked}/{}, boxes {placed}/{}, median {} ms, 9 of 10 within {} ms",
                commands.len(),
                messages.len(),
                clicks.len(),
                boxes.len(),
                times[times.len() / 2],
                times[times.len() * 9 / 10],
            );
        }
    }
}

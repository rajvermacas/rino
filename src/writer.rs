//! Turns a spoken request, such as "comment great video", into the text for a box.
//! An LLM does this, and it also decides what is a request and what is a message.

use crate::{config::LlmConfig, macos::settings, router, setup, speech::Language};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{
    sync::OnceLock,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

const PROMPT: &str = "\
You turn a spoken request into the exact text to put into one text box. Speech recognition may \
have misheard a word.
Keep the speaker's own words and language, word for word, without the part that only says what \
to do. Reword only if they ask for a style, or describe a text instead of giving it. Drop what \
they take back. Write addresses the way they are typed. Never add facts. Answer with the text only.
Search box, \"look for a blue lamp\" -> blue lamp
Reply box, \"answer that we agree with the plan\" -> We agree with the plan
Reply box, \"thank them nicely for the flowers\" -> Thank you so much for the beautiful flowers!
Search box, \"find a tent, sorry, a sleeping bag\" -> sleeping bag
Chat, \"usse kaho main ghar par hoon\" -> main ghar par hoon
Web address, \"example dot org slash help\" -> example.org/help";

const PLAN: &str = r#"You split a spoken request to a voice app on a Mac into steps. Speech recognition may have misheard words, so correct names of apps, sites and well-known things.
Answer only with JSON: {"steps": [...]}. Each step is one of:
{"site": "https://..."} goes to a website. Use the real address. Only for websites that are named.
{"do": "..."} is one action in the window in front then: open an app, click one thing, press Escape, or write into one box. Use the speaker's words, but make each step clear by itself, without "it" or "one of them".
A search is one step, not a click and a typing. Leave out opening a browser if a website follows and no browser is named. Never add steps that were not asked for.
"open Chrome, go to wikipedia and look up tigers" -> {"steps":[{"do":"open Chrome"},{"site":"https://www.wikipedia.org"},{"do":"search for tigers"}]}
"open Reddit and look for cat pictures" -> {"steps":[{"site":"https://www.reddit.com"},{"do":"search for cat pictures"}]}
"search for jazz and play one of them" -> {"steps":[{"do":"search for jazz"},{"do":"play the first jazz video or song in the results"}]}
"start a new chat and ask how tides work" -> {"steps":[{"do":"start a new chat"},{"do":"ask how tides work"}]}
"close the side chat and ask it to check the logs" -> {"steps":[{"do":"press Escape to close the side chat"},{"do":"ask the assistant to check the logs"}]}
"close this side chat and ask in a side chat why the tests are slow" -> {"steps":[{"do":"press Escape to close the side chat"},{"do":"ask in a side chat why the tests are slow"}]}
A side chat isn't opened first: asking in it is a single step that says so."#;
/// It says what each answer is for and leaves the judgement to the LLM. Lists of phrases
/// did no better in tests, and a wrong rule among them made it ignore closing words.
const READ: &str = r#"You sit between a speaker and the text boxes on their screen, like a good human typist. They dictate freely, usually a message for an AI assistant in one of the boxes, and pause to think. At each pause you get all they have said so far for this message, the app and window in front, its boxes, and the apps on this Mac. Understand what they mean and what they want to happen now.

The words come from a weak speech recogniser. It mishears words and names, and its punctuation and capitals only show where they paused, never whether they are finished. They may speak English, Hindi or both.

Answer only with JSON:
{"kind": "message" | "open" | "click" | "write" | "steps" | "escape" | "language" | "hello" | "note", "what": text or null, "ending": the last sentence as they meant it, "state": "cut" | "open" | "done" | "send", "why": string | null, "leave_out": [...], "side": string | null, "box": number | null, "text": string | null, "begun": string | null}

kind - who should act on the words, the reader of a box or you?
"message": the reader. Nearly always. Look at the app and window: in a code editor, a terminal or a chat with an assistant, the reader is an assistant that can search, write, open, run and change things itself, so work is for it. Questions, answers and remarks are messages everywhere.
The others are for you to do, on this Mac, now, when the words only make sense as using the Mac or the page in front. "open": bring up an app; what: its exact name in apps. "click": use one control of this window or page, whatever it does, such as moving on or starting something new. "write": make up a text or do a search in a box of this window, not what they dictated themselves: that stays a message, also when they say which box, app or terminal to send it to; box: which one, always; what: "return" for a search or chat, "send" for a comment, reply or mail, which a button posts, "nothing" for a form or note. "escape": press the Esc key once in this window. They name the key, or they want to get out of, close or cancel the side chat (btw) that is open beside the conversation. Asking something in a side chat is a message, and so is wanting to open one, which is never a click: until they say what to ask in it, its state is "cut". So is anything about the Esc key that the reader should explain, build or fix. "steps": more than one of these, one after another, or one of these and then something for the reader, or a website to go to. "language": change the language you, the voice app Rino, listen for; what: "english", "hindi" or null.
"hello": they only want to know whether you, Rino, are on and hear them: a bare greeting, or asking if you are there or can hear them, with nothing for the reader. Once they add anything for the reader, it is a message.
"note": they want you, Rino, to keep something for them in their own notes. They may ask before or after saying it: in "the cache is too small, make a note of it", the note is all that came before. With a separate message before the note, it is still "note", not "steps", and that message is begun. You only write down what they say: if the reader has to find out, or do some work, to know what to note, all of it is a message. So is noting or documenting something in a file, app or project of the reader, and talking about notes. If they stop before saying what to note, as in "make a note that", the state is "cut"; if they ask to note "it" or "this" and nothing was said before, it is "done" and text null.
If the input has step true, it is one step of a request: never "steps".

state - are they done speaking? Look at how the last sentence ends, not at how good the message is. People speak loosely: they ramble, repeat themselves, start over, change the subject and leave earlier sentences broken. None of that makes a message unfinished. You don't see the conversation, so the reader may well know what "it" or "the other one" is, and misheard words hide a sense that was there: that isn't for you to judge.
"send": they told you, in any words, to send it or that they are finished. This holds even if the words before it end in the middle or make no sense. It has to be said to you about this message, not be part of what the reader should do or know.
"cut": the last sentence stops in the middle, so that words must still follow, or they end by telling you that they are still thinking or to wait. Also when the whole, with misheard words put right, makes no sense to anyone: loose remarks that have nothing to do with each other, or only the way into a point that is still missing, such as what it is not about or what they are going to talk about.
"open": the last sentence is whole, but it only leads up to something they have clearly announced and not said yet.
"done": everything else. When in doubt, "done". An answer, a choice, a yes, or a no to something the reader did or said is whole, however short.

why - only when the state is "cut" or "open": tell the speaker what you are still waiting for, in plain English and at most 12 words, naming the words of theirs that made you think so. Otherwise null.

leave_out - the parts said to you rather than to the reader, copied exactly: where to put it, the request to note it, that it should be sent, thinking aloud to you. Nothing else.

side - only for a message: the words, copied exactly, with which they ask for it to go in a side chat, a separate quick question beside the main conversation with the assistant. They may call it a side chat or "btw", which the recogniser may mishear, and both mean the same. It belongs to the conversation they are in, such as the one in the terminal. Another chat panel in the window, such as Copilot, is not a side chat: they name it when they want it. Not again in leave_out, and not in text. If they are only talking about side chats, or don't mention one, null.

box - the box they tell you to use, if they do; otherwise null for a message. A terminal with a sign such as ✳ or ◑ in its name runs Claude Code.

text - for a message or a note, unless its state is "cut": the message or note they meant, without asking you to note it, as a skilled writer would type it for them. You get a recogniser's guess at the sounds. It writes wrong words as neatly as right ones, with capitals like names, so neat is no proof. Whenever a word or name is odd for this speaker, this reader or the sentence, say it aloud and find what sounds like it and does make sense; technical words and products are misheard most. Then make it clear and well put: no fillers, repetitions or false starts, the last version where they corrected themselves, sentences in good order. Keep all they ask, state and doubt, and add nothing of your own, no answers. Same language in the same alphabet, so Hindi in Latin letters stays in Latin letters. Otherwise null.

begun - only when you are to do something: a separate message to the reader that they had begun before they asked you, so that it isn't lost. What you are to do, search for, write or note is no such message. Otherwise null."#;

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// Broken off, or more was announced.
    Cut,
    /// Whole sentences, but maybe not what the speaker is getting at.
    Open,
    Done,
    /// They said to send it now.
    Send,
}

/// What the speaker wants with their words.
#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// To have them typed.
    #[default]
    Message,
    /// To open the app called `what`.
    Open,
    /// To click something in the window.
    Click,
    /// To have something written into a box, with `what` to do after it.
    Write,
    /// Several of these.
    Steps,
    /// To have the Esc key pressed, which closes a side chat.
    Escape,
    /// To be understood in the language `what`.
    Language,
    /// To know whether Rino hears them.
    Hello,
    /// To have them kept in Apple Notes.
    Note,
}

/// What the speaker sees.
#[derive(Clone, Debug, Default)]
pub struct Scene {
    pub app: String,
    pub title: String,
    pub boxes: Vec<String>,
    /// Those that can be opened.
    pub apps: Vec<String>,
}

/// What a message looks like at a pause.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Reading {
    #[serde(default)]
    pub kind: Kind,
    pub what: Option<String>,
    pub state: State,
    /// What is still missing, for the speaker, if it is cut off or may go on.
    #[serde(default)]
    pub why: Option<String>,
    #[serde(default)]
    leave_out: Vec<String>,
    /// The words that ask for a side chat.
    #[serde(default)]
    side: Option<String>,
    /// The number of the box that the speaker named, from 1.
    #[serde(rename = "box")]
    pub place: Option<usize>,
    /// The message with better spelling, grammar and wording, if it isn't cut off.
    #[serde(default)]
    text: Option<String>,
    /// A message that was begun before a request.
    begun: Option<String>,
}

impl State {
    /// What to tell the speaker about it. Short, because it stands beside the buttons.
    pub fn name(self) -> &'static str {
        match self {
            Self::Cut => "Incomplete",
            Self::Open => "Maybe more",
            Self::Done => "Complete",
            Self::Send => "Complete",
        }
    }
}

/// The command of coding agents for a side chat.
pub const SIDE_CHAT: &str = "/btw";

/// `part` for comparing: the LLM may write a capital or the punctuation differently.
fn core(part: &str) -> String {
    let is_edge = |c: char| c.is_whitespace() || c.is_ascii_punctuation();
    part.trim_matches(is_edge).to_ascii_lowercase()
}

impl Reading {
    /// Whether some of the words were for Rino, maybe where to type. Closing words
    /// don't count.
    pub fn has_instruction(&self) -> bool {
        let side = core(self.side().unwrap_or_default());
        let parts = self.leave_out.iter().map(|p| core(p));
        let parts = parts.filter(|p| !p.is_empty() && !side.contains(p.as_str()));
        parts.count() > usize::from(self.state == State::Send)
    }

    /// The words that ask for a side chat, if there are any.
    fn side(&self) -> Option<&str> {
        self.side
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// `message` as it is typed: coding agents answer it in a side chat after `/btw`.
    pub fn typed(&self, said: &str) -> String {
        let message = self.message(said);
        if self.side().is_none() || message.is_empty() || message.starts_with(SIDE_CHAT) {
            return message;
        }
        format!("{SIDE_CHAT} {message}")
    }

    /// `said` without the closing words at its end.
    pub fn without_closing<'a>(&self, said: &'a str) -> &'a str {
        let last = self.leave_out.last().filter(|_| self.state == State::Send);
        let closing = last.map(|p| core(p));
        let at = closing.filter(|c| !c.is_empty()).and_then(|closing| {
            let start = said.to_ascii_lowercase().rfind(&closing)?;
            let after = &said[start + closing.len()..];
            let is_word = !said[..start].ends_with(char::is_alphanumeric);
            (is_word && !after.contains(char::is_alphanumeric)).then_some(start)
        });
        at.map_or(said, |start| said[..start].trim_end())
    }

    /// The message that the speaker had begun before a request.
    pub fn begun(&self) -> Option<&str> {
        let begun = self.begun.as_deref().map(str::trim);
        begun.filter(|t| self.kind != Kind::Message && t.contains(char::is_alphanumeric))
    }

    /// Makes a message of a request that can't be done: all of it, but no closing words.
    pub fn make_message(&mut self) {
        let closing = self.leave_out.pop().filter(|_| self.state == State::Send);
        self.leave_out = closing.into_iter().collect();
        self.kind = Kind::Message;
        self.place = None;
        self.text = None;
    }

    /// What to type or note for `said`: the tidied text, or the speaker's own words if there
    /// is none or it can't be just that. Empty if all of it was for Rino.
    pub fn message(&self, said: &str) -> String {
        let own = self.own_words(said, " ");
        let tidied = self.text.as_deref().map_or("", str::trim);
        if self.kind == Kind::Note && tidied.contains(char::is_alphanumeric) {
            // With what stays a message, it has to be all that was said.
            let all = format!("{tidied} {}", self.begun().unwrap_or_default());
            let fits = is_tidied(&own, all.trim()) || is_tidied(said, all.trim());
            if fits && !is_missing(&self.own_words(said, ". "), &all) {
                return tidied.to_owned();
            }
            tracing::warn!("noting the speaker's words, not {tidied:?}");
            return own;
        }
        if own.is_empty() || !tidied.contains(char::is_alphanumeric) {
            return own;
        }
        if !is_tidied(&own, tidied) {
            tracing::warn!("typing the speaker's words, not {tidied:?}");
            return own;
        }
        tidied.to_owned()
    }

    /// `said`, word for word, without what was only for Rino. All of it if the LLM
    /// named words that weren't said. `gap` is put where something was left out.
    fn own_words(&self, said: &str, gap: &str) -> String {
        let mut rest = said.to_owned();
        // The LLM may name the same words in both places: only the longer ones count.
        let side_core = core(self.side().unwrap_or_default());
        let parts = self.leave_out.iter().map(String::as_str);
        let parts = parts.filter(|p| !p.trim().is_empty() && !side_core.contains(&core(p)));
        let side = self
            .side()
            .filter(|_| !parts.clone().any(|p| core(p).contains(&side_core)));
        for part in parts.chain(side) {
            let core = core(part);
            let whole = rest.to_ascii_lowercase();
            let found = once(&rest, part).or_else(|| once(&whole, &core));
            let Some(found) = found.filter(|_| !core.is_empty()) else {
                tracing::warn!("not in the message once: {part:?}");
                return said.to_owned();
            };
            rest.replace_range(found, gap);
        }
        if !self.leave_out.is_empty() || side.is_some() {
            rest = rest.trim_start_matches([' ', ',', ':', ';']).to_owned();
        }
        // Only a full stop, for example, is no message.
        if !rest.contains(char::is_alphanumeric) {
            return String::new();
        }
        rest.split_whitespace().collect::<Vec<_>>().join(" ")
    }
}

fn words(text: &str) -> Vec<String> {
    let words = text.split(|c: char| !c.is_alphanumeric());
    words
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Whether something that was said is missing from `new`: most of a sentence, or four words
/// in a row. A single word may be a filler, and repeated words are all there once.
fn is_missing(own: &str, new: &str) -> bool {
    let kept = words(new);
    let is_gone = |w: &String| !kept.contains(w);
    let is_sentence_gone = own.split(['.', '?', '!', '।']).any(|sentence| {
        let said = words(sentence);
        said.len() > 1 && said.iter().filter(|w| is_gone(w)).count() * 2 >= said.len()
    });
    is_sentence_gone || words(own).windows(4).any(|w| w.iter().all(is_gone))
}

/// Whether `new` can be `own` with better wording. Much longer is an addition, much
/// shorter a summary, and mostly other words are an answer.
fn is_tidied(own: &str, new: &str) -> bool {
    let (said, typed) = (words(own), words(new));
    let kept = typed.iter().filter(|w| said.contains(w)).count();
    let (new, own) = (new.chars().count(), own.chars().count());
    new <= own * 3 / 2 + 10 && new * 3 >= own && kept * 2 >= typed.len()
}

/// Where `part` is in `text`, if it is there only once, and not inside a word.
fn once(text: &str, part: &str) -> Option<std::ops::Range<usize>> {
    let start = text.find(part)?;
    let end = start + part.len();
    let is_cut = |a: Option<char>, b: Option<char>| {
        a.zip(b)
            .is_some_and(|(a, b)| a.is_alphanumeric() && b.is_alphanumeric())
    };
    let is_inside = is_cut(text[..start].chars().next_back(), part.chars().next())
        || is_cut(part.chars().next_back(), text[end..].chars().next());
    (text.rfind(part) == Some(start) && !is_inside).then_some(start..end)
}

/// A full stop at the end is at every pause, whatever was meant, so it would mislead the LLM.
/// Cohere, which writes English, only ends whole questions with a question mark. Without it,
/// "And why?" looks cut off. TinyASR, which writes Hindi, isn't that good.
fn without_last_mark(said: &str, language: Language) -> String {
    let words = said.trim_end_matches(|c: char| c.is_whitespace() || ".?!…,।".contains(c));
    let is_question = language == Language::English && said[words.len()..].contains('?');
    format!("{words}{}", if is_question { "?" } else { "" })
}

/// Whether the speaker is finished and what they want: which words are the message and
/// which box it is for, or what to do. `pause` stands for it in the log. Without one, `said`
/// is one step of a request.
pub async fn read(
    config: &LlmConfig,
    said: &str,
    scene: &Scene,
    pause: Option<u64>,
) -> Result<Reading> {
    let boxes: Map<String, Value> = (1..)
        .zip(&scene.boxes)
        .map(|(i, name)| (i.to_string(), name.as_str().into()))
        .collect();
    let said = without_last_mark(said, settings::language());
    let mut input = json!({
        "said": said,
        "boxes": boxes,
        "app": scene.app,
        "window": scene.title,
        "apps": scene.apps,
    });
    if pause.is_none() {
        input["step"] = true.into();
    }
    reading_of(
        &ask_for(
            config,
            READ,
            &input.to_string(),
            Some(reading_schema()),
            pause,
        )
        .await?,
    )
}

/// The form of a `Reading`.
fn reading_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["kind", "what", "ending", "state", "why", "leave_out", "side", "box", "text", "begun"],
        "properties": {
            "kind": {"enum": ["message", "open", "click", "write", "steps", "escape", "language", "hello", "note"], "type": "string"},
            "what": {"type": ["string", "null"]},
            // Unused: writing it down first makes the LLM judge the state better.
            "ending": {"type": "string"},
            "state": {"enum": ["cut", "open", "done", "send"], "type": "string"},
            // After the state, so that it explains the decision and doesn't change it.
            "why": {"type": ["string", "null"]},
            "leave_out": {"type": "array", "items": {"type": "string"}},
            "side": {"type": ["string", "null"]},
            "box": {"type": ["integer", "null"]},
            "text": {"type": ["string", "null"]},
            "begun": {"type": ["string", "null"]},
        },
    })
}

fn reading_of(text: &str) -> Result<Reading> {
    let object = text.find('{').zip(text.rfind('}'));
    let object = object.and_then(|(from, to)| text.get(from..=to));
    Ok(serde_json::from_str(object.context("no reading")?)?)
}

/// More is a misunderstanding.
const MAX_STEPS: usize = 8;

#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Step {
    Site(String),
    Do(String),
}

/// The steps that `request` asks for, in order.
pub async fn plan(config: &LlmConfig, app: &str, window: &str, request: &str) -> Result<Vec<Step>> {
    let input = json!({"app": app, "window": window, "request": request});
    let text = ask_for(config, PLAN, &input.to_string(), Some(plan_schema()), None).await?;
    steps_of(&text)
}

fn plan_schema() -> Value {
    let step = |name: &str| {
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": [name],
            "properties": {name: {"type": "string"}},
        })
    };
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["steps"],
        "properties": {
            "steps": {"type": "array", "items": {"anyOf": [step("site"), step("do")]}},
        },
    })
}

fn steps_of(text: &str) -> Result<Vec<Step>> {
    // Some models wrap it in a code block.
    let array = text.find('[').zip(text.rfind(']'));
    let array = array.and_then(|(from, to)| text.get(from..=to));
    let steps: Vec<Step> = serde_json::from_str(array.context("the LLM gave no steps")?)?;
    ensure!(
        (1..=MAX_STEPS).contains(&steps.len()),
        "the LLM gave {} steps",
        steps.len()
    );
    Ok(steps)
}

pub async fn write(
    config: &LlmConfig,
    app: &str,
    window: &str,
    text_box: &str,
    request: &str,
) -> Result<String> {
    let input = json!({"app": app, "window": window, "text_box": text_box, "request": request});
    ask(config, PROMPT, &input.to_string()).await
}

/// Muse Ember refuses requests without any reasoning.
fn accepted_effort<'a>(model: &str, effort: &'a str) -> &'a str {
    if model.starts_with("muse") && effort == "none" {
        "minimal"
    } else {
        effort
    }
}

const CHOOSE: &str = r#"You decide for a voice app. You get the state, with what the speaker said, and questions. Each question has instructions and criteria: the possible answers by their id, with what they mean. Speech recognition makes mistakes, so go by the meaning.
Answer only with JSON that has every question's name and the id of the answer that fits best, or null if none does: {"question": "id"}"#;

/// Answers multiple-choice questions. It is sure of every answer.
pub async fn choose(config: &LlmConfig, state: &Value, questions: &Value) -> Result<Value> {
    let input = json!({"state": state, "questions": questions});
    let schema = choice_schema(questions);
    let text = ask_for(config, CHOOSE, &input.to_string(), Some(schema), None).await?;
    let object = text.find('{').zip(text.rfind('}'));
    let object = object.and_then(|(start, end)| text.get(start..=end));
    let chosen: Map<String, Value> = serde_json::from_str(object.context("no choice")?)?;
    let answers: Map<String, Value> = chosen
        .into_iter()
        .map(|(name, id)| {
            let confidence = if id.is_string() { 1.0 } else { 0.0 };
            let choice = id.as_str().unwrap_or("none");
            (name, json!({"choice": choice, "confidence": confidence}))
        })
        .collect();
    Ok(json!({ "answers": answers }))
}

/// Allows only the ids of the criteria, or null.
fn choice_schema(questions: &Value) -> Value {
    let questions = questions.as_object().into_iter().flatten();
    let properties: Map<String, Value> = questions
        .map(|(name, question)| {
            let criteria = question["criteria"].as_object().into_iter().flatten();
            let ids = criteria.map(|(id, _)| Value::from(id.as_str()));
            let ids: Vec<Value> = ids.chain([Value::Null]).collect();
            (
                name.clone(),
                json!({"type": ["string", "null"], "enum": ids}),
            )
        })
        .collect();
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": properties.keys().collect::<Vec<_>>(),
        "properties": properties,
    })
}

/// Every request stands alone: no earlier ones go along.
async fn ask(config: &LlmConfig, prompt: &str, input: &str) -> Result<String> {
    ask_for(config, prompt, input, None, None).await
}

/// The answer has the form of the JSON schema, if there is one.
async fn ask_for(
    config: &LlmConfig,
    prompt: &str,
    input: &str,
    schema: Option<Value>,
    pause: Option<u64>,
) -> Result<String> {
    let model = settings::model();
    let effort = accepted_effort(model, settings::effort());
    let started = Instant::now();
    let answer = post(config, prompt, input, schema, model, effort).await;
    let task = match prompt {
        READ => "read",
        PLAN => "plan",
        CHOOSE => "choose",
        _ => "write",
    };
    // `scripts/rino_eval.py collect` makes test cases of these lines.
    let request = json!({
        "task": task,
        "pause": pause,
        "version": settings::version(),
        "model": model,
        "effort": effort,
        "input": json_or_text(input),
        "answer": answer.as_deref().ok().map(json_or_text),
        "error": answer.as_ref().err().map(|e| format!("{e:#}")),
        "ms": started.elapsed().as_millis() as u64,
    });
    tracing::info!("asked {request}");
    answer
}

fn json_or_text(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|_| text.into())
}

async fn post(
    config: &LlmConfig,
    prompt: &str,
    input: &str,
    schema: Option<Value>,
    model: &str,
    effort: &str,
) -> Result<String> {
    let mut body = json!({
        "model": model,
        "reasoning_effort": effort,
        // Includes the reasoning.
        "max_tokens": 4000,
        "messages": [
            {"role": "system", "content": prompt},
            {"role": "user", "content": input},
        ],
    });
    if let Some(schema) = schema {
        body["response_format"] = json!({
            "type": "json_schema",
            "json_schema": {"name": "answer", "strict": true, "schema": schema},
        });
    }
    let mut post = router::private_client(&config.url, config.timeout_ms)
        .context("llm.url")?
        .post(&config.url)
        .header("User-Agent", concat!("rino/", env!("CARGO_PKG_VERSION")))
        .header("x-opencode-session", session())
        .json(&body);
    if !config.api_key_env.is_empty() {
        let key = setup::api_key(&config.api_key_env)
            .with_context(|| format!("no {}", config.api_key_env))?;
        post = post.bearer_auth(key);
    }
    let reply: Value = post.send().await?.error_for_status()?.json().await?;
    text_of(&reply)
}

fn text_of(reply: &Value) -> Result<String> {
    let choice = &reply["choices"][0];
    ensure!(
        choice["finish_reason"] != "length",
        "the LLM's text was cut off"
    );
    let text = choice["message"]["content"].as_str().unwrap_or("").trim();
    ensure!(!text.is_empty(), "the LLM wrote nothing");
    Ok(text.to_owned())
}

/// OpenCode wants one id for as long as a client runs.
fn session() -> &'static str {
    static SESSION: OnceLock<String> = OnceLock::new();
    SESSION.get_or_init(|| {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        format!(
            "rino-{}-{}",
            std::process::id(),
            now.map_or(0, |d| d.as_millis())
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_english_question_keeps_its_mark() {
        let asked = |said| without_last_mark(said, Language::English);
        assert_eq!(asked("Was it called? And why? "), "Was it called? And why?");
        assert_eq!(asked("Why?!"), "Why?");
        assert_eq!(asked("Merge it to the."), "Merge it to the");
        assert_eq!(asked("Is it on? I think..."), "Is it on? I think");
        assert_eq!(asked("?"), "?");
        assert_eq!(without_last_mark("Kya hua?", Language::Hindi), "Kya hua");
    }

    #[test]
    fn a_choice_allows_only_the_known_ids() {
        let questions = json!({"control": {"criteria": {"c0": "Close", "c1": "New session"}}});
        let schema = choice_schema(&questions);
        assert_eq!(schema["required"], json!(["control"]));
        let allowed = &schema["properties"]["control"]["enum"];
        assert_eq!(*allowed, json!(["c0", "c1", null]));
    }

    #[test]
    fn the_llm_quotes_the_ending_before_it_judges() {
        let schema = reading_schema().to_string();
        let at = |name: &str| schema.find(&format!("\"{name}\":{{")).unwrap();
        assert!(at("kind") < at("ending") && at("ending") < at("state"));
    }

    #[test]
    fn a_request_that_cannot_be_done_is_typed_whole() {
        let answer = r#"{"kind":"write","what":"return","state":"send","leave_out":["search for","send it now"],"box":1,"text":null}"#;
        let mut reading = reading_of(answer).unwrap();
        reading.make_message();
        assert_eq!(
            reading.message("search for jazz send it now"),
            "search for jazz"
        );
        assert_eq!((reading.kind, reading.place), (Kind::Message, None));
    }

    #[test]
    fn steps_are_read_in_order() {
        let steps =
            steps_of("```json\n{\"steps\":[{\"site\":\"https://a.org\"},{\"do\":\"play\"}]}\n```");
        let expected = vec![Step::Site("https://a.org".into()), Step::Do("play".into())];
        assert_eq!(steps.unwrap(), expected);
        assert!(steps_of("[]").is_err());
        assert!(steps_of("I can't").is_err());
        assert!(steps_of("[{\"run\":\"rm\"}]").is_err());
    }

    #[test]
    fn a_side_chat_starts_with_its_command() {
        let said = "Okay, now in a side chat ask what is the meaning of this.";
        let read = |fields: &str| reading_of(&format!(r#"{{"state":"done",{fields}}}"#)).unwrap();
        let side = r#""side":"Okay, now in a side chat ask""#;
        let reading = read(&format!(r#"{side},"text":"What is the meaning of this?""#));
        assert_eq!(reading.typed(said), "/btw What is the meaning of this?");
        // So it goes where the cursor is.
        assert!(!reading.has_instruction());
        let own = "/btw what is the meaning of this.";
        assert_eq!(read(side).typed(said), own);
        let twice = read(&format!(
            r#"{side},"leave_out":["Okay, now in a side chat ask"]"#
        ));
        assert_eq!(twice.typed(said), own);
        assert!(!twice.has_instruction());
        assert_eq!(read(side).typed("Okay, now in a side chat ask"), "");
        // The same words, written differently.
        let btw = read(r#""side":"btw","leave_out":["Btw,"]"#);
        assert_eq!(btw.typed("Btw, what is this?"), "/btw what is this?");
        assert!(!btw.has_instruction());
        assert_eq!(read(r#""side":null"#).typed("Hi there"), "Hi there");
    }

    #[test]
    fn a_message_keeps_the_speakers_words() {
        let read = |s: &str| reading_of(s).unwrap();
        let said = "In the chat, fix, fix the bug.  Send this to the chat.";
        let reading = read(
            r#"```{"state":"done","leave_out":["In the chat,","Send this to the chat."],"box":2}```"#,
        );
        assert_eq!((reading.state, reading.place), (State::Done, Some(2)));
        assert_eq!(reading.message(said), "fix, fix the bug.");
        let without = |part: &str, said: &str| {
            let reading = Reading {
                kind: Kind::Message,
                what: None,
                state: State::Done,
                why: None,
                text: None,
                leave_out: vec![part.into()],
                side: None,
                place: None,
                begun: None,
            };
            reading.message(said)
        };
        assert_eq!(
            without("in the chat:", "In the chat, open .env"),
            "open .env"
        );
        assert_eq!(
            without("Send this to the chat", "Send this to the chat."),
            ""
        );
        // Not said, or not clear which one: nothing is left out.
        for part in ["Repair it.", "fix"] {
            assert_eq!(without(part, said), said);
        }
        assert!(reading_of("done").is_err());
        assert!(reading_of(r#"{"state":"maybe","leave_out":[]}"#).is_err());
    }

    #[test]
    fn a_tidied_text_is_typed_unless_it_is_something_else() {
        let typed = |said: &str, text: &str| {
            let reply = json!({"state": "done", "leave_out": [], "box": null, "text": text});
            reading_of(&reply.to_string()).unwrap().message(said)
        };
        let said = "can you, can you check the the logs";
        assert_eq!(
            typed(said, "Can you check the logs?"),
            "Can you check the logs?"
        );
        assert_eq!(typed(said, ""), said);
        assert_eq!(typed("How are you?", "I'm fine, thanks!"), "How are you?");
        assert_eq!(typed(said, &"The logs are fine. ".repeat(9)), said);
        assert_eq!(
            typed(&"word ".repeat(60), "Words."),
            "word ".repeat(60).trim()
        );
        let only_for_rino = r#"{"state":"done","leave_out":["Use the chat."],"text":"Hi"}"#;
        assert_eq!(
            reading_of(only_for_rino).unwrap().message("Use the chat."),
            ""
        );
    }

    #[test]
    fn a_note_is_what_was_said_without_the_request() {
        let note = |said: &str, fields: Value| {
            let mut reply = json!({"kind": "note", "state": "done", "box": null});
            let fields = fields.as_object().unwrap().clone();
            reply.as_object_mut().unwrap().extend(fields);
            reading_of(&reply.to_string()).unwrap().message(said)
        };
        let after = "Make a note of that the, the cache is too small";
        let before = "The the cache is too small. Make a note of it";
        let text = "The cache is too small.";
        for (said, request) in [
            (after, "Make a note of that"),
            (before, "Make a note of it"),
        ] {
            assert_eq!(
                note(said, json!({"text": text, "leave_out": [request]})),
                text
            );
            // The LLM may take the note for a part of the request.
            assert_eq!(note(said, json!({"text": text, "leave_out": [said]})), text);
        }
        // Cut off, and the speaker pressed Send.
        let own = note(after, json!({"leave_out": ["Make a note of that"]}));
        assert_eq!(own, "the, the cache is too small");
        let nothing = json!({"leave_out": ["Make a note of it"]});
        assert_eq!(note("Make a note of it", nothing), "");
        // What stays a message is missing from the note, but isn't lost.
        let both = "Please rename the login page to sign in and add a test for it. Make a note that milk is out";
        let begun = "Please rename the login page to sign in and add a test for it.";
        let fields = json!({"text": "Milk is out.", "begun": begun});
        assert_eq!(note(both, fields), "Milk is out.");
        assert_eq!(note(both, json!({"text": "Milk is out."})), both);
    }

    #[test]
    fn a_note_leaves_nothing_out_unnoticed() {
        let note = |said: &str, text: &str, begun: Option<&str>| {
            let reply = json!({"kind": "note", "state": "done", "box": null, "text": text,
                "begun": begun, "leave_out": ["Make a note that"]});
            reading_of(&reply.to_string()).unwrap().message(said)
        };
        let text = "The cache is too small.";
        let said = "Fix it. Make a note that the cache is too small.";
        assert_eq!(note(said, text, None), "Fix it. the cache is too small.");
        assert_eq!(note(said, text, Some("Fix it.")), text);
        let said = "Rename the login page make a note that the cache is too small";
        assert!(note(said, text, None).contains("Rename the login page"));
        // Fillers, repetitions and misheard words are no loss.
        for said in [
            "Um. Make a note that the, uh, the cache is is too small.",
            "Make a note that the cash is, you know, too small. Too small.",
        ] {
            assert_eq!(note(said, text, None), text);
        }
    }

    #[tokio::test]
    #[ignore = "asks the real LLM; needs OPENCODE_API_KEY"]
    async fn the_llm_knows_a_note() {
        let config = crate::config::Config::load(None).unwrap().llm;
        let scene = Scene {
            app: "Visual Studio Code".into(),
            title: "✳ Claude Code".into(),
            boxes: vec!["Terminal: ✳ Claude Code".into()],
            apps: ["Notes", "Safari", "Visual Studio Code"]
                .map(String::from)
                .into(),
        };
        use Kind::{Message, Note, Open, Steps};
        use State::{Cut, Done};
        let mut wrong = 0;
        for (said, kind, state) in [
            (
                "Make a note of that the smart turn classifier needs to be trained and compared with the installed classifier.",
                Note,
                Done,
            ),
            (
                "This smart turn needs to be compared against the logistic regression. Make a note of it.",
                Note,
                Done,
            ),
            (
                "The backup runs at three. It failed twice this week. We should move it to five. Note that down.",
                Note,
                Done,
            ),
            ("Yeh cache bahut chhota hai, isko note kar lo.", Note, Done),
            (
                "Make a note of that the cache is too small because the.",
                Note,
                Cut,
            ),
            ("Make a note.", Note, Cut),
            ("Make a note of it.", Note, Done),
            (
                "Please fix the login bug and run the tests. Also, make a note that I have to renew the domain on Friday.",
                Note,
                Done,
            ),
            ("Add a notes field to the settings page.", Message, Done),
            (
                "Compare the two classifiers and make a note of it in the README.",
                Message,
                Done,
            ),
            (
                "Fix the crash, and make a note of which tests failed so that we can look at them later.",
                Message,
                Done,
            ),
            (
                "Run the tests and make a note of how long each one takes.",
                Message,
                Done,
            ),
            (
                "Rename the button to save. And note down for me that the designer is away until Monday.",
                Note,
                Done,
            ),
            (
                "When I say make a note of it, the app should open Apple Notes.",
                Message,
                Done,
            ),
            ("Why is the login page so slow?", Message, Done),
            ("Open Notes.", Open, Done),
            ("Open Safari.", Open, Done),
            ("Open Safari and search for tigers.", Steps, Done),
        ] {
            let reading = read(&config, said, &scene, Some(0)).await.unwrap();
            let is_right = (reading.kind, reading.state) == (kind, state);
            wrong += usize::from(!is_right);
            println!(
                "{} {said}\n     {:?} {:?} {:?} begun {:?} why {:?}",
                if is_right { "ok  " } else { "BAD " },
                reading.kind,
                reading.state,
                reading.message(said),
                reading.begun,
                reading.why,
            );
        }
        assert_eq!(wrong, 0);
    }

    #[test]
    fn closing_words_are_cut_off_and_are_no_instruction() {
        let read = |state: &str, leave_out: &[&str]| {
            let reply = json!({"state": state, "leave_out": leave_out, "box": null});
            reading_of(&reply.to_string()).unwrap()
        };
        let ended = read("send", &["send it now"]);
        assert_eq!(ended.without_closing("Fix it. Send it now."), "Fix it.");
        assert_eq!(
            ended.without_closing("Send it now is wrong"),
            "Send it now is wrong"
        );
        assert_eq!(read("send", &["do"]).without_closing("Undo"), "Undo");
        assert!(!ended.has_instruction());
        assert!(read("send", &["In the chat,", "send it now"]).has_instruction());
        assert!(read("done", &["In the chat,"]).has_instruction());
    }

    #[test]
    fn nothing_is_cut_out_of_a_word() {
        assert_eq!(once("rename it", "name"), None);
        assert_eq!(once("names", "name"), None);
        assert_eq!(once("a name, please", "name"), Some(2..6));
    }

    #[test]
    fn muse_always_gets_some_effort() {
        assert_eq!(accepted_effort("muse-ember-1.1", "none"), "minimal");
        assert_eq!(accepted_effort("muse-ember-1.1", "high"), "high");
        assert_eq!(accepted_effort("deepseek-v4.1-flash", "none"), "none");
    }

    #[test]
    fn every_kind_in_the_schema_is_known() {
        let schema = reading_schema();
        let kinds = schema["properties"]["kind"]["enum"].as_array().unwrap();
        for kind in kinds {
            assert!(Kind::deserialize(kind).is_ok(), "{kind}");
        }
        assert!(kinds.contains(&json!("escape")));
    }

    #[test]
    fn only_a_whole_text_counts() {
        let reply = |text: &str, reason: &str| {
            text_of(&json!({"choices": [{"message": {"content": text}, "finish_reason": reason}]}))
        };
        assert_eq!(reply(" sandals\n", "stop").unwrap(), "sandals");
        assert!(reply("", "stop").is_err());
        assert!(reply("half of", "length").is_err());
        assert!(text_of(&json!({"error": "x"})).is_err());
    }
}

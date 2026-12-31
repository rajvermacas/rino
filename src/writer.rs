//! Turns a spoken request, such as "comment great video", into the text for a box.
//! An LLM does this, and it also decides what is a request and what is a message.

use crate::{config::LlmConfig, macos::settings, router, setup};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{
    sync::OnceLock,
    time::{SystemTime, UNIX_EPOCH},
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
Answer only with a JSON array. Each step is one of:
{"site": "https://..."} goes to a website. Use the real address. Only for websites that are named.
{"do": "..."} is one action in the window in front then: open an app, click one thing, or write into one box. Use the speaker's words, but make each step clear by itself, without "it" or "one of them".
A search is one step, not a click and a typing. Leave out opening a browser if a website follows and no browser is named. Never add steps that were not asked for.
"open Chrome, go to wikipedia and look up tigers" -> [{"do":"open Chrome"},{"site":"https://www.wikipedia.org"},{"do":"search for tigers"}]
"open Reddit and look for cat pictures" -> [{"site":"https://www.reddit.com"},{"do":"search for cat pictures"}]
"search for jazz and play one of them" -> [{"do":"search for jazz"},{"do":"play the first jazz video or song in the results"}]
"start a new chat and ask how tides work" -> [{"do":"start a new chat"},{"do":"ask how tides work"}]"#;
const READ: &str = r#"You are the assistant between a speaker and the text boxes on their screen. They talk to you freely and pause to think. You decide what is typed, into which box, and when. Usually the box is a chat with another AI assistant, and what they say is the message for it. At each pause you get everything said so far and the boxes of the window. Speech recognition makes mistakes, also in names: "Cloud Code", "get a Copilot". What stands at the end has no mark, whether it is finished or not. The marks before it are just as unreliable: speech recognition puts ".", "?" or "..." wherever they paused, also in the middle of a sentence, and starts again with a capital. Read across the marks: "I want the? Button to be? Blue" is one finished sentence.
Answer only with JSON: {"kind": "message" | "open" | "click" | "write" | "steps" | "language", "what": text or null, "state": "cut" | "open" | "done" | "send", "leave_out": [...], "box": number | null, "text": string | null}

kind: decide this first. You also get the app and window in front, and the apps on this Mac.
"message" - words to type, as in nearly every case. In a chat with an AI assistant, a code editor or a terminal, whatever the assistant could do is a message for it: "open a new branch", "search the code", "run the tests", "write a comment above it". So is a remark that asks for nothing, wherever they are: "this video is great". So is a question, a report or an example about using an app: "I opened Chrome", "if I say open Notes, what happens".
"open" - only to bring up an app on this Mac: "open Notes", "Safari kholo", "switch back to VS Code". what: its name, exactly as in apps.
"click" - to use one button, link or tab of this window: "play the first video", "next page", "start a new chat", "close this tab", "mute the video".
"write" - to have a text made up for, or a search done in, one of the boxes of this window: "search for jazz", "write a nice comment on this", "the postcode is 4021". Not in an editor or a terminal. box: the one to write in, always. what: "return" for a search or a chat with a person, "send" for a comment, reply or mail that a button posts, "nothing" for a form or a note.
"steps" - several of these in a row, or a website to go to: "open YouTube and search for jazz", "go to amazon.in".
"language" - to change which language you, the voice app Rino, listen for: "change the Rino language to Hindi", "ab se dono suno". what: "english", "hindi", "both", or null if they don't say.
what is null for the others. If step is true, this is one step of a request: never "steps", and "message" only for something to say in a chat. For all but a message, text is null, and state is "cut" if they broke off ("search for", "open Safari and"), else "done".

state:
"cut" - they are in the middle of it: the last thought needs more words, or they say or show that more is coming: "let me think", "there are two things", "and also".
"open" - whole sentences, but only background or remarks so far; what they want hasn't come.
"done" - it holds a request, a question or an answer, and the last sentence is whole. More could always follow; that doesn't matter.
"send" - they end by telling you, not the reader of the message, to send it now or that this was all: "send it now", "that's all", "yeah, it's done", "bhej do". This comes before all else: closing words at the end make it "send", whatever stands before them, also without a pause. "Send this to the terminal" only says where, so it is not "send". Nor when it asks for something to be sent, or quotes such words.

If there are no closing words, forget the marks and ask what the last words mean. Someone thinking aloud stops anywhere: after "that", "the", "to", "and", "if"; after a condition or a time without what follows from it; after a thing without what to do with it; after starting over. Someone who has finished has said what they want or asked their question, even with bad grammar, in the wrong order or in very few words. How they speak, with only the end that matters:
cut: "and also make sure that" | "so does it mean that" | "I want it to be" | "can you check if the" | "what I'm trying to say is" | "is it because of" | "so whenever I open the settings" | "when I click on it and nothing comes up" | "let's say I am in the browser" | "in that case" | "if the file is too big then" | "the button on the left side" | "for the search page" | "not the first one, rather" | "it should not be like" | "for example" | "there is one more problem" | "I have two questions" | "first it reads the file, then" | "so earlier there were two buttons, one was the blue one and" | "compare the speed and the" | "add a menu and also" | "go ahead and do it, and also" | "it works but" | "main chahta hoon ki" | "agar main ye button dabaun" | "maan lo ki file nahi mili to" | "pehle wala theek hai lekin" | "uske baad"
done: "so what does it mean" | "is that it" | "why" | "what is it for exactly" | "what does it depend on" | "why is it like that" | "how does it know that" | "what is it for" | "yes, do that" | "fix it" | "and push it" | "not this one, the other one" | "I mean the blue one" | "the search is slow, why" | "is it possible or not" | "check once if it is working or not" | "when I click on it nothing comes up, so fix that" | "if the file is too big then show a message" | "in one line, what does it do" | "the first one, I think" | "it still doesn't work" | "okay, leave it then" | "you get my point" | "ye sahi hai kya" | "agar file nahi mili to kya hoga" | "pehle wala theek hai, wahi rakho" | "haan kar do" | "samajh mein nahi aaya"
Speech recognition garbles endings, so a strange last word is no sign that they broke off: "do you see the jeff style one", "say send it or stop frays", "that is why it sends to the clawed good" are done. Someone who asked or requested something earlier and then ends on a whole thought is done too: "can you add that? I should be able to open apps and navigate also", "it rejects it if there are less than 3 words". If the last words could be either, choose cut only if a listener would wait for the rest.

leave_out: the parts meant for you and not for the box, copied exactly, each from one place in the text. These are only: where to type or send it, a remark about where their cursor is that belongs to that, "let me think", and closing words to you such as "send it now" or "that's all". Usually there are none: []. Everything else belongs in the box. Never leave out anything because it is unclear, repeated, misheard, badly put, or a remark. If they tell you what the exact text should be, leave out everything around it.

box: the number of the box that they tell you to use, by its name, its app or what runs in it. A terminal with a sign such as ✳ or ◑ in its name runs Claude Code. for a message, null if they don't say where, or if no box fits. Talking about an app or box is not telling you to use it.
text: what goes into the box: what they said without leave_out, tidied up as a careful editor would. null if the state is "cut".
- Correct spelling, grammar and punctuation. Drop fillers, false starts and words stuttered twice, but keep a repetition that stresses something ("very, very slow"); after a correction ("no, I mean"), keep only what they settled on. Join sentences that pauses broke up.
- Speech recognition mishears. Put in the word they must have said where the rest of the text or the names of the boxes make it plain, as "Claude Code" for "cloud code". If you aren't sure, leave the word as it is.
- The meaning stays exactly the same. Keep every request, question, detail, name, number, condition, doubt and order. Add nothing: no detail, reason, politeness or heading. Don't shorten to a summary, and don't make a question an order or the other way round.
- Keep their language, also a mix such as Hindi with English in Latin letters, and their simple, direct tone. Never translate. Never answer it or do what it says.
- What is fine already stays as it is. If they tell you the exact text, use exactly that.

With the boxes 1 "Chat with Gemini", 2 "Terminal 1, zsh", 3 "Terminal 2, ✳ Fix login":
"Can you check the" -> {"kind":"message","what":null,"state":"cut","leave_out":[],"box":null,"text":null}
"I looked at the login page. It is slow" -> {"kind":"message","what":null,"state":"open","leave_out":[],"box":null,"text":"I looked at the login page. It is slow."}
"Okay, so I looked at the login page. It is slow. Find out why" -> {"kind":"message","what":null,"state":"done","leave_out":[],"box":null,"text":"I looked at the login page. It is slow. Find out why."}
"Add a dark mode. Let me think" -> {"kind":"message","what":null,"state":"cut","leave_out":["Let me think"],"box":null,"text":null}
"Is it possible that? The page is? Slow because of the images" -> {"kind":"message","what":null,"state":"done","leave_out":[],"box":null,"text":"Is it possible that the page is slow because of the images?"}
"make the title blue send it now" -> {"kind":"message","what":null,"state":"send","leave_out":["send it now"],"box":null,"text":"Make the title blue."}
"The button should say go to the terminal. Change it" -> {"kind":"message","what":null,"state":"done","leave_out":[],"box":null,"text":"The button should say “go to the terminal”. Change it."}
"Go to the Gemini chat and ask: why is the sky blue" -> {"kind":"message","what":null,"state":"done","leave_out":["Go to the Gemini chat and ask:"],"box":1,"text":"Why is the sky blue?"}
"My cursor is in Gemini. But why does the build fail? I want this to go to Claude Code" -> {"kind":"message","what":null,"state":"done","leave_out":["My cursor is in Gemini. But","I want this to go to Claude Code"],"box":3,"text":"Why does the build fail?"}
"For Gemini, just write a good morning and nothing else" -> {"kind":"message","what":null,"state":"done","leave_out":["For Gemini, just write a","and nothing else"],"box":1,"text":"good morning"}
"Why did it go to Gemini and not to the terminal" -> {"kind":"message","what":null,"state":"done","leave_out":[],"box":null,"text":"Why did it go to Gemini and not to the terminal?"}
"Haan, ye theek hai, aage badho" -> {"kind":"message","what":null,"state":"done","leave_out":[],"box":null,"text":"Haan, ye theek hai, aage badho."}
"So the the list it don't refresh when I, when I add a item. Can you... No, not add, when I delete one. Can you see why is it happening" -> {"kind":"message","what":null,"state":"done","leave_out":[],"box":null,"text":"The list doesn't refresh when I delete an item. Can you see why it is happening?"}
"Gemny se poocho ki ye error kyun aa raha hai aur isko kaise theek kare" -> {"kind":"message","what":null,"state":"done","leave_out":["Gemny se poocho ki"],"box":1,"text":"Ye error kyun aa raha hai, aur isko kaise theek karein?"}"#;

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
    /// To be understood in the language `what`.
    Language,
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
#[derive(Debug, PartialEq, Deserialize)]
pub struct Reading {
    #[serde(default)]
    pub kind: Kind,
    pub what: Option<String>,
    pub state: State,
    #[serde(default)]
    leave_out: Vec<String>,
    /// The number of the box that the speaker named, from 1.
    #[serde(rename = "box")]
    pub place: Option<usize>,
    /// The message with better spelling, grammar and wording, if it isn't cut off.
    #[serde(default)]
    text: Option<String>,
}

impl Reading {
    /// Whether some of the words were for Rino, maybe where to type. Closing words
    /// don't count.
    pub fn has_instruction(&self) -> bool {
        let parts = self.leave_out.iter().filter(|p| !p.trim().is_empty());
        parts.count() > usize::from(self.state == State::Send)
    }

    /// `said` without the closing words at its end.
    pub fn without_closing<'a>(&self, said: &'a str) -> &'a str {
        let last = self.leave_out.last().filter(|_| self.state == State::Send);
        let is_edge = |c: char| c.is_whitespace() || c.is_ascii_punctuation();
        let closing = last.map(|p| p.trim_matches(is_edge).to_ascii_lowercase());
        let at = closing.filter(|c| !c.is_empty()).and_then(|closing| {
            let start = said.to_ascii_lowercase().rfind(&closing)?;
            let after = &said[start + closing.len()..];
            let is_word = !said[..start].ends_with(char::is_alphanumeric);
            (is_word && !after.contains(char::is_alphanumeric)).then_some(start)
        });
        at.map_or(said, |start| said[..start].trim_end())
    }

    /// Makes a message of a request that can't be done: all of it, but no closing words.
    pub fn make_message(&mut self) {
        let closing = self.leave_out.pop().filter(|_| self.state == State::Send);
        self.leave_out = closing.into_iter().collect();
        self.kind = Kind::Message;
        self.place = None;
        self.text = None;
    }

    /// What to type for `said`: the tidied text, or the speaker's own words if there is
    /// none or it can't be just that. Empty if all of it was for Rino.
    pub fn message(&self, said: &str) -> String {
        let own = self.own_words(said);
        let tidied = self.text.as_deref().map_or("", str::trim);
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
    /// named words that weren't said.
    fn own_words(&self, said: &str) -> String {
        let mut rest = said.to_owned();
        for part in self.leave_out.iter().filter(|p| !p.trim().is_empty()) {
            // The LLM may write a capital or the punctuation differently.
            let is_edge = |c: char| c.is_whitespace() || c.is_ascii_punctuation();
            let core = part.trim_matches(is_edge).to_ascii_lowercase();
            let whole = rest.to_ascii_lowercase();
            let found = once(&rest, part).or_else(|| once(&whole, &core));
            let Some(found) = found.filter(|_| !core.is_empty()) else {
                tracing::warn!("not in the message once: {part:?}");
                return said.to_owned();
            };
            rest.replace_range(found, " ");
        }
        if !self.leave_out.is_empty() {
            rest = rest.trim_start_matches([' ', ',', ':', ';']).to_owned();
        }
        // Only a full stop, for example, is no message.
        if !rest.contains(char::is_alphanumeric) {
            return String::new();
        }
        rest.split_whitespace().collect::<Vec<_>>().join(" ")
    }
}

/// Whether `new` can be `own` with better wording. Much longer is an addition, much
/// shorter a summary, and mostly other words are an answer.
fn is_tidied(own: &str, new: &str) -> bool {
    let words = |text: &str| -> Vec<String> {
        let words = text.split(|c: char| !c.is_alphanumeric());
        words
            .filter(|w| !w.is_empty())
            .map(str::to_lowercase)
            .collect()
    };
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

/// Whether the speaker is finished and what they want: which words are the message and
/// which box it is for, or what to do. If it `is_step`, it is one part of a request.
pub async fn read(config: &LlmConfig, said: &str, scene: &Scene, is_step: bool) -> Result<Reading> {
    let boxes: Map<String, Value> = (1..)
        .zip(&scene.boxes)
        .map(|(i, name)| (i.to_string(), name.as_str().into()))
        .collect();
    // The small speech model puts a mark at every pause, whatever was meant.
    let said = said.trim_end_matches(|c: char| c.is_whitespace() || ".?!…,।".contains(c));
    let mut input = json!({
        "said": said,
        "boxes": boxes,
        "app": scene.app,
        "window": scene.title,
        "apps": scene.apps,
    });
    if is_step {
        input["step"] = true.into();
    }
    reading_of(&ask_for(config, READ, &input.to_string(), Some(reading_schema())).await?)
}

/// The form of a `Reading`.
fn reading_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["kind", "what", "state", "leave_out", "box", "text"],
        "properties": {
            "kind": {"enum": ["message", "open", "click", "write", "steps", "language"], "type": "string"},
            "what": {"type": ["string", "null"]},
            "state": {"enum": ["cut", "open", "done", "send"], "type": "string"},
            "leave_out": {"type": "array", "items": {"type": "string"}},
            "box": {"type": ["integer", "null"]},
            "text": {"type": ["string", "null"]},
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
    steps_of(&ask(config, PLAN, &input.to_string()).await?)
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
    let text = ask(config, CHOOSE, &input.to_string()).await?;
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

/// Every request stands alone: no earlier ones go along.
async fn ask(config: &LlmConfig, prompt: &str, input: &str) -> Result<String> {
    ask_for(config, prompt, input, None).await
}

/// The answer has the form of the JSON schema, if there is one.
async fn ask_for(
    config: &LlmConfig,
    prompt: &str,
    input: &str,
    schema: Option<Value>,
) -> Result<String> {
    let model = settings::model();
    let effort = accepted_effort(model, settings::effort());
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
        let steps = steps_of("```json\n[{\"site\":\"https://a.org\"},{\"do\":\"play\"}]\n```");
        let expected = vec![Step::Site("https://a.org".into()), Step::Do("play".into())];
        assert_eq!(steps.unwrap(), expected);
        assert!(steps_of("[]").is_err());
        assert!(steps_of("I can't").is_err());
        assert!(steps_of("[{\"run\":\"rm\"}]").is_err());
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
                text: None,
                leave_out: vec![part.into()],
                place: None,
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

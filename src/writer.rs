//! Turns a spoken request, such as "comment great video", into the text for a box.
//! An LLM does this, because Jev can only choose.

use crate::{config::LlmConfig, macos::settings, router, setup};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    sync::OnceLock,
    time::{SystemTime, UNIX_EPOCH},
};

const PROMPT: &str = "\
You turn a spoken request into the exact text to put into one text box. Speech recognition may \
have misheard a word.
Keep the speaker's own words and language, without the part that only says what to do. Reword \
only if they ask for a style, or describe a text instead of giving it. Drop what they take back. \
Write addresses the way they are typed. Never add facts. Answer with the text only.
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
    steps_of(&ask(config, PLAN, &input).await?)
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
    ask(config, PROMPT, &input).await
}

/// Every request stands alone: no earlier ones go along.
async fn ask(config: &LlmConfig, prompt: &str, input: &Value) -> Result<String> {
    let model = settings::model();
    // Reasoning only makes DeepSeek slower here. Not every model can do without.
    let effort = if model.starts_with("deepseek") {
        "none"
    } else {
        "low"
    };
    let body = json!({
        "model": model,
        "reasoning_effort": effort,
        "max_tokens": 1500,
        "messages": [
            {"role": "system", "content": prompt},
            {"role": "user", "content": input.to_string()},
        ],
    });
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
    fn steps_are_read_in_order() {
        let steps = steps_of("```json\n[{\"site\":\"https://a.org\"},{\"do\":\"play\"}]\n```");
        let expected = vec![Step::Site("https://a.org".into()), Step::Do("play".into())];
        assert_eq!(steps.unwrap(), expected);
        assert!(steps_of("[]").is_err());
        assert!(steps_of("I can't").is_err());
        assert!(steps_of("[{\"run\":\"rm\"}]").is_err());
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

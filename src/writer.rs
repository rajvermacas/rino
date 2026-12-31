//! Turns a spoken request, such as "comment great video", into the text for a box.
//! An LLM does this, because Jev can only choose.

use crate::{config::LlmConfig, macos::settings, setup};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    sync::OnceLock,
    time::{Duration, SystemTime, UNIX_EPOCH},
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

/// Every request stands alone: no earlier ones go along.
pub async fn write(
    config: &LlmConfig,
    app: &str,
    window: &str,
    text_box: &str,
    request: &str,
) -> Result<String> {
    let key = setup::api_key(&config.api_key_env)
        .with_context(|| format!("no {}", config.api_key_env))?;
    let input = json!({"app": app, "window": window, "text_box": text_box, "request": request});
    let body = json!({
        "model": settings::model(),
        "reasoning_effort": "low",
        "max_tokens": 1500,
        "messages": [
            {"role": "system", "content": PROMPT},
            {"role": "user", "content": input.to_string()},
        ],
    });
    let reply: Value = reqwest::Client::builder()
        .timeout(Duration::from_millis(config.timeout_ms))
        .build()?
        .post(&config.url)
        .header("User-Agent", concat!("rino/", env!("CARGO_PKG_VERSION")))
        .header("x-opencode-session", session())
        .bearer_auth(key)
        .json(&body)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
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

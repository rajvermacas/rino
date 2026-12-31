use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{collections::BTreeMap, fs, io::ErrorKind, path::PathBuf, time::Duration};

/// The example file is also the source of the defaults, so they cannot drift.
const DEFAULTS: &str = include_str!("../config.example.toml");

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub require_start_phrase: bool,
    pub start_phrase: String,
    pub start_phrase_variants: Vec<String>,
    pub start_phrase_alone: Vec<String>,
    /// What Hex writes when this user says the name, saved by `rino learn`.
    #[serde(skip)]
    pub learned: Vec<String>,
    pub stop_phrase: String,
    pub stop_phrase_variants: Vec<String>,
    pub send_phrases: Vec<String>,
    pub abort_phrase: String,
    pub abort_phrase_variants: Vec<String>,
    pub match_threshold: f64,
    pub listen_during_capture: bool,
    pub chime_pause_ms: u64,
    restore_clipboard_delay_ms: u64,
    submit_delay_ms: u64,
    pub max_capture_seconds: u64,
    pub cooldown_ms: u64,
    pub press_return: bool,
    pub restore_previous_app: bool,
    pub pinned_alias: String,
    pub hex: HexConfig,
    pub vad: VadConfig,
    pub aliases: BTreeMap<String, Alias>,
    apps: BTreeMap<String, AppDelays>,
    pub jev: JevConfig,
    pub llm: LlmConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HexConfig {
    pub path: PathBuf,
    pub wake_model: String,
    pub language: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VadConfig {
    pub threshold: f32,
    pub silence_ms: u64,
    pub preroll_ms: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Alias {
    pub spoken: Vec<String>,
    pub bundle_ids: Vec<String>,
    pub title_contains: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct AppDelays {
    restore_clipboard_delay_ms: Option<u64>,
    submit_delay_ms: Option<u64>,
}

/// Writes what goes into a text box when the speaker asks for that.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LlmConfig {
    pub url: String,
    pub api_key_env: String,
    pub timeout_ms: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JevConfig {
    pub enabled: bool,
    /// Ask the model of judge.rs rather than the server at `url`.
    pub on_this_mac: bool,
    pub url: String,
    pub model: String,
    pub api_key_env: String,
    pub timeout_ms: u64,
    pub min_confidence: f64,
    /// An experiment: ask the LLM the same questions, and OpenRouter nothing.
    pub through_llm: bool,
    /// That LLM, if so.
    #[serde(skip)]
    pub llm: Option<LlmConfig>,
}

impl JevConfig {
    /// Uses the jev-style server that `scripts/start.sh --local` runs.
    pub fn use_local(&mut self) {
        self.enabled = true;
        self.on_this_mac = false;
        self.url = "http://127.0.0.1:8765/v1/systemone".into();
        self.model.clear();
        self.api_key_env.clear();
    }
}

/// Where the config and the pin live.
pub fn data_dir() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home).join("Library/Application Support/rino"))
}

impl Config {
    pub fn load(path: Option<PathBuf>) -> Result<Self> {
        let (path, required) = match path {
            Some(path) => (path, true),
            None => (data_dir()?.join("config.toml"), false),
        };
        let mut config = match fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text).with_context(|| format!("in {}", path.display()))?,
            Err(e) if e.kind() == ErrorKind::NotFound && !required => Self::parse("")?,
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        config.learned = match fs::read_to_string(data_dir()?.join("learned")) {
            Ok(text) => text.lines().map(str::to_owned).collect(),
            Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e).context("reading the learned start phrases"),
        };
        Ok(config)
    }

    /// Adds to what `rino learn` has saved.
    pub fn save_learned(&mut self, phrases: Vec<String>) -> Result<()> {
        self.learned.extend(phrases);
        self.learned.sort();
        self.learned.dedup();
        let dir = data_dir()?;
        fs::create_dir_all(&dir)?;
        Ok(fs::write(dir.join("learned"), self.learned.join("\n"))?)
    }

    /// Lays the user's values over the defaults, table by table.
    pub fn parse(user: &str) -> Result<Self> {
        let mut merged: toml::Table = toml::from_str(DEFAULTS)?;
        merge(&mut merged, toml::from_str(user)?);
        let mut config: Self = merged.try_into()?;
        config.jev.llm = config.jev.through_llm.then(|| config.llm.clone());
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<()> {
        for (name, phrase) in [
            ("start_phrase", &self.start_phrase),
            ("stop_phrase", &self.stop_phrase),
            ("abort_phrase", &self.abort_phrase),
        ] {
            ensure!(
                crate::phrases::words(phrase).len() >= 2,
                "{name} needs at least two words, or ordinary speech will trigger it"
            );
        }
        ensure!(
            (0.5..=1.0).contains(&self.match_threshold),
            "match_threshold must be between 0.5 and 1.0"
        );
        ensure!(
            (1..=1800).contains(&self.max_capture_seconds),
            "max_capture_seconds must be between 1 and 1800 (Hex stops at 31 minutes)"
        );
        ensure!(
            self.pinned_alias.is_empty() || self.aliases.contains_key(&self.pinned_alias),
            "pinned_alias {:?} is not a configured alias",
            self.pinned_alias
        );
        Ok(())
    }

    pub fn restore_clipboard_delay(&self, bundle_id: &str) -> Duration {
        let app = self.apps.get(bundle_id);
        Duration::from_millis(
            app.and_then(|a| a.restore_clipboard_delay_ms)
                .unwrap_or(self.restore_clipboard_delay_ms),
        )
    }

    pub fn submit_delay(&self, bundle_id: &str) -> Duration {
        let app = self.apps.get(bundle_id);
        Duration::from_millis(
            app.and_then(|a| a.submit_delay_ms)
                .unwrap_or(self.submit_delay_ms),
        )
    }
}

fn merge(base: &mut toml::Table, over: toml::Table) {
    for (key, value) in over {
        match (base.get_mut(&key), value) {
            (Some(toml::Value::Table(base)), toml::Value::Table(over)) => merge(base, over),
            (_, value) => {
                base.insert(key, value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid() {
        let c = Config::parse("").unwrap();
        assert_eq!(c.stop_phrase, "yeah done");
        assert_eq!(c.hex.wake_model, "parakeet_unified_en");
        assert!(c.jev.enabled);
    }

    #[test]
    fn user_values_merge_over_defaults() {
        let c = Config::parse(
            "chime_pause_ms = 5\n[aliases.notes]\nspoken=['notes']\n[apps.'x.y']\nsubmit_delay_ms=9",
        )
        .unwrap();
        assert_eq!(c.chime_pause_ms, 5);
        assert!(c.aliases.contains_key("notes") && c.aliases.contains_key("claude"));
        assert_eq!(c.submit_delay("x.y").as_millis(), 9);
        assert_eq!(c.restore_clipboard_delay("x.y").as_millis(), 250);
        assert_eq!(
            c.restore_clipboard_delay("com.google.Chrome").as_millis(),
            500
        );
    }

    #[test]
    fn bad_values_are_refused() {
        for bad in [
            "start_phrase = 'agent'",
            "pinned_alias = 'nope'",
            "typo_key = 1",
            "max_capture_seconds = 0",
        ] {
            assert!(Config::parse(bad).is_err(), "{bad}");
        }
    }
}

//! Talks to the running Hex: its CLI for dictation, its loopback API for the
//! short clips checked for the start phrase.

use crate::config::HexConfig;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::Value;
use std::{path::PathBuf, process::Stdio, time::Duration};
use tokio::process::Command;

/// The parts of Hex's versioned JSON replies used here.
#[derive(Debug, Default, Deserialize)]
struct Reply {
    text: Option<String>,
    code: Option<String>,
    message: Option<String>,
}

#[derive(Debug, PartialEq)]
pub enum Dictation {
    Text(String),
    NoSpeech,
    Busy,
    NotRunning,
    /// Cancelled in Hex, or failed. Hex uses the same code for both.
    Ended(String),
}

fn parse_dictation(exit: Option<i32>, stdout: &[u8], stderr: &[u8]) -> Dictation {
    let reply: Reply = serde_json::from_slice(stdout)
        .or_else(|_| serde_json::from_slice(stderr))
        .unwrap_or_default();
    match (exit, reply.code.as_deref(), reply.text) {
        (Some(0), _, Some(text)) if !text.trim().is_empty() => Dictation::Text(text),
        (Some(0 | 4), ..) => Dictation::NoSpeech,
        (Some(3), ..) => Dictation::NotRunning,
        (_, Some("busy"), _) => Dictation::Busy,
        _ => Dictation::Ended(
            reply
                .message
                .unwrap_or_else(|| String::from_utf8_lossy(stderr).trim().to_owned()),
        ),
    }
}

/// Hex's discovery file. Only its owner can read it.
#[derive(Deserialize)]
struct LocalApi {
    port: u16,
    token: String,
}

pub struct Hex {
    config: HexConfig,
    api_file: PathBuf,
    http: reqwest::Client,
}

pub struct Health {
    pub version: String,
    pub state: String,
    pub ready: bool,
    pub model: String,
    pub streams: bool,
    /// None when Hex's stop phrase is switched off.
    pub stop_phrase: Option<String>,
}

impl Hex {
    pub fn new(config: HexConfig) -> Result<Self> {
        let support = match std::env::var_os("HEX_APPLICATION_SUPPORT_DIR") {
            Some(dir) => PathBuf::from(dir),
            None => PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?)
                .join("Library/Application Support/hex"),
        };
        Ok(Self {
            config,
            api_file: support.join("local-api.json"),
            // A proxy must never see the token or the audio.
            http: reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(15))
                .build()?,
        })
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(&self.config.path);
        command.args(args).arg("--json").stdin(Stdio::null());
        command
    }

    async fn json(&self, args: &[&str]) -> Result<Value> {
        let output = self
            .command(args)
            .output()
            .await
            .with_context(|| format!("running {}", self.config.path.display()))?;
        if output.status.code() == Some(3) {
            bail!("Hex isn't running; start it with `hex start`");
        }
        let reply: Value = serde_json::from_slice(&output.stdout)
            .with_context(|| format!("`hex {}` sent no JSON", args.join(" ")))?;
        if !output.status.success() {
            bail!("`hex {}` failed: {}", args.join(" "), reply["message"]);
        }
        Ok(reply)
    }

    async fn setting(&self, key: &str) -> Result<Value> {
        let reply = self.json(&["settings", "get", key]).await?;
        Ok(reply["settings"][0]["value"].clone())
    }

    pub async fn health(&self) -> Result<Health> {
        let status = self.json(&["status"]).await?;
        let models = self.json(&["model", "list"]).await?;
        let model = status["model"]["id"].as_str().unwrap_or_default();
        let streams = models["models"]
            .as_array()
            .is_some_and(|all| all.iter().any(|m| m["id"] == model && m["streams"] == true));
        let stop_on = self.setting("labs.stop_phrase").await? == true;
        let phrase = self.setting("labs.stop_phrase_text").await?;
        Ok(Health {
            version: status["app_version"].as_str().unwrap_or("?").to_owned(),
            state: status["capture"]["state"]
                .as_str()
                .unwrap_or("?")
                .to_owned(),
            ready: status["permissions"]["ready"] == true,
            model: model.to_owned(),
            streams,
            stop_phrase: phrase.as_str().filter(|_| stop_on).map(str::to_owned),
        })
    }

    /// Whether Hex is recording or transcribing a dictation of its own.
    pub async fn is_dictating(&self) -> Result<bool> {
        let status = self.json(&["status"]).await?;
        Ok(status["capture"]["state"] != "idle")
    }

    /// Records until Hex hears its stop phrase or is told to stop. Nothing is
    /// pasted. Dropping this future does not end the recording: call `cancel`.
    pub async fn dictate(&self) -> Result<Dictation> {
        let output = self
            .command(&["dictation", "start", "--print"])
            .output()
            .await
            .with_context(|| format!("running {}", self.config.path.display()))?;
        Ok(parse_dictation(
            output.status.code(),
            &output.stdout,
            &output.stderr,
        ))
    }

    pub async fn stop(&self) -> Result<()> {
        self.json(&["dictation", "stop"]).await.map(drop)
    }

    pub async fn cancel(&self) -> Result<()> {
        self.json(&["dictation", "cancel"]).await.map(drop)
    }

    /// Transcribes 16 kHz mono audio. Hex keeps no history of it.
    pub async fn transcribe(&self, samples: &[f32]) -> Result<String> {
        #[derive(Deserialize)]
        struct Transcription {
            transcript: String,
        }
        // Read every time: Hex picks a new port and token when it restarts.
        let api: LocalApi = serde_json::from_slice(
            &std::fs::read(&self.api_file).context("Hex's local API isn't available")?,
        )?;
        let mut url = reqwest::Url::parse("http://127.0.0.1/transcriptions")?;
        url.set_port(Some(api.port)).ok();
        url.query_pairs_mut()
            .append_pair("model", &self.config.wake_model)
            .append_pair("language", &self.config.language);
        let reply = self
            .http
            .post(url)
            .bearer_auth(api.token)
            .header("Content-Type", "audio/wav")
            .body(crate::audio::wav(samples))
            .send()
            .await?;
        if !reply.status().is_success() {
            let status = reply.status();
            bail!(
                "Hex refused a transcription ({status}): {}",
                reply.text().await?
            );
        }
        Ok(reply.json::<Transcription>().await?.transcript)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dictation_replies() {
        let parse = |exit, out: &str| parse_dictation(Some(exit), out.as_bytes(), b"");
        assert_eq!(
            parse(0, r#"{"version":6,"status":"transcript","text":"Fix it."}"#),
            Dictation::Text("Fix it.".into())
        );
        // A newer version with more fields still parses.
        assert_eq!(
            parse(
                0,
                r#"{"version":9,"status":"transcript","text":"a","new":[1]}"#
            ),
            Dictation::Text("a".into())
        );
        assert_eq!(
            parse(
                1,
                r#"{"version":6,"status":"error","code":"busy","message":"m"}"#
            ),
            Dictation::Busy
        );
        assert_eq!(parse(4, r#"{"code":"no-speech"}"#), Dictation::NoSpeech);
        assert_eq!(parse(0, r#"{"text":"  "}"#), Dictation::NoSpeech);
        assert_eq!(parse(3, ""), Dictation::NotRunning);
        assert_eq!(
            parse(
                1,
                r#"{"code":"failed","message":"the dictation was cancelled"}"#
            ),
            Dictation::Ended("the dictation was cancelled".into())
        );
    }

    #[test]
    fn text_without_success_is_not_a_transcript() {
        assert!(matches!(
            parse_dictation(None, br#"{"text":"half"}"#, b""),
            Dictation::Ended(_)
        ));
    }
}

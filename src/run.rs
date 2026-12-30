//! The hands-free loop: start phrase, dictation, routing, preview, paste.

use crate::{
    config::Config,
    hex::{Dictation, Hex},
    macos::{
        ax::{self, Target},
        hud::{self, Click, View},
        inject::{self, Outcome},
        window,
    },
    phrases::{self, Pin, Wake},
    pin, router,
    state::{Event, State},
    tiny::Tiny,
    vad::Silero,
    wake::{self, Listener},
};
use anyhow::{Result, bail};
use std::{process::Stdio, time::Duration};
use tokio::time::{Instant, sleep};

const MAX_CHOICES: usize = 5;
/// How long Hex gets to finish transcribing after it is told to stop.
const FINISH_WAIT: Duration = Duration::from_secs(60);
const HEAR_OUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
enum Chime {
    Start,
    Sent,
    Canceled,
}

fn play(chime: Chime) {
    let sound = match chime {
        Chime::Start => "Tink",
        Chime::Sent => "Glass",
        Chime::Canceled => "Basso",
    };
    let played = tokio::process::Command::new("/usr/bin/afplay")
        .arg(format!("/System/Library/Sounds/{sound}.aiff"))
        .stdin(Stdio::null())
        .spawn();
    if let Err(e) = played {
        tracing::warn!("couldn't play a chime: {e}");
    }
}

/// Waits until the mute button is on, or off.
async fn until_muted(muted: bool) {
    while hud::is_muted() != muted {
        sleep(Duration::from_millis(50)).await;
    }
}

/// What to paste, and where the user said it should go.
struct Message {
    text: String,
    alias: Option<String>,
    /// Always ask before sending, e.g. when the recording hit its time limit.
    ask: bool,
}

pub struct App {
    config: Config,
    hex: Hex,
    /// Absent when Hex does the listening, after a start phrase.
    tiny: Option<Tiny>,
    state: State,
}

impl App {
    pub fn new(config: Config) -> Result<Self> {
        let hex = Hex::new(config.hex.clone())?;
        let tiny = Tiny::for_config(&config)?;
        Ok(Self {
            config,
            hex,
            tiny,
            state: State::Idle,
        })
    }

    fn step(&mut self, event: Event) -> Result<()> {
        let next = self.state.next(event)?;
        tracing::info!("{:?} -> {next:?}", self.state);
        self.state = next;
        Ok(())
    }

    /// Runs until interrupted, then ends any recording it started.
    pub async fn run(mut self) -> Result<()> {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        let result = tokio::select! {
            result = self.listen_forever() => result,
            _ = tokio::signal::ctrl_c() => Ok(()),
            _ = terminate.recv() => Ok(()),
        };
        if self.state == State::ListeningForHex {
            self.hex.cancel().await?;
        }
        result
    }

    async fn listen_forever(&mut self) -> Result<()> {
        let mut vad = Silero::new()?;
        loop {
            if self.config.require_start_phrase {
                tracing::info!("listening: say {:?} to start", self.config.start_phrase);
            } else {
                tracing::info!(
                    "listening: finish with {:?} to send",
                    self.config.stop_phrase
                );
            }
            hud::idle();
            let listen = async {
                let mut listener =
                    Listener::open(&self.config, &self.hex, self.tiny.as_ref(), &mut vad)?;
                let Some(tiny) = &self.tiny else {
                    return listener.wait_for_start().await.map(Some);
                };
                Ok(match listener.wait_for_message(tiny).await? {
                    wake::Message::Finished(wake) => Some(wake),
                    wake::Message::Aborted => None,
                })
            };
            // Either way the listener is dropped, which releases the microphone.
            let wake = tokio::select! {
                biased;
                () = until_muted(true) => {
                    tracing::info!("muted");
                    hud::muted();
                    until_muted(false).await;
                    tracing::info!("unmuted");
                    continue;
                }
                wake = listen => wake,
            };
            let wake = match wake {
                Ok(Some(wake)) => wake,
                Ok(None) => {
                    tracing::info!("dropped what was said");
                    play(Chime::Canceled);
                    continue;
                }
                Err(e) => {
                    tracing::warn!("{e:#}; retrying");
                    hud::show(View {
                        status: "Not listening".into(),
                        ..View::default()
                    });
                    sleep(Duration::from_secs(2)).await;
                    continue;
                }
            };
            let sent = self.handle(wake, &mut vad).await;
            hud::idle();
            match sent {
                Ok(()) => {
                    self.step(Event::Sent)?;
                    play(Chime::Sent);
                }
                Err(e) => {
                    tracing::info!("not sent: {e:#}");
                    self.step(Event::Canceled)?;
                    play(Chime::Canceled);
                }
            }
            sleep(Duration::from_millis(self.config.cooldown_ms)).await;
            self.step(Event::CooldownOver)?;
        }
    }

    /// One dictation. An error means it was not sent, for whatever reason.
    async fn handle(&mut self, wake: Wake, vad: &mut Silero) -> Result<()> {
        let Some(message) = self.take_message(wake, vad).await? else {
            // A pin command: done, with nothing to paste.
            self.step(Event::TargetsReady)?;
            return self.step(Event::Approved);
        };
        let targets = ax::scrape();
        let pinned = pin::current(&self.config)?;
        let candidates: Vec<_> = targets.iter().map(|t| t.info.clone()).collect();
        let decision = router::decide(
            &self.config,
            message.alias.as_deref(),
            pinned.as_deref(),
            &message.text,
            &candidates,
        )
        .await?;
        self.step(Event::TargetsReady)?;

        let chosen = decision
            .as_ref()
            .and_then(|d| targets.iter().find(|t| t.info.id == d.target_id))
            .map(ax::find_input);
        let chosen = chosen.as_ref();
        if let (Some(d), Some(t)) = (&decision, chosen) {
            tracing::info!("{} ({:.2}, {})", t.info.display(), d.confidence, d.reason);
        }
        let text = decision
            .as_ref()
            .and_then(|d| d.message.clone())
            .unwrap_or(message.text);
        let target = match (&decision, chosen) {
            (Some(d), Some(target))
                if !message.ask && router::is_sure(&self.config, d, &target.info) =>
            {
                self.preview(target, &text, vad).await?;
                target
            }
            _ => {
                let mut choices: Vec<_> = targets.iter().collect();
                let named = message.alias.or(pinned);
                let named = named.and_then(|a| self.config.aliases.get(&a));
                if let Some(alias) = named {
                    let matches = |t: &&Target| router::alias_matches(alias, &t.info);
                    if choices.iter().any(matches) {
                        choices.retain(matches);
                    }
                }
                choices.sort_by_key(|t| {
                    (
                        chosen.is_none_or(|c| c.info.id != t.info.id),
                        chosen.is_none_or(|c| c.pid != t.pid),
                        !t.info.is_editable,
                    )
                });
                choices.truncate(MAX_CHOICES);
                self.ask(&choices, &text, vad).await?
            }
        };
        self.step(Event::Approved)?;
        // No Cancel button any more: from here on it is being pasted.
        hud::show(View {
            status: format!("Sending to {}", target.info.display()),
            is_busy: true,
            text: text.clone(),
            ..View::default()
        });
        self.inject(target, &text)
    }

    /// The finished text, or `None` when it was a pin command.
    async fn take_message(&mut self, wake: Wake, vad: &mut Silero) -> Result<Option<Message>> {
        let threshold = self.config.match_threshold;
        let mut ask = false;
        let one_breath = phrases::strip_stop(&wake.rest, &self.config);
        let text = if let Some(text) = one_breath {
            self.step(Event::WakeWithText)?;
            text.to_owned()
        } else {
            self.step(Event::Wake)?;
            play(Chime::Start);
            sleep(Duration::from_millis(self.config.chime_pause_ms)).await;
            let (heard, timed_out) = self.record(vad).await?;
            self.step(Event::Transcript)?;
            ask = timed_out;
            // Hex removes its stop phrase only when it was the one to hear it.
            let heard = phrases::strip_stop(&heard, &self.config).unwrap_or(&heard);
            format!("{} {heard}", wake.rest)
        };
        if phrases::strip_suffix(&text, &self.config.abort_phrase, threshold).is_some() {
            bail!("aborted by voice");
        }
        if let Some(command) = phrases::pin_command(&text, &self.config) {
            match command {
                Pin::Set(alias) => pin::set(&alias)?,
                Pin::Clear => pin::set("")?,
            }
            return Ok(None);
        }
        let (alias, text) = match wake.alias {
            Some(alias) => (Some(alias), text.trim().to_owned()),
            None => phrases::split_alias(&text, &self.config),
        };
        if text.is_empty() {
            bail!("nothing was dictated");
        }
        Ok(Some(Message { text, alias, ask }))
    }

    /// Lets Hex record. Returns the text and whether the time limit ended it.
    async fn record(&self, vad: &mut Silero) -> Result<(String, bool)> {
        let mut listener = if self.config.listen_during_capture {
            Some(Listener::open(
                &self.config,
                &self.hex,
                self.tiny.as_ref(),
                vad,
            )?)
        } else {
            None
        };
        hud::show(View {
            status: "Recording".into(),
            is_live: true,
            ..View::default()
        });
        let mut dictation = std::pin::pin!(self.hex.dictate());
        let mut limit = std::pin::pin!(sleep(Duration::from_secs(self.config.max_capture_seconds)));
        let mut timed_out = false;
        let ended = loop {
            let hear = async {
                match &mut listener {
                    Some(listener) => listener.hear().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                ended = &mut dictation => break ended?,
                () = &mut limit => {
                    if timed_out {
                        self.hex.cancel().await?;
                        bail!("Hex didn't finish transcribing");
                    }
                    timed_out = true;
                    limit.as_mut().reset(Instant::now() + FINISH_WAIT);
                    self.hex.stop().await?;
                }
                heard = hear => match heard {
                    Ok(text) => {
                        let ends_with = |phrase| {
                            phrases::strip_suffix(&text, phrase, self.config.match_threshold)
                                .is_some()
                        };
                        if ends_with(&self.config.abort_phrase) {
                            self.hex.cancel().await?;
                            bail!("aborted by voice");
                        }
                        if phrases::strip_stop(&text, &self.config).is_some() {
                            // Hex may have heard it first and stopped already.
                            if let Err(e) = self.hex.stop().await {
                                tracing::debug!("{e:#}");
                            }
                        }
                    }
                    Err(e) => {
                        tracing::warn!("no longer listening for phrases: {e:#}");
                        listener = None;
                    }
                },
            }
        };
        match ended {
            Dictation::Text(text) => Ok((text, timed_out)),
            Dictation::NoSpeech => bail!("Hex heard no speech"),
            Dictation::Busy => bail!("Hex is busy with another dictation"),
            Dictation::NotRunning => bail!("Hex isn't running; start it with `hex start`"),
            Dictation::Ended(why) => bail!("Hex ended the dictation: {why}"),
        }
    }

    /// Shows where the text is going. Returns once the countdown runs out.
    async fn preview(&self, target: &Target, text: &str, vad: &mut Silero) -> Result<()> {
        hud::take_click();
        hud::show(View {
            status: format!("Sending to {}", target.info.display()),
            is_busy: true,
            text: text.to_owned(),
            cancel: "Cancel",
            ..View::default()
        });
        let countdown = Duration::from_millis(self.config.preview_countdown_ms);
        self.wait_for_answer(0, Some(countdown), vad)
            .await
            .map(drop)
    }

    /// Holds the text until the user picks one of the numbered targets.
    async fn ask<'t>(
        &self,
        choices: &[&'t Target],
        text: &str,
        vad: &mut Silero,
    ) -> Result<&'t Target> {
        if choices.is_empty() {
            bail!("no window to send to");
        }
        let names: Vec<_> = choices.iter().map(|t| t.info.display()).collect();
        for (i, name) in names.iter().enumerate() {
            tracing::info!("{}. {name}", i + 1);
        }
        hud::take_click();
        hud::show(View {
            status: "Where should this go? Say a number.".into(),
            text: text.to_owned(),
            choices: names,
            cancel: "Cancel",
            ..View::default()
        });
        match self.wait_for_answer(choices.len(), None, vad).await? {
            Some(i) => Ok(choices[i]),
            None => bail!("no target was picked"),
        }
    }

    /// Waits for a click or a spoken number, for as long as it takes if there is
    /// no time limit. `None` when the time runs out;
    /// an error when canceled.
    async fn wait_for_answer(
        &self,
        choices: usize,
        time: Option<Duration>,
        vad: &mut Silero,
    ) -> Result<Option<usize>> {
        let started = Instant::now();
        let mut listener = Listener::open(&self.config, &self.hex, self.tiny.as_ref(), vad)
            .inspect_err(|e| tracing::warn!("clicks only: {e:#}"))
            .ok();
        loop {
            match hud::take_click() {
                Some(Click::Cancel) => bail!("canceled"),
                Some(Click::Choice(i)) if i < choices => {
                    tracing::info!("picked {} by click", i + 1);
                    return Ok(Some(i));
                }
                _ => {}
            }
            if let Some(time) = time {
                let talking = listener.as_ref().is_some_and(Listener::is_hearing_speech);
                // Someone still talking may be saying "cancel", so hear them out.
                let time = if talking { time + HEAR_OUT } else { time };
                if started.elapsed() >= time {
                    return Ok(None);
                }
            }
            let Some(open) = &mut listener else {
                sleep(Duration::from_millis(50)).await;
                continue;
            };
            match open.hear_within(Duration::from_millis(100)).await {
                Ok(Some(text)) => {
                    let said = |phrase: &str| {
                        phrases::strip_suffix(&text, phrase, self.config.match_threshold)
                            // A question may stay up during a chat, so then
                            // "cancel" must be all that was said.
                            .is_some_and(|before| time.is_some() || before.is_empty())
                    };
                    if said("cancel") || said(&self.config.abort_phrase) {
                        bail!("canceled by voice");
                    }
                    if let Some(i) = phrases::choice(&text, choices) {
                        tracing::info!("picked {} by voice", i + 1);
                        return Ok(Some(i));
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!("clicks only: {e:#}");
                    listener = None;
                }
            }
        }
    }

    fn inject(&self, target: &Target, text: &str) -> Result<()> {
        let bundle = &target.info.bundle_id;
        let previous = window::front_to_back().first().copied();
        let text = phrases::clean_for_paste(text, ax::runs_commands(&target.info));
        let options = inject::Options {
            press_return: self.config.press_return,
            submit_delay: self.config.submit_delay(bundle),
            restore_delay: self.config.restore_clipboard_delay(bundle),
        };
        let outcome = inject::send(target, &text, &options)?;
        tracing::info!("{outcome:?}: {}", target.info.display());
        if outcome == Outcome::PastedOnly && self.config.press_return {
            tracing::warn!("pasted, but the focus moved, so Return was not pressed");
        }
        if let Some(pid) = previous.filter(|&p| self.config.restore_previous_app && p != target.pid)
        {
            window::restore(pid);
        }
        Ok(())
    }
}

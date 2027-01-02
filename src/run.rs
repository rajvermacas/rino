//! The hands-free loop: start phrase, dictation, routing, preview, paste.

use crate::{
    audio,
    chime::{self, Chime},
    config::{self, Config},
    feedback::{self, Sent},
    hex::{Dictation, Hex},
    judge::Judge,
    loudness::Usual,
    macos::{
        ax::{self, Focus, Target},
        hud::{self, Click, View},
        inject::{self, Outcome},
        review, settings, window,
    },
    phrases::{self, Pin, Wake},
    pin, playback, router,
    speech::Recognizer,
    state::{Event, State},
    teach,
    vad::Silero,
    wake::{self, Draft, Input, Listener, Overheard, Resume},
};
use anyhow::{Context, Result, bail};
use std::{pin::pin, time::Duration};
use tokio::time::{Instant, sleep, timeout};

const MAX_CHOICES: usize = 5;
const MAX_LAST_BOXES: usize = 20;
/// Longer speech is not just "unmute", so it is not even looked at.
const LONGEST_UNMUTE: usize = audio::RATE * 4;
const POLL: Duration = Duration::from_millis(30);
/// How long Hex gets to finish transcribing after it is told to stop.
const FINISH_WAIT: Duration = Duration::from_secs(60);

/// Whether not even "unmute" is to be heard: nobody is here, or a recording plays.
fn is_off() -> bool {
    window::is_away() || playback::is_playing()
}

/// Waits until Rino should not listen, or should again. It doesn't while it is muted,
/// or while nobody is at the screen: it would take any voice in the room for a message.
async fn until_paused(paused: bool) {
    while (hud::is_muted() || is_off()) != paused {
        sleep(Duration::from_millis(100)).await;
    }
}

/// Plays a sound each time Rino is muted or unmuted, whichever way it was done.
async fn sound_mute() {
    let mut was_muted = hud::is_muted();
    loop {
        sleep(Duration::from_millis(50)).await;
        let is_muted = hud::is_muted();
        if is_muted != was_muted {
            chime::play(Chime::Muted);
            was_muted = is_muted;
        }
    }
}

/// Waits until the speaker wants to teach Rino their sounds.
async fn until_taught() {
    while !settings::wants_to_teach() {
        sleep(Duration::from_millis(100)).await;
    }
}

/// Waits until "unmute" is said while Rino is muted. The microphone is off while nobody is
/// there. It never ends if the microphone can't be used: the button still works.
async fn until_asked_to_unmute(
    config: &Config,
    hex: &Hex,
    recognizer: Option<&Recognizer>,
    vad: &mut Silero,
) {
    let Some(recognizer) = recognizer else {
        return std::future::pending().await;
    };
    let mut has_warned = false;
    loop {
        if hud::is_muted() && !is_off() {
            match hear_unmute(config, hex, recognizer, vad).await {
                Ok(true) => return,
                Ok(false) => {}
                Err(e) if !has_warned => {
                    tracing::warn!("can't hear \"unmute\": {e:#}");
                    has_warned = true;
                }
                Err(_) => {}
            }
        }
        sleep(Duration::from_secs(1)).await;
    }
}

/// Whether "unmute" was said before the user went away.
async fn hear_unmute(
    config: &Config,
    hex: &Hex,
    recognizer: &Recognizer,
    vad: &mut Silero,
) -> Result<bool> {
    let mut listener = Listener::open(config, hex, Some(recognizer), vad)?;
    while !is_off() {
        if let Some(speech) = listener.next_utterance().await?
            && speech.len() < LONGEST_UNMUTE
            && recognizer.is_unmute(&speech)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Waits until Clear is clicked.
async fn until_cleared() {
    while !hud::take_cancel() {
        sleep(Duration::from_millis(100)).await;
    }
}

/// What to paste, and where the user said it should go.
struct Message {
    text: String,
    exact: Option<phrases::Exact>,
    alias: Option<String>,
    /// Always ask before sending, e.g. when the recording hit its time limit.
    ask: bool,
}

pub struct App {
    config: Config,
    hex: Hex,
    /// Absent when Hex does the listening, after a start phrase.
    recognizer: Option<Recognizer>,
    judge: Option<Judge>,
    /// The window of the last message, offered first when Rino has to ask.
    last: Option<ax::Element>,
    /// Each window with the box last written into, the latest at the end.
    last_boxes: Vec<(ax::Element, ax::Element)>,
    state: State,
}

/// Where a message may go: the inputs of the window that the speaker is in, and the
/// windows that `alias` stands for. The local model gets every window, because it
/// isn't good enough at picking one of all apps.
pub fn possible_targets(
    config: &Config,
    window: Option<&ax::Focus>,
    alias: Option<&str>,
) -> Vec<Target> {
    let mut targets = window.map(ax::Focus::targets).unwrap_or_default();
    let alias = alias.and_then(|a| config.aliases.get(a));
    if alias.is_some() || config.router.on_this_mac {
        targets.extend(ax::scrape().into_iter().filter_map(|mut t| {
            let is_meant = alias.is_none_or(|a| router::alias_matches(a, &t.info));
            let is_listed = window.is_some_and(|w| w.is_in(&t.window)) && t.info.is_editable;
            t.info.is_focused = false;
            (is_meant && !is_listed).then_some(t)
        }));
    }
    targets
}

/// Types `text` into `target`, and then presses Return if wanted.
pub fn paste(config: &Config, target: &Target, text: &str, press_return: bool) -> Result<()> {
    let press_return = press_return && config.press_return;
    let bundle = &target.info.bundle_id;
    let previous = window::front_to_back().first().copied();
    let text = phrases::clean_for_paste(text, ax::runs_commands(&target.info));
    let options = inject::Options {
        press_return,
        submit_delay: config.submit_delay(bundle),
        restore_delay: config.restore_clipboard_delay(bundle),
    };
    let outcome = inject::send(target, &text, &options)?;
    tracing::info!("{outcome:?}: {}", target.info.display());
    if outcome == Outcome::PastedOnly && press_return {
        tracing::warn!("pasted, but the focus moved, so Return was not pressed");
    }
    if let Some(pid) = previous.filter(|&p| config.restore_previous_app && p != target.pid) {
        window::restore(pid);
    }
    Ok(())
}

/// Opens an app and returns the input that has the cursor.
fn open_for_text(app: &window::Installed) -> Result<Target> {
    tracing::info!("opening {}", app.name);
    hud::show(View {
        status: format!("Opening {}…", app.name),
        is_busy: true,
        ..View::default()
    });
    let running = window::open(app)?;
    let focus = ax::focus_input(&running, Duration::from_secs(8))
        .with_context(|| format!("{} has no text box to type in", app.name))?;
    let mut targets = focus.targets().into_iter();
    targets
        .find(|t| t.info.is_focused)
        .with_context(|| format!("lost the text box of {}", app.name))
}

impl App {
    pub fn new(config: Config) -> Result<Self> {
        let hex = Hex::new(config.hex.clone())?;
        let recognizer = Recognizer::for_config(&config)?;
        // Only the router uses it, and only if the settings ask for it.
        let judge = if config.router.on_this_mac {
            Judge::start(&config::data_dir()?.join("jev-style"))
        } else {
            None
        };
        Ok(Self {
            config,
            hex,
            recognizer,
            judge,
            last: None,
            last_boxes: Vec::new(),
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

    /// Returns once Rino should listen again, or learn sounds. `unsent` stays, unless the
    /// user clears it.
    async fn stay_muted(&self, unsent: &mut Draft, vad: &mut Silero) {
        tracing::info!("not listening, muted: {}", hud::is_muted());
        hud::muted(unsent.text(""));
        {
            let recognizer = self.recognizer.as_ref();
            let asked = until_asked_to_unmute(&self.config, &self.hex, recognizer, vad);
            let mut asked = pin!(asked);
            loop {
                tokio::select! {
                    () = until_paused(false) => break,
                    () = &mut asked => {
                        tracing::info!("unmuted by voice");
                        hud::unmute();
                        break;
                    }
                    () = until_taught() => break,
                    () = until_cleared() => {
                        tracing::info!("cleared while muted");
                        chime::play(Chime::Canceled);
                        unsent.throw_away();
                        hud::muted(String::new());
                    }
                }
            }
        }
        // Or else it hardly notices a short word after "unmute".
        vad.forget();
        // Clicked at the same moment as Unmute.
        if hud::take_cancel() {
            tracing::info!("cleared while muted");
            unsent.throw_away();
        }
        tracing::info!("listening again");
    }

    async fn listen_forever(&mut self) -> Result<()> {
        tokio::spawn(sound_mute());
        let mut vad = Silero::new()?;
        let mut resume: Option<Resume> = None;
        // Kept while muted, and while the microphone is gone.
        let mut unsent = Draft::default();
        let mut started_in = None;
        let mut usual = Usual::new(settings::voice_levels());
        loop {
            if settings::take_wish_to_teach()
                && let Some(recognizer) = &self.recognizer
            {
                tracing::info!("learning the speaker's sounds");
                let taught = teach::teach(&self.config, &self.hex, recognizer, &mut vad).await;
                let text = taught.unwrap_or_else(|e| format!("That didn't work: {e:#}"));
                hud::notice("Your sounds", text);
            }
            if self.config.require_start_phrase {
                tracing::info!("listening: say {:?} to start", self.config.start_phrase);
            } else {
                tracing::info!("listening: finish with \"send it now\" to send");
            }
            let (speech, input) = match resume.take() {
                Some(r) => {
                    unsent = r.draft;
                    (Some(r.speech), Some(r.input))
                }
                None => {
                    hud::idle();
                    (None, None)
                }
            };
            let listen = async {
                let input = input.map_or_else(Input::open, Ok)?;
                let recognizer = self.recognizer.as_ref();
                let mut listener =
                    Listener::new(&self.config, &self.hex, recognizer, &mut vad, input);
                let Some(recognizer) = recognizer else {
                    let wake = listener.wait_for_start().await?;
                    return Ok(Some((wake, None)));
                };
                Ok(
                    match listener
                        .wait_for_message(
                            recognizer,
                            &mut unsent,
                            &mut started_in,
                            &mut usual,
                            speech,
                        )
                        .await?
                    {
                        wake::Message::Finished { wake, draft } => {
                            Some((wake, draft.map(|d| (d, listener.into_input()))))
                        }
                        wake::Message::Aborted => None,
                    },
                )
            };
            // When muted, the listener is dropped, and with it what was being said.
            let wake: Result<_> = tokio::select! {
                biased;
                () = until_paused(true) => {
                    self.stay_muted(&mut unsent, &mut vad).await;
                    continue;
                }
                () = until_taught() => continue,
                wake = listen => wake,
            };
            let levels;
            let (wake, draft) = match wake {
                Ok(Some(heard)) => {
                    levels = heard.1.as_ref().map_or(&unsent, |(d, _)| d).levels();
                    unsent = Draft::default();
                    heard
                }
                Ok(None) => {
                    unsent = Draft::default();
                    tracing::info!("dropped what was said");
                    chime::play(Chime::Canceled);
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
            let sent = self
                .handle(wake, draft, started_in.as_ref(), &mut vad, &mut usual)
                .await;
            if let Ok(Some(more)) = sent {
                tracing::info!("not finished: going on with the message");
                self.step(Event::Resumed)?;
                resume = Some(more);
                continue;
            }
            hud::idle();
            match sent {
                Ok(_) => {
                    usual.learn(&levels, Instant::now().into_std());
                    settings::save_voice_levels(usual.levels());
                    self.step(Event::Sent)?;
                    chime::play(Chime::Sent);
                }
                Err(e) => {
                    tracing::info!("not sent: {e:#}");
                    self.step(Event::Canceled)?;
                    chime::play(Chime::Canceled);
                }
            }
            sleep(Duration::from_millis(self.config.cooldown_ms)).await;
            self.step(Event::CooldownOver)?;
        }
    }

    /// One dictation. An error means it was not sent, for whatever reason.
    /// If the speaker goes on before it is, the message is given back.
    async fn handle(
        &mut self,
        wake: Wake,
        draft: Option<(Draft, Input)>,
        started_in: Option<&Focus>,
        vad: &mut Silero,
        usual: &mut Usual,
    ) -> Result<Option<Resume>> {
        let Some(message) = self.take_message(wake, vad).await? else {
            // A pin command: done, with nothing to paste.
            self.step(Event::TargetsReady)?;
            self.step(Event::Approved)?;
            return Ok(None);
        };
        tracing::info!("message {:?}", message.text);
        let dictated = message.exact.as_ref().map_or(&message.text, |e| &e.text);
        if review::take_dictated(dictated) {
            tracing::info!("written into the feedback");
            self.step(Event::TargetsReady)?;
            self.step(Event::Approved)?;
            return Ok(None);
        }
        let number = draft.as_ref().and_then(|(d, _)| d.number());
        let pauses = draft
            .as_ref()
            .map_or(Vec::new(), |(d, _)| d.pauses().to_vec());
        let heard = match &draft {
            Some((draft, _)) => draft.text(""),
            None => message.text.clone(),
        };
        hud::take_click();
        hud::show(View {
            status: "Sending…".into(),
            is_busy: true,
            text: message.text.clone(),
            cancel: "Cancel",
            ..View::default()
        });
        let pinned = pin::current(&self.config)?;
        let alias = message.alias.as_deref().or(pinned.as_deref());
        // Without the start phrase it is known where the speaker began.
        let mut targets = possible_targets(&self.config, started_in, alias);
        if targets.is_empty() {
            tracing::info!("no text box where the speaker began, trying the window in front");
            targets = possible_targets(&self.config, ax::focus().as_ref(), alias);
        }
        tracing::info!("{} text boxes to choose from", targets.len());
        let mut candidates: Vec<_> = targets.iter().map(|t| t.info.clone()).collect();
        let apps = window::installed_apps();
        if !self.config.router.on_this_mac {
            let names: Vec<_> = apps.iter().map(|a| a.name.clone()).collect();
            candidates.extend(router::app_choices(&names));
        }
        // The LLM may know the place already. Without a word about it, it is the cursor's.
        let is_free = alias.is_none() && !message.ask;
        // A spoken alias is still in the LLM's text.
        let is_whole = message.alias.is_none() && !message.ask;
        let exact = message.exact.filter(|e| {
            // Only the LLM's text has the command. A name in it does no harm.
            is_whole || (!message.ask && e.text.starts_with(crate::writer::SIDE_CHAT))
        });
        let known = exact.as_ref().filter(|_| is_free).and_then(|e| {
            let named = |t: &&Target| t.input.is_some() && t.input == e.input;
            let (target, reason) = match targets.iter().find(named) {
                Some(target) => (Some(target), "named by the speaker"),
                None if e.has_instruction => return None,
                None => (targets.iter().find(|t| t.info.is_focused), "focused input"),
            };
            Some(target.map(|t| router::Decision {
                target_id: t.info.id.clone(),
                confidence: 1.0,
                reason: reason.into(),
                message: None,
            }))
        });
        let mut decision = if let Some(known) = known {
            known
        } else {
            let deciding = router::decide(
                &self.config,
                self.judge.as_ref(),
                message.alias.as_deref(),
                pinned.as_deref(),
                &message.text,
                &candidates,
            );
            let mut deciding = pin!(deciding);
            let mut decision = None;
            let (draft, input) = draft.unzip();
            let mut listener = input
                .map_or_else(Input::open, Ok)
                .map(|i| Listener::new(&self.config, &self.hex, self.recognizer.as_ref(), vad, i))
                .inspect_err(|e| tracing::warn!("clicks only: {e:#}"))
                .ok();
            loop {
                if hud::take_click() == Some(Click::Cancel) {
                    bail!("canceled");
                }
                let overheard = match &mut listener {
                    Some(l) => l.overhear(usual).await.unwrap_or_else(|e| {
                        tracing::warn!("clicks only: {e:#}");
                        listener = None;
                        None
                    }),
                    None => None,
                };
                if matches!(overheard, Some(Overheard::Cancel)) {
                    bail!("canceled by voice");
                }
                if let (Some(Overheard::Speech(speech)), Some(_), Some(_)) =
                    (overheard, &draft, &listener)
                {
                    return Ok(draft.zip(listener).map(|(draft, listener)| Resume {
                        draft,
                        speech,
                        input: listener.into_input(),
                    }));
                }
                // Someone talking again may not be finished, so hear them out.
                let is_talking = draft.is_some()
                    && listener
                        .as_ref()
                        .is_some_and(|l| l.is_hearing_speaker(usual, true));
                match decision.take() {
                    Some(decision) if !is_talking => break decision,
                    Some(waiting) => {
                        decision = Some(waiting);
                        sleep(POLL).await;
                    }
                    None => decision = timeout(POLL, &mut deciding).await.ok().transpose()?,
                }
            }
        };
        self.step(Event::TargetsReady)?;
        if let Some(d) = &decision
            && let Some(app) = candidates.iter().find(|c| c.id == d.target_id)
            && app.is_app()
            && let Some(app) = apps.iter().find(|a| a.name == app.app_name)
        {
            match open_for_text(app) {
                Ok(mut target) => {
                    target.info.id = d.target_id.clone();
                    targets.push(target);
                }
                // The question below keeps the text.
                Err(e) => tracing::warn!("{e:#}"),
            }
        }

        // Without a cursor in any of several boxes, the conversation goes on in the one last
        // used. In a window that is new to Rino, the message shows which one it is for.
        let boxes: Vec<_> = targets.iter().map(|t| &t.info).collect();
        let has_choice = boxes.len() > 1 && !boxes.iter().any(|c| c.is_focused);
        let router = &self.config.router;
        let has_choice = has_choice && !message.ask && message.alias.is_none();
        if decision.is_none() && has_choice {
            let is_last = |t: &&Target| {
                let mut used = self.last_boxes.iter();
                used.any(|(w, b)| *w == t.window && t.input.as_ref() == Some(b))
            };
            decision = targets.iter().find(is_last).map(|t| router::Decision {
                target_id: t.info.id.clone(),
                confidence: 1.0,
                reason: "the box last used in this window".into(),
                message: None,
            });
        }
        if decision.is_none() && has_choice && router.enabled && !router.on_this_mac {
            let chooser = router::Chooser::new(&self.config);
            let chosen = chooser.box_for(&message.text, &boxes).await;
            decision = chosen.unwrap_or_else(|e| {
                tracing::warn!("no box chosen: {e:#}");
                None
            });
        }
        if targets.is_empty() {
            // Nowhere to type in this window, so ask for another.
            targets = ax::scrape();
        }
        let chosen = decision
            .as_ref()
            .and_then(|d| targets.iter().find(|t| t.info.id == d.target_id))
            .map(ax::find_input);
        let chosen = chosen.as_ref();
        if let (Some(d), Some(t)) = (&decision, chosen) {
            tracing::info!("{} ({:.2}, {})", t.info.display(), d.confidence, d.reason);
        }
        let by_router = decision.as_ref().and_then(|d| d.message.clone());
        let text = exact.map(|e| e.text).or(by_router).unwrap_or(message.text);
        tracing::info!("to type {text:?}");
        let target = match (&decision, chosen) {
            (Some(d), Some(target)) if !message.ask && target.info.is_editable => target,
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
                        self.last.as_ref().is_none_or(|w| *w != t.window),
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
            status: format!("Sending to {}", target.info.app_name),
            is_busy: true,
            text: text.clone(),
            ..View::default()
        });
        let window = target.window.clone();
        let input = target.input.clone();
        paste(&self.config, target, &text, true)?;
        feedback::sent(&Sent {
            message: number,
            at: feedback::now_ms(),
            heard,
            text: text.clone(),
            pauses,
            app: target.info.app_name.clone(),
            window: target.info.window_title.clone(),
            text_box: target.info.ax_label_or_placeholder.clone(),
            place_because: decision.map_or("chosen by the user".into(), |d| d.reason),
            version: settings::version(),
            model: settings::model().to_string(),
            effort: settings::effort().to_string(),
        });
        if let Some(input) = input {
            self.last_boxes.retain(|(w, _)| *w != window);
            self.last_boxes.push((window.clone(), input));
            let extra = self.last_boxes.len().saturating_sub(MAX_LAST_BOXES);
            self.last_boxes.drain(..extra);
        }
        self.last = Some(window);
        Ok(None)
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
            chime::play(Chime::Start);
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
        Ok(Some(Message {
            text,
            exact: wake.exact,
            alias,
            ask,
        }))
    }

    /// Lets Hex record. Returns the text and whether the time limit ended it.
    async fn record(&self, vad: &mut Silero) -> Result<(String, bool)> {
        let mut listener = if self.config.listen_during_capture {
            Some(Listener::open(
                &self.config,
                &self.hex,
                self.recognizer.as_ref(),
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
        let names: Vec<_> = choices.iter().map(|t| t.info.describe()).collect();
        for (i, name) in names.iter().enumerate() {
            tracing::info!("{}. {name}", i + 1);
        }
        hud::take_click();
        hud::show(View {
            status: "Send to which window? Say its number.".into(),
            text: text.to_owned(),
            choices: names.clone(),
            cancel: "Cancel",
            ..View::default()
        });
        let picked = self.wait_for_answer(&names, vad).await?;
        Ok(choices[picked])
    }

    /// Waits for a click or a spoken choice, for as long as it takes. An error
    /// when canceled.
    async fn wait_for_answer(&self, choices: &[String], vad: &mut Silero) -> Result<usize> {
        let mut listener = Listener::open(&self.config, &self.hex, self.recognizer.as_ref(), vad)
            .inspect_err(|e| tracing::warn!("clicks only: {e:#}"))
            .ok();
        if let Some(open) = &mut listener {
            open.expect_short_answer();
        }
        loop {
            match hud::take_click() {
                Some(Click::Cancel) => bail!("canceled"),
                Some(Click::Choice(i)) if i < choices.len() => {
                    tracing::info!("picked {} by click", i + 1);
                    return Ok(i);
                }
                _ => {}
            }
            let Some(open) = &mut listener else {
                sleep(Duration::from_millis(50)).await;
                continue;
            };
            match open.hear_within(Duration::from_millis(100)).await {
                Ok(Some(text)) => {
                    tracing::info!("answer: {text:?}");
                    if wake::is_cancel(&text, &self.config) {
                        bail!("canceled by voice");
                    }
                    let by_meaning = || self.judge.as_ref()?.picked(&text, choices);
                    let number = phrases::choice(&text, choices.len());
                    if let Some(i) = number.or_else(by_meaning) {
                        tracing::info!("picked {} by voice", i + 1);
                        return Ok(i);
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
}

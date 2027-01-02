mod audio;
mod check;
mod chime;
mod cohere;
mod config;
mod feedback;
mod finish;
mod hex;
mod judge;
mod loudness;
mod macos;
mod mel;
mod notes;
mod onnx;
mod phrases;
mod pin;
mod playback;
mod recordings;
mod request;
mod romanize;
mod router;
mod run;
mod setup;
mod sound;
mod sounds;
mod speech;
mod state;
mod teach;
mod turn;
mod vad;
mod wake;
mod writer;

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use config::Config;
use macos::{ax, hud, inject};
use std::{io::Write, path::PathBuf, time::Duration};
use tracing_subscriber::fmt::writer::BoxMakeWriter;

/// Hands-free dictation into any app, on top of Hex.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Config file [default: ~/Library/Application Support/rino/config.toml]
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Listen for the start phrase (the default)
    Run,
    /// Learn from the labelled recordings how the speaker sounds when they have finished
    LearnEndings,
    /// Check the installed Hex and its settings
    ProbeHex {
        /// Also record one dictation; say something, then your stop phrase
        #[arg(long)]
        live: bool,
    },
    /// Say the name ten times, so Rino learns how Hex hears you
    Learn,
    /// Print what the microphone hears and whether it would start a dictation
    Listen,
    /// List the windows and inputs a transcript could go to
    ListTargets {
        #[arg(long)]
        json: bool,
    },
    /// Show where a transcript would go, without sending it
    Route { text: String },
    /// Paste text into a target from `list-targets`
    Inject {
        #[arg(long)]
        target: String,
        #[arg(long)]
        text: String,
        /// Only say what would happen
        #[arg(long)]
        dry_run: bool,
        /// Paste without pressing Return
        #[arg(long)]
        no_return: bool,
    },
    /// Always send to this alias
    Pin { alias: String },
    /// Stop sending to a pinned alias
    Unpin,
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "rino=info".into()),
        )
        .with_writer(log_writer())
        .with_ansi(!setup::is_app())
        .init();
    let cli = Cli::parse();
    let config = Config::load(cli.config)?;
    let command = cli.command.unwrap_or(Command::Run);
    if matches!(command, Command::Run | Command::Route { .. })
        && config.router.enabled
        && !config.router.on_this_mac
        && !setup::is_app()
    {
        let key = &config.llm.api_key_env;
        ensure!(
            key.is_empty() || setup::api_key(key).is_some(),
            "Rino needs ${key}; use scripts/start.sh, which reads ../.env"
        );
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    match command {
        Command::LearnEndings => {
            println!("{}", finish::learn_from_recordings()?);
            Ok(())
        }
        Command::Run => {
            if !setup::is_app() {
                require_accessibility()?;
            }
            let key_name = config.llm.api_key_env.clone();
            // AppKit needs the main thread, so the loop gets its own.
            std::thread::spawn(move || {
                let run = || {
                    if setup::is_app() {
                        setup::prepare(&config);
                    }
                    runtime.block_on(probe(&config))?;
                    let app = run::App::new(config.clone())?;
                    runtime.block_on(app.run())
                };
                let result: Result<()> = run();
                if let Err(e) = &result {
                    tracing::error!("{e:#}");
                    if setup::is_app() {
                        setup::show_error(&format!("Rino has to stop: {e:#}"));
                    }
                }
                inject::restore_now();
                std::process::exit(i32::from(result.is_err()));
            });
            hud::run_app(key_name);
            Ok(())
        }
        Command::ProbeHex { live } => runtime.block_on(async {
            probe(&config).await?;
            let hex = hex::Hex::new(config.hex.clone())?;
            hex.transcribe(&vec![0.0; audio::RATE]).await?;
            println!("clip transcription works");
            if live {
                println!("recording: speak, then say your stop phrase");
                println!("{:?}", hex.dictate().await?);
            }
            Ok(())
        }),
        Command::Learn => runtime.block_on(learn(config)),
        Command::Listen => runtime.block_on(async {
            let hex = hex::Hex::new(config.hex.clone())?;
            let recognizer = speech::Recognizer::for_config(&config)?;
            let mut vad = vad::Silero::new()?;
            let mut listener = wake::Listener::open(&config, &hex, recognizer.as_ref(), &mut vad)?;
            println!("listening; press Ctrl-C to stop");
            loop {
                let text = listener.hear().await?;
                println!("{text:?} -> {:?}", phrases::match_start(&text, &config));
            }
        }),
        Command::ListTargets { json } => {
            require_accessibility()?;
            let targets: Vec<_> = ax::scrape().into_iter().map(|t| t.info).collect();
            if json {
                println!("{}", serde_json::to_string_pretty(&targets)?);
            } else {
                for t in targets {
                    let editable = if t.is_editable { "editable" } else { "window" };
                    let focus = if t.is_focused { "*" } else { " " };
                    println!("{focus} {:<18} {editable:<9} {}", t.id, t.display());
                }
            }
            Ok(())
        }
        Command::Route { text } => {
            require_accessibility()?;
            let (alias, text) = phrases::split_alias(&text, &config);
            let pinned = pin::current(&config)?;
            let named = alias.as_deref().or(pinned.as_deref());
            let handles = run::possible_targets(&config, ax::focus().as_ref(), named);
            let mut targets: Vec<_> = handles.iter().map(|t| t.info.clone()).collect();
            if !config.router.on_this_mac {
                let apps = macos::window::installed_apps();
                let names: Vec<_> = apps.into_iter().map(|a| a.name).collect();
                targets.extend(router::app_choices(&names));
            }
            let judge = if config.router.on_this_mac {
                let judge = judge::Judge::start(&config::data_dir()?.join("jev-style"));
                // It takes a moment to load.
                std::thread::sleep(std::time::Duration::from_secs(3));
                judge
            } else {
                None
            };
            let decision = runtime.block_on(router::decide(
                &config,
                judge.as_ref(),
                alias.as_deref(),
                pinned.as_deref(),
                &text,
                &targets,
            ))?;
            let Some(decision) = decision else {
                println!("no decision: would ask");
                return Ok(());
            };
            let app = targets.iter().find(|c| c.id == decision.target_id);
            if let Some(app) = app.filter(|c| c.is_app()) {
                println!("would open {} ({:.2})", app.app_name, decision.confidence);
                println!("text: {:?}", decision.message.unwrap_or(text));
                return Ok(());
            }
            let target = handles
                .iter()
                .find(|t| t.info.id == decision.target_id)
                .map(ax::find_input)
                .context("the target is gone")?
                .info;
            let verdict = if router::is_sure(&config, &decision, &target) {
                "would send"
            } else {
                "would ask"
            };
            println!(
                "{verdict}: {} ({}, {:.2})",
                target.display(),
                decision.reason,
                decision.confidence
            );
            println!("text: {:?}", decision.message.unwrap_or(text));
            Ok(())
        }
        Command::Inject {
            target,
            text,
            dry_run,
            no_return,
        } => {
            require_accessibility()?;
            let target = ax::scrape()
                .into_iter()
                .find(|t| t.info.id == target)
                .context("no such target; its title may have changed, so list them again")?;
            let bundle = &target.info.bundle_id;
            let text = phrases::clean_for_paste(&text, ax::runs_commands(&target.info));
            let options = inject::Options {
                press_return: config.press_return && !no_return,
                submit_delay: config.submit_delay(bundle),
                restore_delay: config.restore_clipboard_delay(bundle),
            };
            if dry_run {
                println!(
                    "would paste {text:?} into {} (editable: {}), {} Return",
                    target.info.display(),
                    target.info.is_editable,
                    if options.press_return {
                        "then press"
                    } else {
                        "without"
                    },
                );
                return Ok(());
            }
            println!("{:?}", inject::send(&target, &text, &options)?);
            inject::wait_for_clipboard();
            Ok(())
        }
        Command::Pin { alias } => {
            ensure!(
                config.aliases.contains_key(&alias),
                "no alias {alias:?} in the config"
            );
            pin::set(&alias)
        }
        Command::Unpin => pin::set(""),
    }
}

async fn learn(mut config: Config) -> Result<()> {
    const ROUNDS: usize = 10;
    let hex = hex::Hex::new(config.hex.clone())?;
    let mut vad = vad::Silero::new()?;
    let mut listener = wake::Listener::open(&config, &hex, None, &mut vad)?;
    println!("Each time you see \"say it\", say just the name, in your normal voice.\n");
    let mut found = Vec::new();
    let (mut known, mut unheard, mut blank, mut strange) = (0, 0, 0, 0);
    for round in 1..=ROUNDS {
        print!("{round:>2}/{ROUNDS}  say it ...  ");
        std::io::stdout().flush()?;
        let Some(text) = listener.hear_within(Duration::from_secs(6)).await? else {
            unheard += 1;
            println!("no speech detected");
            continue;
        };
        if phrases::words(&text).is_empty() {
            blank += 1;
            println!("heard you, but Hex found no words");
        } else if phrases::match_start(&text, &config).is_some() {
            known += 1;
            println!("{text:?}, already works");
        } else if phrases::is_learnable(&text, &config) {
            println!("{text:?}, learned");
            found.push(text);
        } else {
            strange += 1;
            println!("{text:?}, too different to learn");
        }
    }
    drop(listener);
    println!(
        "\n{known} already worked, {} learned, {strange} too different, {blank} without words, \
         {unheard} not detected",
        found.len()
    );
    config.save_learned(found)
}

fn log_writer() -> BoxMakeWriter {
    let file = setup::log_path().filter(|_| setup::is_app());
    match file.and_then(|path| setup::start_log(&path).ok()) {
        Some(file) => BoxMakeWriter::new(std::sync::Mutex::new(file)),
        None => BoxMakeWriter::new(std::io::stderr),
    }
}

fn require_accessibility() -> Result<()> {
    ensure!(
        ax::is_trusted(),
        "Accessibility is off for this app. Turn it on in System Settings > Privacy & Security > \
         Accessibility, for your terminal if you started rino there"
    );
    Ok(())
}

/// Prints what matters about Hex, and refuses a setup that can't finish.
async fn probe(config: &Config) -> Result<()> {
    if !config.require_start_phrase {
        println!("everything you say before {:?} is sent", config.stop_phrase);
        return Ok(());
    }
    let health = hex::Hex::new(config.hex.clone())?.health().await?;
    println!(
        "Hex {} is {}, model {} ({})",
        health.version,
        health.state,
        health.model,
        if health.streams {
            "streams"
        } else {
            "doesn't stream"
        },
    );
    ensure!(health.ready, "Hex is missing a permission or its model");
    let same = health
        .stop_phrase
        .as_deref()
        .is_some_and(|phrase| phrases::strip_suffix(phrase, &config.stop_phrase, 1.0) == Some(""));
    match (&health.stop_phrase, health.streams) {
        (Some(phrase), true) if same => println!("Hex stops on {phrase:?}"),
        _ if config.listen_during_capture => {
            println!("rino will stop Hex on {:?}", config.stop_phrase);
        }
        (Some(phrase), true) => bail!(
            "Hex stops on {phrase:?} but stop_phrase is {:?}; make them the same",
            config.stop_phrase
        ),
        _ => bail!(
            "Hex can't stop by voice: its stop phrase is off or its model doesn't stream. \
             Change that in Hex, or set listen_during_capture = true"
        ),
    }
    Ok(())
}

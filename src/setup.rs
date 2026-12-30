//! What Rino needs when it is opened as an app, with no terminal to set it up
//! or to read messages in: the API key, permissions and dialogs.

use crate::{
    config::Config,
    macos::{ax, settings},
};
use anyhow::{Context, Result, ensure};
use std::{
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::Duration,
};

const SERVICE: &str = "local.rino";
const ACCESSIBILITY: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";

/// Whether this is Rino.app rather than the bare program.
pub fn is_app() -> bool {
    std::env::current_exe().is_ok_and(|path| path.to_string_lossy().contains(".app/Contents/"))
}

/// Where the app logs. The log starts over at each launch.
pub fn log_path() -> Option<PathBuf> {
    std::env::home_dir().map(|home| home.join("Library/Logs/Rino.log"))
}

/// The API key called `name`: the one from Settings, or else from the
/// environment.
pub fn api_key(name: &str) -> Option<String> {
    let from_environment = || std::env::var(name).ok().filter(|key| !key.is_empty());
    from_keychain(name).or_else(from_environment)
}

fn from_keychain(name: &str) -> Option<String> {
    let out = Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", SERVICE, "-a", name, "-w"])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let key = String::from_utf8(out.stdout).ok()?.trim().to_owned();
    (out.status.success() && !key.is_empty()).then_some(key)
}

pub fn save_api_key(name: &str, key: &str) -> Result<()> {
    // The key goes in through stdin, because other programs can see arguments.
    let is_plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    ensure!(
        !key.is_empty() && key.chars().all(is_plain),
        "that doesn't look like an API key"
    );
    let mut security = Command::new("/usr/bin/security")
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdin = security.stdin.take().context("no stdin")?;
    writeln!(
        stdin,
        "add-generic-password -U -s {SERVICE} -a {name} -w {key}"
    )?;
    drop(stdin);
    security.wait()?;
    ensure!(
        from_keychain(name).as_deref() == Some(key),
        "the keychain didn't save the key"
    );
    Ok(())
}

pub fn show_error(message: &str) {
    let script = r#"on run argv
activate
display dialog (item 1 of argv) with title "Rino" buttons {"OK"} default button 1 with icon stop
end run"#;
    // Nothing is left to tell the user if even this fails.
    let _ = Command::new("/usr/bin/osascript")
        .args(["-e", script, message])
        .output();
}

/// Asks for whatever is missing. Without a key, Rino works but asks which
/// window to use more often.
pub fn prepare(config: &Config) {
    if !ax::is_trusted() {
        ax::ask_for_trust();
        let _ = Command::new("/usr/bin/open").arg(ACCESSIBILITY).status();
        while !ax::is_trusted() {
            thread::sleep(Duration::from_secs(1));
        }
    }
    let name = &config.jev.api_key_env;
    if config.jev.enabled && !name.is_empty() && api_key(name).is_none() {
        settings::open();
    }
}

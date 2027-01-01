//! The sounds that tell what Rino did.

use std::process::Stdio;

pub enum Chime {
    Start,
    Sent,
    Canceled,
    /// Muted or unmuted.
    Muted,
}

pub fn play(chime: Chime) {
    let sound = match chime {
        Chime::Start => "Tink",
        Chime::Sent => "Glass",
        Chime::Canceled | Chime::Muted => "Basso",
    };
    let played = tokio::process::Command::new("/usr/bin/afplay")
        .arg(format!("/System/Library/Sounds/{sound}.aiff"))
        .stdin(Stdio::null())
        .spawn();
    if let Err(e) = played {
        tracing::warn!("couldn't play a chime: {e}");
    }
}

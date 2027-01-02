//! The sounds that tell what Rino did. The speaker can choose them in the settings.

use crate::macos::settings;
use std::process::Stdio;

/// Those of macOS.
pub const SOUNDS: [&str; 14] = [
    "Basso",
    "Blow",
    "Bottle",
    "Frog",
    "Funk",
    "Glass",
    "Hero",
    "Morse",
    "Ping",
    "Pop",
    "Purr",
    "Sosumi",
    "Submarine",
    "Tink",
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Chime {
    Start,
    Sent,
    Noted,
    Canceled,
    /// Muted or unmuted.
    Muted,
}

impl Chime {
    /// The sound, unless the speaker chose another.
    pub fn usual(self) -> &'static str {
        match self {
            Self::Start => "Tink",
            Self::Sent => "Glass",
            Self::Noted => "Ping",
            Self::Canceled | Self::Muted => "Basso",
        }
    }
}

pub fn play(chime: Chime) {
    let Some(sound) = settings::sound(chime) else {
        return;
    };
    let played = tokio::process::Command::new("/usr/bin/afplay")
        .arg(format!("/System/Library/Sounds/{sound}.aiff"))
        .stdin(Stdio::null())
        .spawn();
    if let Err(e) = played {
        tracing::warn!("couldn't play a chime: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn macos_has_all_sounds() {
        for sound in SOUNDS {
            let file = format!("/System/Library/Sounds/{sound}.aiff");
            assert!(Path::new(&file).exists(), "{file}");
        }
        for chime in [
            Chime::Start,
            Chime::Sent,
            Chime::Noted,
            Chime::Canceled,
            Chime::Muted,
        ] {
            assert!(SOUNDS.contains(&chime.usual()));
        }
    }
}

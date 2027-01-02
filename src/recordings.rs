//! Keeps what the speaker said before each pause, if they asked for it in the settings, so
//! that a model can learn from their voice whether they have finished. Only on this Mac.

use crate::{audio, config};
use anyhow::{Context, Result};
use serde_json::Value;
use std::{
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

/// About 9 hours of speech. Nothing more is kept after that.
const MOST_BYTES: u64 = 1 << 30;

/// The speech that ended in a pause.
pub struct Recording {
    /// The number of the first pause in the message.
    pub message: u64,
    pub audio: Vec<f32>,
    /// The words in `audio`. The message may have begun before it.
    pub text: String,
}

fn folder() -> Result<PathBuf> {
    Ok(config::data_dir()?.join("recordings"))
}

/// The sound of one of them, by its name without an ending.
pub fn read(name: &str) -> Result<Vec<f32>> {
    let file = fs::read(folder()?.join(format!("{name}.wav")))?;
    // `audio::wav` puts 44 bytes before the samples.
    let samples = file.get(44..).context("no sound in the recording")?;
    let sample = |s: &[u8; 2]| f32::from(i16::from_le_bytes(*s)) / 32768.0;
    Ok(samples.as_chunks::<2>().0.iter().map(sample).collect())
}

/// The recordings of a message that are still there, in the order they were spoken.
pub fn of(message: u64) -> Vec<PathBuf> {
    let Some(files) = folder().ok().and_then(|f| fs::read_dir(f).ok()) else {
        return Vec::new();
    };
    let is_piece = |path: &PathBuf| {
        let name = path.file_name().and_then(|n| n.to_str());
        name.is_some_and(|n| n.starts_with(&format!("{message}-")) && n.ends_with(".wav"))
    };
    let mut pieces: Vec<_> = files.filter_map(|f| Some(f.ok()?.path())).collect();
    pieces.retain(is_piece);
    // The times in their names have the same number of digits.
    pieces.sort();
    pieces
}

/// Writes it as `<message>-<pause>.wav`, with `about` beside it as JSON.
pub fn keep(recording: &Recording, pause: u64, about: &Value) -> Result<()> {
    keep_in(&folder()?, recording, pause, about)
}

fn keep_in(folder: &Path, recording: &Recording, pause: u64, about: &Value) -> Result<()> {
    // Nobody else who uses this Mac may listen.
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)?;
    let sizes = fs::read_dir(folder)?.filter_map(|f| Some(f.ok()?.metadata().ok()?.len()));
    anyhow::ensure!(
        sizes.sum::<u64>() < MOST_BYTES,
        "the recordings take up 1 GB"
    );
    let name = format!("{}-{pause}", recording.message);
    let write = |ending: &str, bytes: &[u8]| -> Result<()> {
        let path = folder.join(format!("{name}.{ending}"));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .with_context(|| format!("writing {}", path.display()))?;
        Ok(file.write_all(bytes)?)
    };
    write("wav", &audio::wav(&recording.audio))?;
    write("json", &serde_json::to_vec(about)?)
}

/// Deletes all that was kept of a message, because the speaker threw it away.
pub fn forget(message: u64) {
    if let Err(e) = folder().and_then(|folder| forget_in(&folder, message)) {
        tracing::warn!("couldn't delete the recordings of a message: {e:#}");
    }
}

fn forget_in(folder: &Path, message: u64) -> Result<()> {
    if !folder.exists() {
        return Ok(());
    }
    let start = format!("{message}-");
    for file in fs::read_dir(folder)? {
        let file = file?;
        if file.file_name().to_string_lossy().starts_with(&start) {
            fs::remove_file(file.path())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_message_that_is_thrown_away_takes_its_recordings_with_it() {
        let folder = std::env::temp_dir().join(format!("rino-recordings-{}", std::process::id()));
        let keep = |message, pause| {
            let recording = Recording {
                message,
                audio: vec![0.1; 160],
                text: "Fix it".into(),
            };
            keep_in(&folder, &recording, pause, &json!({"fate": "went_on"})).unwrap();
        };
        keep(7, 7);
        keep(7, 9);
        keep(70, 70);
        forget_in(&folder, 7).unwrap();
        let mut left: Vec<_> = fs::read_dir(&folder)
            .unwrap()
            .map(|f| f.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        fs::remove_dir_all(&folder).unwrap();
        assert_eq!(left, ["70-70.json", "70-70.wav"]);
    }
}

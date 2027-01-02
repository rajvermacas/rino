//! Plays a message's recordings to the user, so that they can judge what Rino made of it.
//! Rino doesn't listen meanwhile, or it would take them for the speaker.

use std::{
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{Mutex, MutexGuard, PoisonError},
    thread::sleep,
    time::Duration,
};

/// The message that is playing, and the player of its current piece.
static PLAYING: Mutex<Option<(u64, Child)>> = Mutex::new(None);

fn playing() -> MutexGuard<'static, Option<(u64, Child)>> {
    PLAYING.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn is_playing() -> bool {
    playing().is_some()
}

/// Ends what is playing, and says which message it was.
pub fn stop() -> Option<u64> {
    let (message, mut player) = playing().take()?;
    // It may have ended already.
    player.kill().ok();
    player.wait().ok();
    Some(message)
}

/// Plays the pieces one after the other, in place of what is playing. Calls `ended` from
/// another thread when all were played, but not if it was stopped.
pub fn play(
    message: u64,
    pieces: Vec<PathBuf>,
    ended: impl FnOnce() + Send + 'static,
) -> std::io::Result<()> {
    stop();
    let start = |piece: &PathBuf| {
        Command::new("/usr/bin/afplay")
            .arg(piece)
            .stdin(Stdio::null())
            .spawn()
    };
    let mut pieces = pieces.into_iter();
    let Some(first) = pieces.next() else {
        return Ok(());
    };
    let first = start(&first)?;
    let mut id = first.id();
    *playing() = Some((message, first));
    std::thread::spawn(move || {
        loop {
            sleep(Duration::from_millis(50));
            let mut now = playing();
            // Another one plays now, or none.
            let Some((_, player)) = now.as_mut().filter(|(_, p)| p.id() == id) else {
                return;
            };
            if matches!(player.try_wait(), Ok(None)) {
                continue;
            }
            match pieces.next().map(|piece| start(&piece)) {
                Some(Ok(next)) => {
                    id = next.id();
                    *now = Some((message, next));
                }
                failed_or_done => {
                    if let Some(Err(e)) = failed_or_done {
                        tracing::warn!("couldn't play a recording: {e}");
                    }
                    *now = None;
                    drop(now);
                    return ended();
                }
            }
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio;
    use std::sync::mpsc;

    #[test]
    fn plays_all_pieces_and_says_so_unless_stopped() {
        let path = std::env::temp_dir().join(format!("rino-play-{}.wav", std::process::id()));
        std::fs::write(&path, audio::wav(&[0.0; 1600])).unwrap();
        let (tell, told) = mpsc::channel();
        let also = tell.clone();
        play(1, vec![path.clone(); 2], move || tell.send(()).unwrap()).unwrap();
        assert!(is_playing());
        told.recv_timeout(Duration::from_secs(20)).unwrap();
        assert!(!is_playing());

        play(2, vec![path.clone()], move || also.send(()).unwrap()).unwrap();
        assert_eq!(stop(), Some(2));
        assert!(!is_playing());
        assert!(told.recv_timeout(Duration::from_secs(2)).is_err());
        std::fs::remove_file(path).unwrap();
    }
}

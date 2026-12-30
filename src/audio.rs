//! Microphone to 16 kHz mono, and the WAV that Hex accepts.

use anyhow::{Context, Result, bail};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rubato::{Fft, FixedSync, Resampler, audioadapter_buffers::direct::InterleavedSlice};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

pub const RATE: usize = 16_000;
/// Input frames resampled at a time.
const CHUNK: usize = 1024;
/// A live device delivers audio many times a second, even in silence.
const STALL: Duration = Duration::from_secs(3);

/// An open microphone. Dropping it releases the device.
pub struct Mic {
    _stream: cpal::Stream,
    samples: rtrb::Consumer<f32>,
    failed: Arc<AtomicBool>,
    resampler: Fft<f32>,
    pending: Vec<f32>,
    last_audio: Instant,
}

impl Mic {
    pub fn open() -> Result<Self> {
        let device = cpal::default_host()
            .default_input_device()
            .context("no microphone")?;
        let config = device.default_input_config()?.config();
        let channels = usize::from(config.channels);
        let rate = config.sample_rate as usize;
        // Ten seconds, so nothing is lost while Hex checks a clip.
        let (mut producer, samples) = rtrb::RingBuffer::new(rate * 10);
        let failed = Arc::new(AtomicBool::new(false));
        let on_error = failed.clone();
        let stream = device.build_input_stream(
            config,
            move |data: &[f32], _: &_| {
                for frame in data.chunks_exact(channels) {
                    // When full, drop audio: this thread must never wait.
                    let _ = producer.push(frame.iter().sum::<f32>() / channels as f32);
                }
            },
            move |error| {
                tracing::warn!("microphone: {error}");
                on_error.store(true, Ordering::Relaxed);
            },
            None,
        )?;
        stream.play()?;
        Ok(Self {
            _stream: stream,
            samples,
            failed,
            resampler: Fft::new(rate, RATE, CHUNK, 1, FixedSync::Input)?,
            pending: Vec::new(),
            last_audio: Instant::now(),
        })
    }

    /// Audio since the last call. Fails when the device is gone, so the caller
    /// can open the new default one.
    pub fn read(&mut self) -> Result<Vec<f32>> {
        if self.failed.load(Ordering::Relaxed) {
            bail!("the microphone was lost");
        }
        let ready = self.samples.slots();
        if ready > 0 {
            self.last_audio = Instant::now();
        } else if self.last_audio.elapsed() > STALL {
            bail!("the microphone stopped sending audio");
        }
        self.pending
            .extend(self.samples.read_chunk(ready).into_iter().flatten());
        let mut out = Vec::new();
        while self.pending.len() >= CHUNK {
            let input = InterleavedSlice::new(&self.pending[..CHUNK], 1, CHUNK)?;
            out.extend(self.resampler.process(&input, None)?.take_data());
            self.pending.drain(..CHUNK);
        }
        Ok(out)
    }
}

/// 16-bit mono WAV.
pub fn wav(samples: &[f32]) -> Vec<u8> {
    let size = samples.len() as u32 * 2;
    let rate = RATE as u32;
    let mut out = Vec::with_capacity(44 + samples.len() * 2);
    out.extend(b"RIFF");
    out.extend((36 + size).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes()); // PCM
    out.extend(1u16.to_le_bytes()); // channels
    out.extend(rate.to_le_bytes());
    out.extend((rate * 2).to_le_bytes());
    out.extend(2u16.to_le_bytes());
    out.extend(16u16.to_le_bytes());
    out.extend(b"data");
    out.extend(size.to_le_bytes());
    for s in samples {
        out.extend(((s.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16).to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn wav_header_matches_its_data() {
        let wav = super::wav(&[0.0, 1.0, -2.0]);
        assert_eq!(wav.len(), 50);
        assert_eq!(wav[4..8], 42u32.to_le_bytes());
        assert_eq!(wav[40..44], 6u32.to_le_bytes());
        assert_eq!(wav[46..48], i16::MAX.to_le_bytes());
        assert_eq!(wav[48..50], (-i16::MAX).to_le_bytes());
    }
}

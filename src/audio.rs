//! Playback through rodio. The whole project lives as mono f32 @ 24 kHz,
//! so what you hear is exactly what gets exported (rodio resamples to the
//! output device on its own).

use rodio::{OutputStream, OutputStreamHandle, Source};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::Relaxed};
use std::sync::Arc;
use std::time::Duration;

pub const SAMPLE_RATE: u32 = 24_000;

/// State shared between the UI thread and the audio thread.
pub struct Shared {
    pub pos: AtomicUsize,
    pub start: AtomicUsize,
    pub end: AtomicUsize,
    pub playing: AtomicBool,
    pub looping: AtomicBool,
    /// Linear gain stored as f32 bits.
    pub gain: AtomicU32,
}

impl Shared {
    pub fn new() -> Self {
        Self {
            pos: AtomicUsize::new(0),
            start: AtomicUsize::new(0),
            end: AtomicUsize::new(0),
            playing: AtomicBool::new(false),
            looping: AtomicBool::new(true),
            gain: AtomicU32::new(1.0f32.to_bits()),
        }
    }
}

/// Endless source: outputs silence while paused, otherwise reads from the
/// shared play position (which the UI can move at any time).
struct PreviewSource {
    samples: Arc<Vec<f32>>,
    shared: Arc<Shared>,
}

impl Iterator for PreviewSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        let sh = &self.shared;
        if !sh.playing.load(Relaxed) {
            return Some(0.0);
        }
        let mut pos = sh.pos.load(Relaxed);
        let end = sh.end.load(Relaxed).min(self.samples.len());
        if pos >= end {
            let start = sh.start.load(Relaxed);
            if sh.looping.load(Relaxed) && start < end {
                pos = start;
            } else {
                sh.playing.store(false, Relaxed);
                sh.pos.store(end, Relaxed);
                return Some(0.0);
            }
        }
        let gain = f32::from_bits(sh.gain.load(Relaxed));
        let v = (self.samples[pos] * gain).clamp(-1.0, 1.0);
        sh.pos.store(pos + 1, Relaxed);
        Some(v)
    }
}

impl Source for PreviewSource {
    fn current_frame_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> u16 {
        1
    }
    fn sample_rate(&self) -> u32 {
        SAMPLE_RATE
    }
    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

pub struct Player {
    // Must stay alive, otherwise the audio stream stops.
    _stream: OutputStream,
    _handle: OutputStreamHandle,
}

impl Player {
    pub fn new(samples: Arc<Vec<f32>>, shared: Arc<Shared>) -> Result<Self, String> {
        let (stream, handle) = OutputStream::try_default().map_err(|e| e.to_string())?;
        handle
            .play_raw(PreviewSource { samples, shared })
            .map_err(|e| e.to_string())?;
        Ok(Self { _stream: stream, _handle: handle })
    }
}

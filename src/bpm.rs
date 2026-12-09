//! Tempo detection: onset envelope + comb-filter search.
//!
//! 1. Build an onset-strength curve (100 frames per second) from the energy of
//!    the high-passed signal.
//! 2. For every candidate tempo, slide a "comb" of equally spaced beats over the
//!    curve and keep the tempo/phase where the beats land on the strongest onsets.
//!
//! It is a heuristic: the result can be off by a factor of two on some songs,
//! which is what the x2 / /2 buttons in the UI are for.

use crate::audio::SAMPLE_RATE;

pub struct Tempo {
    pub bpm: f64,
    /// Position (in samples) of one beat, always in `0..period`.
    pub offset: f64,
}

const HOP: usize = (SAMPLE_RATE / 100) as usize; // 240 samples = 10 ms
const FPS: f64 = SAMPLE_RATE as f64 / HOP as f64; // 100 frames per second

fn onset_envelope(samples: &[f32]) -> Vec<f32> {
    let mut last = 0.0f32;
    let env: Vec<f32> = samples
        .chunks_exact(HOP)
        .map(|c| {
            let mut e = 0.0f32;
            for &x in c {
                let d = x - last;
                last = x;
                e += d * d;
            }
            (1.0 + 1000.0 * e / HOP as f32).ln()
        })
        .collect();

    let n = env.len();
    let mut onset = vec![0.0f32; n];
    for i in 1..n {
        onset[i] = (env[i] - env[i - 1]).max(0.0);
    }

    // Remove the slowly varying local average so loud passages don't dominate.
    let mut prefix = vec![0.0f64; n + 1];
    for i in 0..n {
        prefix[i + 1] = prefix[i] + onset[i] as f64;
    }
    let mut out = vec![0.0f32; n];
    let mut max = 0.0f32;
    for i in 0..n {
        let a = i.saturating_sub(25);
        let b = (i + 26).min(n);
        let mean = ((prefix[b] - prefix[a]) / (b - a) as f64) as f32;
        out[i] = (onset[i] - mean).max(0.0);
        max = max.max(out[i]);
    }
    if max <= 1e-6 {
        return Vec::new();
    }
    for v in &mut out {
        *v /= max;
    }
    out
}

/// Mean onset strength under a comb with the given period/phase (in frames).
fn comb(onset: &[f32], period: f64, phase: f64) -> f32 {
    let limit = onset.len() as f64 - 1.0;
    let (mut sum, mut count) = (0.0f32, 0u32);
    let mut t = phase;
    while t < limit {
        let i = t as usize;
        let f = (t - i as f64) as f32;
        sum += onset[i] * (1.0 - f) + onset[i + 1] * f;
        count += 1;
        t += period;
    }
    if count == 0 {
        0.0
    } else {
        sum / count as f32
    }
}

fn best_phase(onset: &[f32], period: f64, step: f64) -> (f32, f64) {
    let mut best = (f32::MIN, 0.0);
    let mut ph = 0.0;
    while ph < period {
        let s = comb(onset, period, ph);
        if s > best.0 {
            best = (s, ph);
        }
        ph += step;
    }
    best
}

/// Soft preference for tempos around 120 BPM (helps with octave errors).
fn prior(bpm: f64) -> f32 {
    let o = (bpm / 120.0).log2();
    (-0.5 * o * o).exp() as f32
}

pub fn detect(samples: &[f32]) -> Option<Tempo> {
    let onset = onset_envelope(samples);
    if onset.len() < (FPS * 6.0) as usize {
        return None; // too short to say anything
    }

    // Coarse pass.
    let mut coarse = (f32::MIN, 120.0);
    let mut bpm = 70.0;
    while bpm <= 180.0 {
        let (score, _) = best_phase(&onset, 60.0 * FPS / bpm, 1.0);
        let w = score * prior(bpm);
        if w > coarse.0 {
            coarse = (w, bpm);
        }
        bpm += 0.25;
    }

    // Fine pass: small steps, otherwise the grid drifts over a long song.
    let mut best = (f32::MIN, coarse.1, 0.0);
    let mut b = coarse.1 - 0.5;
    while b <= coarse.1 + 0.5 {
        let (score, phase) = best_phase(&onset, 60.0 * FPS / b, 0.5);
        let w = score * prior(b);
        if w > best.0 {
            best = (w, b, phase);
        }
        b += 0.01;
    }

    let period_samples = 60.0 * SAMPLE_RATE as f64 / best.1;
    let offset = ((best.2 + 0.5) * HOP as f64).rem_euclid(period_samples);
    Some(Tempo {
        bpm: (best.1 * 100.0).round() / 100.0,
        offset,
    })
}

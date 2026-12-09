//! Min/max pyramid so drawing stays fast at any zoom level.

type MinMax = (f32, f32);

pub struct Pyramid {
    /// (block size in samples, min/max per block)
    levels: Vec<(usize, Vec<MinMax>)>,
}

fn merge(a: MinMax, b: MinMax) -> MinMax {
    (a.0.min(b.0), a.1.max(b.1))
}

const EMPTY: MinMax = (f32::MAX, f32::MIN);
const BASE: usize = 32;

impl Pyramid {
    pub fn new(samples: &[f32]) -> Self {
        let first: Vec<MinMax> = samples
            .chunks(BASE)
            .map(|c| c.iter().fold(EMPTY, |a, &v| (a.0.min(v), a.1.max(v))))
            .collect();
        let mut levels = vec![(BASE, first)];
        while levels.last().unwrap().1.len() > 64 {
            let next = {
                let (block, prev) = levels.last().unwrap();
                let v: Vec<MinMax> = prev
                    .chunks(8)
                    .map(|c| c.iter().fold(EMPTY, |a, &b| merge(a, b)))
                    .collect();
                (block * 8, v)
            };
            levels.push(next);
        }
        Self { levels }
    }

    /// Min/max over samples[a..b].
    pub fn range(&self, samples: &[f32], a: usize, b: usize) -> Option<MinMax> {
        let b = b.min(samples.len());
        if a >= b {
            return None;
        }
        let len = b - a;
        if len <= BASE * 2 {
            return Some(
                samples[a..b]
                    .iter()
                    .fold(EMPTY, |m, &v| (m.0.min(v), m.1.max(v))),
            );
        }
        // Largest level whose block is at most half of the range.
        let (block, data) = self
            .levels
            .iter()
            .rev()
            .find(|(blk, _)| *blk * 2 <= len)
            .unwrap_or(&self.levels[0]);
        let i0 = a / block;
        let i1 = ((b + block - 1) / block).min(data.len());
        Some(data[i0..i1].iter().fold(EMPTY, |m, &x| merge(m, x)))
    }
}

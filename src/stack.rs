//! Pixel-wise combination (blending) of aligned frames.

use crate::frame::Frame;
use anyhow::{bail, Result};
use clap::ValueEnum;
use rayon::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};

/// Blending / combination mode.
#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum Mode {
    /// Average: reduces noise
    Mean,
    /// Median: removes moving objects and hot pixels
    Median,
    /// Lighten: brightest pixel (star trails, light painting)
    Max,
    /// Darken: darkest pixel
    Min,
    /// Kappa-sigma clipped mean (rejects outliers such as satellites)
    Sigma,
    /// Mean after dropping the N lowest and N highest values
    Minmax,
    /// Additive sum (brightens, simulates a longer exposure)
    Sum,
    /// Lighten with fading history (comet-like trails)
    Trails,
}

impl Mode {
    pub const ALL: [Mode; 8] = [
        Mode::Mean,
        Mode::Median,
        Mode::Max,
        Mode::Min,
        Mode::Sigma,
        Mode::Minmax,
        Mode::Sum,
        Mode::Trails,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            Mode::Mean => "Mean (average)",
            Mode::Median => "Median",
            Mode::Max => "Lighten (max)",
            Mode::Min => "Darken (min)",
            Mode::Sigma => "Sigma clipping",
            Mode::Minmax => "Min/max rejection",
            Mode::Sum => "Sum (additive)",
            Mode::Trails => "Trails (fading lighten)",
        }
    }
}

#[derive(Clone, Debug)]
pub struct StackParams {
    pub mode: Mode,
    /// Sigma clipping: reject values below mean - kappa_low * sigma.
    pub kappa_low: f32,
    /// Sigma clipping: reject values above mean + kappa_high * sigma.
    pub kappa_high: f32,
    /// Sigma clipping: maximum number of iterations.
    pub iterations: usize,
    /// Min/max rejection: values dropped at each end.
    pub trim: usize,
    /// Trails: history multiplier per frame (1.0 = plain lighten).
    pub decay: f32,
}

impl Default for StackParams {
    fn default() -> Self {
        StackParams {
            mode: Mode::Mean,
            kappa_low: 2.5,
            kappa_high: 2.5,
            iterations: 5,
            trim: 1,
            decay: 0.9,
        }
    }
}

/// Compact storage for an aligned frame: 16-bit with a sentinel for "no data".
pub struct Packed(pub Vec<u16>);

const LO: f32 = -0.1;
const SPAN: f32 = 1.6;
pub const INVALID: u16 = u16::MAX;

pub fn encode(v: f32) -> u16 {
    if !v.is_finite() {
        INVALID
    } else {
        (((v - LO) / SPAN) * 65534.0).round().clamp(0.0, 65534.0) as u16
    }
}

#[inline]
pub fn decode(u: u16) -> f32 {
    u as f32 / 65534.0 * SPAN + LO
}

impl Packed {
    pub fn from_frame(f: &Frame) -> Packed {
        Packed(f.data.par_iter().map(|&v| encode(v)).collect())
    }
}

fn mean(v: &[f32]) -> f32 {
    v.iter().sum::<f32>() / v.len() as f32
}

fn reduce(p: &StackParams, v: &mut Vec<f32>) -> f32 {
    let n = v.len();
    if n == 0 {
        return 0.0;
    }
    match p.mode {
        Mode::Mean => mean(v),
        Mode::Sum => v.iter().sum(),
        Mode::Max => v.iter().cloned().fold(f32::MIN, f32::max),
        Mode::Min => v.iter().cloned().fold(f32::MAX, f32::min),
        Mode::Trails => {
            let mut acc = v[0];
            for &x in &v[1..] {
                acc = (acc * p.decay).max(x);
            }
            acc
        }
        Mode::Median => {
            let mid = n / 2;
            v.select_nth_unstable_by(mid, |a, b| a.partial_cmp(b).unwrap());
            let hi = v[mid];
            if n % 2 == 1 {
                hi
            } else {
                let lo = v[..mid].iter().cloned().fold(f32::MIN, f32::max);
                (lo + hi) / 2.0
            }
        }
        Mode::Minmax => {
            v.sort_unstable_by(|a, b| a.partial_cmp(b).unwrap());
            let t = p.trim.min((n - 1) / 2);
            mean(&v[t..n - t])
        }
        Mode::Sigma => {
            let mut s: &mut [f32] = &mut v[..];
            for _ in 0..p.iterations.max(1) {
                let m = mean(s);
                let var = s.iter().map(|x| (x - m) * (x - m)).sum::<f32>() / s.len() as f32;
                let sd = var.sqrt();
                if sd <= 1e-9 {
                    break;
                }
                let lo = m - p.kappa_low * sd;
                let hi = m + p.kappa_high * sd;
                let mut keep = 0;
                for j in 0..s.len() {
                    if s[j] >= lo && s[j] <= hi {
                        s.swap(keep, j);
                        keep += 1;
                    }
                }
                if keep == s.len() || keep == 0 {
                    break;
                }
                s = &mut s[..keep];
            }
            mean(s)
        }
    }
}

/// Combine all frames into one. Frames must have `w*h*3` samples.
pub fn stack(
    frames: &[Packed],
    w: usize,
    h: usize,
    p: &StackParams,
    cancel: &AtomicBool,
) -> Result<Frame> {
    if frames.is_empty() {
        bail!("tidak ada frame untuk ditumpuk");
    }
    let len = w * h * 3;
    if frames.iter().any(|f| f.0.len() != len) {
        bail!("ukuran frame tidak konsisten");
    }
    let n = frames.len();
    let mut out = Frame::new(w, h);
    out.data.par_iter_mut().enumerate().for_each_init(
        || Vec::with_capacity(n),
        |scratch, (i, o)| {
            if i % 65536 == 0 && cancel.load(Ordering::Relaxed) {
                return;
            }
            scratch.clear();
            for f in frames {
                let u = f.0[i];
                if u != INVALID {
                    scratch.push(decode(u));
                }
            }
            *o = reduce(p, scratch);
        },
    );
    if cancel.load(Ordering::Relaxed) {
        bail!("dibatalkan");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(mode: Mode) -> StackParams {
        StackParams { mode, ..Default::default() }
    }

    #[test]
    fn reductions() {
        let base = vec![0.1, 0.2, 0.3, 0.4, 0.9];
        let mut v = base.clone();
        assert!((reduce(&params(Mode::Mean), &mut v) - 0.38).abs() < 1e-5);
        let mut v = base.clone();
        assert!((reduce(&params(Mode::Median), &mut v) - 0.3).abs() < 1e-5);
        let mut v = base.clone();
        assert!((reduce(&params(Mode::Max), &mut v) - 0.9).abs() < 1e-5);
        let mut v = base.clone();
        assert!((reduce(&params(Mode::Min), &mut v) - 0.1).abs() < 1e-5);
        let mut v = base.clone();
        assert!((reduce(&params(Mode::Sum), &mut v) - 1.9).abs() < 1e-5);
        let mut v = base.clone();
        // trim 1 each side -> mean(0.2,0.3,0.4) = 0.3
        assert!((reduce(&params(Mode::Minmax), &mut v) - 0.3).abs() < 1e-5);
    }

    #[test]
    fn sigma_rejects_outlier() {
        let mut v = vec![0.5; 20];
        v.push(5.0);
        let mut p = params(Mode::Sigma);
        p.kappa_high = 2.0;
        let r = reduce(&p, &mut v);
        assert!((r - 0.5).abs() < 1e-4, "got {r}");
    }

    #[test]
    fn trails_decay() {
        let mut v = vec![1.0, 0.0, 0.0];
        let mut p = params(Mode::Trails);
        p.decay = 0.5;
        assert!((reduce(&p, &mut v) - 0.25).abs() < 1e-6);
    }

    #[test]
    fn pack_roundtrip() {
        for &x in &[-0.05f32, 0.0, 0.5, 1.0, 1.4] {
            let d = decode(encode(x));
            assert!((d - x).abs() < 1e-4);
        }
        assert_eq!(encode(f32::NAN), INVALID);
    }
}

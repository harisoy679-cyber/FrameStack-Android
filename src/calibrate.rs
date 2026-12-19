//! Dark / flat / bias calibration.

use crate::frame::Frame;
use anyhow::{bail, Result};
use rayon::prelude::*;

/// Master calibration frames.
#[derive(Default, Clone)]
pub struct Calibration {
    /// Master dark (already includes bias). Subtracted from lights.
    pub dark: Option<Frame>,
    /// Master bias, subtracted from lights only when no dark is available.
    pub bias: Option<Frame>,
    /// Master flat, normalised so its per-channel mean is 1. Lights are divided by it.
    pub flat: Option<Frame>,
}

/// Per-pixel median of a set of equally sized frames.
pub fn median_combine(frames: &[Frame]) -> Result<Frame> {
    if frames.is_empty() {
        bail!("tidak ada frame untuk digabung");
    }
    let (w, h) = frames[0].dims();
    if frames.iter().any(|f| f.dims() != (w, h)) {
        bail!("frame kalibrasi memiliki ukuran berbeda");
    }
    let n = frames.len();
    let mut out = Frame::new(w, h);
    out.data.par_iter_mut().enumerate().for_each_init(
        || Vec::with_capacity(n),
        |scratch, (i, o)| {
            scratch.clear();
            scratch.extend(frames.iter().map(|f| f.data[i]));
            let mid = n / 2;
            scratch.select_nth_unstable_by(mid, |a, b| a.partial_cmp(b).unwrap());
            *o = if n % 2 == 1 {
                scratch[mid]
            } else {
                let lo = scratch[..mid].iter().cloned().fold(f32::MIN, f32::max);
                (lo + scratch[mid]) / 2.0
            };
        },
    );
    Ok(out)
}

impl Calibration {
    pub fn is_empty(&self) -> bool {
        self.dark.is_none() && self.bias.is_none() && self.flat.is_none()
    }

    /// Build masters from loaded frames.
    pub fn build(darks: &[Frame], flats: &[Frame], biases: &[Frame]) -> Result<Calibration> {
        let dark = if darks.is_empty() { None } else { Some(median_combine(darks)?) };
        let bias = if biases.is_empty() { None } else { Some(median_combine(biases)?) };
        let flat = if flats.is_empty() {
            None
        } else {
            let mut m = median_combine(flats)?;
            if let Some(b) = &bias {
                if b.dims() != m.dims() {
                    bail!("ukuran bias dan flat berbeda");
                }
                m.data.par_iter_mut().zip(b.data.par_iter()).for_each(|(v, b)| *v -= *b);
            }
            // Normalise each channel by its mean.
            let mut mean = [0f64; 3];
            for px in m.data.chunks(3) {
                for c in 0..3 {
                    mean[c] += px[c] as f64;
                }
            }
            let npx = (m.w * m.h) as f64;
            let mean = [(mean[0] / npx) as f32, (mean[1] / npx) as f32, (mean[2] / npx) as f32];
            if mean.iter().any(|&v| v <= 1e-6) {
                bail!("flat frame terlalu gelap");
            }
            m.data.par_chunks_mut(3).for_each(|px| {
                for c in 0..3 {
                    px[c] = (px[c] / mean[c]).max(0.05);
                }
            });
            Some(m)
        };
        Ok(Calibration { dark, bias, flat })
    }

    pub fn check_size(&self, w: usize, h: usize) -> Result<()> {
        for (name, f) in [("dark", &self.dark), ("bias", &self.bias), ("flat", &self.flat)] {
            if let Some(f) = f {
                if f.dims() != (w, h) {
                    bail!(
                        "ukuran {} ({}x{}) berbeda dari light frame ({}x{})",
                        name, f.w, f.h, w, h
                    );
                }
            }
        }
        Ok(())
    }

    /// Calibrate a light frame in place: (light - dark) / flat.
    pub fn apply(&self, light: &mut Frame) {
        let sub = self.dark.as_ref().or(self.bias.as_ref());
        if let Some(s) = sub {
            light.data.par_iter_mut().zip(s.data.par_iter()).for_each(|(v, s)| *v -= *s);
        }
        if let Some(f) = &self.flat {
            light.data.par_iter_mut().zip(f.data.par_iter()).for_each(|(v, f)| *v /= *f);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat_frame(w: usize, h: usize, v: f32) -> Frame {
        Frame { w, h, data: vec![v; w * h * 3] }
    }

    #[test]
    fn median_of_three() {
        let m = median_combine(&[flat_frame(2, 2, 0.1), flat_frame(2, 2, 0.5), flat_frame(2, 2, 0.2)]).unwrap();
        assert!((m.data[0] - 0.2).abs() < 1e-6);
    }

    #[test]
    fn dark_and_flat_applied() {
        let dark = flat_frame(2, 1, 0.1);
        let mut flat = flat_frame(2, 1, 1.0);
        flat.data[0..3].copy_from_slice(&[0.5, 0.5, 0.5]); // vignetted pixel
        flat.data[3..6].copy_from_slice(&[1.5, 1.5, 1.5]);
        let cal = Calibration::build(&[dark], &[flat], &[]).unwrap();
        // Light of uniform scene seen through the same vignetting plus dark current.
        let mut light = Frame { w: 2, h: 1, data: vec![0.1 + 0.25, 0.1 + 0.25, 0.1 + 0.25, 0.1 + 0.75, 0.1 + 0.75, 0.1 + 0.75] };
        cal.apply(&mut light);
        assert!((light.data[0] - light.data[3]).abs() < 1e-5, "{:?}", light.data);
    }
}

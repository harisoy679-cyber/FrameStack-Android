//! Output tone mapping: optional automatic stretch and gamma.

use crate::frame::Frame;
use rayon::prelude::*;

#[derive(Clone, Debug)]
pub struct OutputParams {
    /// Auto-stretch: map the 0.5%..99.95% percentile range to 0..1.
    pub stretch: bool,
    /// Gamma applied after stretching. `None` = 2.2 for RAW input (linear data), 1.0 otherwise.
    pub gamma: Option<f32>,
    /// 8 or 16 (16 only applies to PNG/TIFF).
    pub bits: u8,
}

impl Default for OutputParams {
    fn default() -> Self {
        OutputParams { stretch: false, gamma: None, bits: 8 }
    }
}

fn percentile_range(data: &[f32], lo_p: f32, hi_p: f32) -> (f32, f32) {
    let stride = (data.len() / 500_000).max(1);
    let mut s: Vec<f32> = data.iter().step_by(stride).cloned().filter(|v| v.is_finite()).collect();
    if s.is_empty() {
        return (0.0, 1.0);
    }
    s.sort_unstable_by(|a, b| a.partial_cmp(b).unwrap());
    let at = |p: f32| s[(((s.len() - 1) as f32) * p / 100.0).round() as usize];
    (at(lo_p), at(hi_p))
}

/// Convert a stacked frame to display-ready 0..1 values.
pub fn to_display(frame: &Frame, p: &OutputParams, any_raw: bool) -> Frame {
    // Astrophotography stacks are usually linear and occupy only a tiny
    // fraction of the 0..1 display range. Use a robust percentile stretch,
    // then fall back to finite data extrema if the percentile range collapses.
    let (lo, hi) = if p.stretch {
        let (mut lo, mut hi) = percentile_range(&frame.data, 0.5, 99.95);
        if hi - lo <= 1e-6 {
            let mut finite = frame.data.iter().copied().filter(|v| v.is_finite());
            if let Some(first) = finite.next() {
                lo = finite.clone().fold(first, f32::min);
                hi = finite.fold(first, f32::max);
            }
        }
        if hi - lo > 1e-9 { (lo, hi) } else { (0.0, 1.0) }
    } else {
        (0.0, 1.0)
    };
    let gamma = p.gamma.unwrap_or(if any_raw { 2.2 } else { 1.0 }).max(0.05);
    let inv = 1.0 / gamma;
    let scale = 1.0 / (hi - lo);
    let data = frame
        .data
        .par_iter()
        .map(|&v| {
            let x = if v.is_finite() { ((v - lo) * scale).clamp(0.0, 1.0) } else { 0.0 };
            if (inv - 1.0).abs() < 1e-6 {
                x
            } else {
                x.powf(inv)
            }
        })
        .collect();
    Frame { w: frame.w, h: frame.h, data }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stretch_fills_range() {
        let data: Vec<f32> = (0..3000).map(|i| 0.2 + 0.1 * (i as f32 / 3000.0)).collect();
        let f = Frame { w: 1000, h: 1, data };
        let out = to_display(&f, &OutputParams { stretch: true, gamma: Some(1.0), bits: 8 }, false);
        let max = out.data.iter().cloned().fold(0.0, f32::max);
        let min = out.data.iter().cloned().fold(1.0, f32::min);
        assert!(max > 0.99 && min < 0.01);
    }

    #[test]
    fn raw_defaults_to_gamma() {
        let f = Frame { w: 1, h: 1, data: vec![0.25, 0.25, 0.25] };
        let out = to_display(&f, &OutputParams::default(), true);
        assert!(out.data[0] > 0.45 && out.data[0] < 0.6);
        let out = to_display(&f, &OutputParams::default(), false);
        assert!((out.data[0] - 0.25).abs() < 1e-6);
    }
}

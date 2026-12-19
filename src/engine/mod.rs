//! 16-bit image stacking primitives and calibration pipeline.
//! Inputs must be linearised and registered by the caller before stacking.

use rayon::prelude::*;
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StackMode { Mean, Median, Maximum, Minimum, SigmaClipping }

#[derive(Clone, Debug)]
pub struct Frame16 {
    pub width: u32,
    pub height: u32,
    /// Interleaved RGB samples, 16 bits per channel.
    pub samples: Vec<u16>,
}

impl Frame16 {
    pub fn new(width: u32, height: u32, samples: Vec<u16>) -> Result<Self, EngineError> {
        let expected = (width as usize).checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(3)).ok_or(EngineError::InvalidDimensions)?;
        if width == 0 || height == 0 { return Err(EngineError::InvalidDimensions); }
        if samples.len() != expected { return Err(EngineError::InvalidBuffer { expected, actual: samples.len() }); }
        Ok(Self { width, height, samples })
    }
    pub fn validate_like(&self, other: &Self) -> Result<(), EngineError> {
        if self.width != other.width || self.height != other.height { return Err(EngineError::DimensionMismatch); }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EngineError {
    InvalidDimensions, InvalidBuffer { expected: usize, actual: usize },
    TooFewFrames, DimensionMismatch, InvalidCalibration,
}
impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDimensions => write!(f, "resolusi gambar tidak valid atau overflow"),
            Self::InvalidBuffer { expected, actual } => write!(f, "buffer tidak valid: perlu {expected} sampel, tersedia {actual}"),
            Self::TooFewFrames => write!(f, "stacking memerlukan minimal dua frame"),
            Self::DimensionMismatch => write!(f, "semua frame harus memiliki dimensi yang sama"),
            Self::InvalidCalibration => write!(f, "frame kalibrasi tidak cocok atau tidak valid"),
        }
    }
}
impl std::error::Error for EngineError {}

/// Combine registered, linear 16-bit frames without reducing them to 8-bit.
pub fn stack_16(frames: &[Frame16], mode: StackMode, sigma: f32) -> Result<Frame16, EngineError> {
    let first = frames.first().ok_or(EngineError::TooFewFrames)?;
    if frames.len() < 2 { return Err(EngineError::TooFewFrames); }
    for frame in frames { first.validate_like(frame)?; }
    let mut output = vec![0u16; first.samples.len()];
    output.par_iter_mut().enumerate().for_each_init(
        || vec![0.0f32; frames.len()],
        |scratch, (index, destination)| {
            for (frame_index, frame) in frames.iter().enumerate() { scratch[frame_index] = frame.samples[index] as f32; }
            *destination = reduce(scratch, mode, sigma).round().clamp(0.0, u16::MAX as f32) as u16;
        },
    );
    Frame16::new(first.width, first.height, output)
}

/// Apply bias, dark and flat masters to a linear light frame.
/// Formula: (light - dark + bias) / (flat - bias), normalised to flat's mean.
pub fn calibrate(light: &Frame16, bias: Option<&Frame16>, dark: Option<&Frame16>, flat: Option<&Frame16>) -> Result<Frame16, EngineError> {
    for master in [bias, dark, flat].into_iter().flatten() { light.validate_like(master)?; }
    if flat.is_some_and(|f| f.samples.iter().any(|v| *v == 0)) { return Err(EngineError::InvalidCalibration); }
    let flat_level = flat.map(|f| f.samples.iter().map(|v| *v as f64).sum::<f64>() / f.samples.len() as f64).unwrap_or(1.0);
    let mut out = vec![0u16; light.samples.len()];
    out.par_iter_mut().enumerate().for_each(|(i, dst)| {
        let b = bias.map_or(0.0, |f| f.samples[i] as f64);
        let d = dark.map_or(0.0, |f| f.samples[i] as f64 - b);
        let signal = (light.samples[i] as f64 - d).max(0.0);
        let corrected = if let Some(f) = flat {
            let response = (f.samples[i] as f64 - b).max(1.0);
            signal * flat_level / response
        } else { signal };
        *dst = corrected.round().clamp(0.0, u16::MAX as f64) as u16;
    });
    Frame16::new(light.width, light.height, out)
}

/// Replace isolated hot pixels using the median of the surrounding 3x3 samples.
pub fn correct_hot_pixels(frame: &Frame16, threshold: u16) -> Result<Frame16, EngineError> {
    let (w, h) = (frame.width as usize, frame.height as usize);
    if w < 3 || h < 3 { return Ok(frame.clone()); }
    let mut out = frame.samples.clone();
    out.par_chunks_mut(w * 3).enumerate().for_each(|(y, row)| {
        if y == 0 || y + 1 == h { return; }
        for x in 1..w - 1 {
            for c in 0..3 {
                let mut neighbours = [0u16; 8];
                let mut n = 0;
                for dy in -1isize..=1 { for dx in -1isize..=1 {
                    if dx == 0 && dy == 0 { continue; }
                    let p = ((y as isize + dy) as usize * w + (x as isize + dx) as usize) * 3 + c;
                    neighbours[n] = frame.samples[p]; n += 1;
                }}
                neighbours.sort_unstable();
                let median = ((neighbours[3] as u32 + neighbours[4] as u32) / 2) as u16;
                let center = frame.samples[(y * w + x) * 3 + c];
                if center > median.saturating_add(threshold) { row[x * 3 + c] = median; }
            }
        }
    });
    Frame16::new(frame.width, frame.height, out)
}

fn reduce(values: &mut [f32], mode: StackMode, sigma: f32) -> f32 {
    match mode {
        StackMode::Mean => mean(values),
        StackMode::Maximum => values.iter().copied().fold(0.0, f32::max),
        StackMode::Minimum => values.iter().copied().fold(u16::MAX as f32, f32::min),
        StackMode::Median => {
            values.sort_unstable_by(f32::total_cmp);
            let middle = values.len() / 2;
            if values.len() % 2 == 0 { (values[middle - 1] + values[middle]) * 0.5 } else { values[middle] }
        }
        StackMode::SigmaClipping => {
            if !sigma.is_finite() || sigma <= 0.0 { return mean(values); }
            let mut retained = values.to_vec();
            for _ in 0..5 {
                if retained.len() < 2 { break; }
                let average = mean(&retained);
                let mut deviations: Vec<f32> = retained.iter().map(|v| (v - average).abs()).collect();
                deviations.sort_unstable_by(f32::total_cmp);
                let limit = sigma * (deviations[deviations.len() / 2] * 1.4826).max(f32::EPSILON);
                let next: Vec<f32> = retained.iter().copied().filter(|v| (*v - average).abs() <= limit).collect();
                if next.len() < 2 || next.len() == retained.len() { break; }
                retained = next;
            }
            mean(&retained)
        }
    }
}
fn mean(values: &[f32]) -> f32 { values.iter().sum::<f32>() / values.len() as f32 }

#[cfg(test)]
mod tests {
    use super::*;
    fn frame(value: u16) -> Frame16 { Frame16::new(1, 1, vec![value; 3]).unwrap() }
    #[test] fn mean_preserves_16_bit_range() {
        let result = stack_16(&[frame(40_000), frame(50_000)], StackMode::Mean, 2.0).unwrap();
        assert_eq!(result.samples, vec![45_000; 3]);
    }
    #[test] fn median_rejects_single_bright_outlier() {
        let result = stack_16(&[frame(100), frame(110), frame(120), frame(60_000)], StackMode::Median, 2.0).unwrap();
        assert_eq!(result.samples, vec![115; 3]);
    }
    #[test] fn mismatched_dimensions_are_rejected() {
        let other = Frame16::new(2, 1, vec![0; 6]).unwrap();
        assert_eq!(stack_16(&[frame(1), other], StackMode::Mean, 2.0).unwrap_err(), EngineError::DimensionMismatch);
    }
    #[test] fn calibration_keeps_16_bit_data() {
        let corrected = calibrate(&frame(30_000), Some(&frame(1_000)), Some(&frame(3_000)), None).unwrap();
        assert_eq!(corrected.samples, vec![28_000; 3]);
    }
}

//! High-bit-depth stacking primitives for the FrameStack rewrite.
//!
//! This module deliberately keeps samples at 16 bits. RAW decoding, linearisation,
//! registration and calibration are separate pipeline stages and must feed this type.

use rayon::prelude::*;
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StackMode {
    Mean,
    Median,
    Maximum,
    Minimum,
    SigmaClipping,
}

#[derive(Clone, Debug)]
pub struct Frame16 {
    pub width: u32,
    pub height: u32,
    /// Interleaved RGB samples, 16 bits per channel.
    pub samples: Vec<u16>,
}

impl Frame16 {
    pub fn new(width: u32, height: u32, samples: Vec<u16>) -> Result<Self, EngineError> {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(3))
            .ok_or(EngineError::InvalidDimensions)?;
        if width == 0 || height == 0 || samples.len() != expected {
            return Err(EngineError::InvalidBuffer {
                expected,
                actual: samples.len(),
            });
        }
        Ok(Self { width, height, samples })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EngineError {
    InvalidDimensions,
    InvalidBuffer { expected: usize, actual: usize },
    TooFewFrames,
    DimensionMismatch,
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDimensions => write!(f, "resolusi gambar tidak valid atau overflow"),
            Self::InvalidBuffer { expected, actual } => {
                write!(f, "buffer tidak valid: perlu {expected} sampel, tersedia {actual}")
            }
            Self::TooFewFrames => write!(f, "stacking memerlukan minimal dua frame"),
            Self::DimensionMismatch => write!(f, "semua frame harus memiliki dimensi yang sama"),
        }
    }
}

impl std::error::Error for EngineError {}

/// Stack frames without reducing source samples to 8-bit.
/// The caller is responsible for registering frames before invoking this function.
pub fn stack_16(frames: &[Frame16], mode: StackMode, sigma: f32) -> Result<Frame16, EngineError> {
    let first = frames.first().ok_or(EngineError::TooFewFrames)?;
    if frames.len() < 2 {
        return Err(EngineError::TooFewFrames);
    }
    if frames.iter().any(|frame| {
        frame.width != first.width
            || frame.height != first.height
            || frame.samples.len() != first.samples.len()
    }) {
        return Err(EngineError::DimensionMismatch);
    }

    let mut output = vec![0u16; first.samples.len()];
    output.par_iter_mut().enumerate().for_each_init(
        || vec![0.0f32; frames.len()],
        |scratch, (index, destination)| {
            for (frame_index, frame) in frames.iter().enumerate() {
                scratch[frame_index] = frame.samples[index] as f32;
            }
            *destination = reduce(&mut scratch[..], mode, sigma)
                .round()
                .clamp(0.0, u16::MAX as f32) as u16;
        },
    );

    Frame16::new(first.width, first.height, output)
}

fn reduce(values: &mut [f32], mode: StackMode, sigma: f32) -> f32 {
    match mode {
        StackMode::Mean => mean(values),
        StackMode::Maximum => values.iter().copied().fold(0.0, f32::max),
        StackMode::Minimum => values.iter().copied().fold(u16::MAX as f32, f32::min),
        StackMode::Median => {
            values.sort_unstable_by(f32::total_cmp);
            let middle = values.len() / 2;
            if values.len() % 2 == 0 {
                (values[middle - 1] + values[middle]) * 0.5
            } else {
                values[middle]
            }
        }
        StackMode::SigmaClipping => {
            if !sigma.is_finite() || sigma <= 0.0 {
                return mean(values);
            }
            let mut retained = values.to_vec();
            for _ in 0..5 {
                if retained.len() < 2 {
                    break;
                }
                let average = mean(&retained);
                let variance = retained
                    .iter()
                    .map(|sample| (sample - average).powi(2))
                    .sum::<f32>()
                    / retained.len() as f32;
                let limit = sigma * variance.sqrt();
                if limit <= f32::EPSILON {
                    break;
                }
                let next: Vec<f32> = retained
                    .iter()
                    .copied()
                    .filter(|sample| (*sample - average).abs() <= limit)
                    .collect();
                if next.is_empty() || next.len() == retained.len() {
                    break;
                }
                retained = next;
            }
            mean(&retained)
        }
    }
}

fn mean(values: &[f32]) -> f32 {
    values.iter().sum::<f32>() / values.len() as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(value: u16) -> Frame16 {
        Frame16::new(1, 1, vec![value; 3]).unwrap()
    }

    #[test]
    fn mean_preserves_16_bit_range() {
        let result = stack_16(&[frame(40_000), frame(50_000)], StackMode::Mean, 2.0).unwrap();
        assert_eq!(result.samples, vec![45_000; 3]);
    }

    #[test]
    fn median_rejects_single_bright_outlier() {
        let result = stack_16(
            &[frame(100), frame(110), frame(120), frame(60_000)],
            StackMode::Median,
            2.0,
        )
        .unwrap();
        assert_eq!(result.samples, vec![115; 3]);
    }

    #[test]
    fn mismatched_dimensions_are_rejected() {
        let other = Frame16::new(2, 1, vec![0; 6]).unwrap();
        assert_eq!(
            stack_16(&[frame(1), other], StackMode::Mean, 2.0).unwrap_err(),
            EngineError::DimensionMismatch
        );
    }
}

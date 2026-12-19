//! Core 16-bit stacking primitives. Kept independent from the Android UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StackMethod { Mean, Median, Maximum, Minimum, SigmaClip }

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame16 { pub width: u32, pub height: u32, pub channels: u8, pub pixels: Vec<u16> }

impl Frame16 {
    pub fn validate(&self) -> Result<(), &'static str> {
        let expected = (self.width as usize).checked_mul(self.height as usize)
            .and_then(|v| v.checked_mul(self.channels as usize)).ok_or("image dimensions overflow")?;
        if self.width == 0 || self.height == 0 || !matches!(self.channels, 1 | 3) { return Err("invalid dimensions or channel count"); }
        if self.pixels.len() != expected { return Err("pixel buffer length mismatch"); }
        Ok(())
    }
}

/// Stack matching 16-bit frames without reducing their precision to 8-bit.
pub fn stack_u16(frames: &[Frame16], method: StackMethod, sigma: f32) -> Result<Frame16, &'static str> {
    let first = frames.first().ok_or("no frames")?;
    first.validate()?;
    if frames.len() < 2 { return Err("at least two frames are required"); }
    for f in frames.iter().skip(1) {
        f.validate()?;
        if (f.width, f.height, f.channels) != (first.width, first.height, first.channels) { return Err("frame dimensions do not match"); }
    }
    let mut out = Vec::with_capacity(first.pixels.len());
    let mut values = Vec::with_capacity(frames.len());
    for i in 0..first.pixels.len() {
        values.clear();
        values.extend(frames.iter().map(|f| f.pixels[i] as f32));
        let v = match method {
            StackMethod::Mean => values.iter().sum::<f32>() / values.len() as f32,
            StackMethod::Maximum => values.iter().copied().fold(f32::NEG_INFINITY, f32::max),
            StackMethod::Minimum => values.iter().copied().fold(f32::INFINITY, f32::min),
            StackMethod::Median => { values.sort_unstable_by(f32::total_cmp); let n=values.len(); if n%2==0 {(values[n/2-1]+values[n/2])*0.5} else {values[n/2]} },
            StackMethod::SigmaClip => {
                let mut kept = values.clone();
                for _ in 0..5 {
                    if kept.len() < 2 { break; }
                    let mean=kept.iter().sum::<f32>()/kept.len() as f32;
                    let var=kept.iter().map(|x|(x-mean).powi(2)).sum::<f32>()/kept.len() as f32;
                    let limit=sigma.max(0.1)*var.sqrt();
                    if limit <= f32::EPSILON { break; }
                    let next: Vec<f32>=kept.iter().copied().filter(|x|(*x-mean).abs()<=limit).collect();
                    if next.is_empty() || next.len()==kept.len(){break;} kept=next;
                }
                if kept.is_empty(){values.iter().sum::<f32>()/values.len() as f32}else{kept.iter().sum::<f32>()/kept.len() as f32}
            }
        };
        out.push(v.round().clamp(0.0, 65535.0) as u16);
    }
    Ok(Frame16 { width:first.width, height:first.height, channels:first.channels, pixels:out })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn f(v: Vec<u16>) -> Frame16 { Frame16 { width:2,height:1,channels:1,pixels:v } }
    #[test] fn mean_preserves_16bit_range(){let r=stack_u16(&[f(vec![60000,1000]),f(vec![62000,3000])],StackMethod::Mean,2.0).unwrap();assert_eq!(r.pixels,vec![61000,2000]);}
    #[test] fn median_rejects_single_outlier(){let r=stack_u16(&[f(vec![100,100]),f(vec![110,110]),f(vec![60000,120])],StackMethod::Median,2.0).unwrap();assert_eq!(r.pixels,vec![110,110]);}
    #[test] fn mismatched_dimensions_fail(){let mut b=f(vec![1,2]);b.width=1;assert!(stack_u16(&[f(vec![1,2]),b],StackMethod::Mean,2.0).is_err());}
}

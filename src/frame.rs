//! Floating-point RGB frame used throughout the pipeline.

use rayon::prelude::*;

/// RGB image, interleaved, linear-ish values (nominally 0..1).
#[derive(Clone, Debug)]
pub struct Frame {
    pub w: usize,
    pub h: usize,
    pub data: Vec<f32>,
}

impl Frame {
    pub fn new(w: usize, h: usize) -> Self {
        Frame { w, h, data: vec![0.0; w * h * 3] }
    }

    pub fn dims(&self) -> (usize, usize) {
        (self.w, self.h)
    }

    /// Rec.601 luma plane.
    pub fn luma(&self) -> Vec<f32> {
        self.data
            .par_chunks(3)
            .map(|p| 0.299 * p[0] + 0.587 * p[1] + 0.114 * p[2])
            .collect()
    }

    /// Box-filter downscale by an integer factor.
    pub fn downscale(&self, f: usize) -> Frame {
        if f <= 1 {
            return self.clone();
        }
        let nw = (self.w / f).max(1);
        let nh = (self.h / f).max(1);
        let mut out = Frame::new(nw, nh);
        let (w, h) = (self.w, self.h);
        out.data
            .par_chunks_mut(nw * 3)
            .enumerate()
            .for_each(|(oy, row)| {
                for ox in 0..nw {
                    let mut acc = [0f32; 3];
                    let mut n = 0f32;
                    for dy in 0..f {
                        let y = oy * f + dy;
                        if y >= h {
                            break;
                        }
                        for dx in 0..f {
                            let x = ox * f + dx;
                            if x >= w {
                                break;
                            }
                            let i = (y * w + x) * 3;
                            acc[0] += self.data[i];
                            acc[1] += self.data[i + 1];
                            acc[2] += self.data[i + 2];
                            n += 1.0;
                        }
                    }
                    for c in 0..3 {
                        row[ox * 3 + c] = acc[c] / n;
                    }
                }
            });
        out
    }

    /// Bilinear resize to an arbitrary size.
    pub fn resize(&self, nw: usize, nh: usize) -> Frame {
        if (nw, nh) == (self.w, self.h) {
            return self.clone();
        }
        let mut out = Frame::new(nw, nh);
        let sx = self.w as f32 / nw as f32;
        let sy = self.h as f32 / nh as f32;
        let (w, h) = (self.w, self.h);
        out.data
            .par_chunks_mut(nw * 3)
            .enumerate()
            .for_each(|(oy, row)| {
                let y = ((oy as f32 + 0.5) * sy - 0.5).clamp(0.0, (h - 1) as f32);
                let y0 = y.floor() as usize;
                let y1 = (y0 + 1).min(h - 1);
                let fy = y - y0 as f32;
                for ox in 0..nw {
                    let x = ((ox as f32 + 0.5) * sx - 0.5).clamp(0.0, (w - 1) as f32);
                    let x0 = x.floor() as usize;
                    let x1 = (x0 + 1).min(w - 1);
                    let fx = x - x0 as f32;
                    for c in 0..3 {
                        let p = |xx: usize, yy: usize| self.data[(yy * w + xx) * 3 + c];
                        let top = p(x0, y0) * (1.0 - fx) + p(x1, y0) * fx;
                        let bot = p(x0, y1) * (1.0 - fx) + p(x1, y1) * fx;
                        row[ox * 3 + c] = top * (1.0 - fy) + bot * fy;
                    }
                }
            });
        out
    }
}

/// Downscale a single-channel plane by an integer factor (box filter).
pub fn downscale_plane(src: &[f32], w: usize, h: usize, f: usize) -> (Vec<f32>, usize, usize) {
    if f <= 1 {
        return (src.to_vec(), w, h);
    }
    let nw = (w / f).max(1);
    let nh = (h / f).max(1);
    let mut out = vec![0f32; nw * nh];
    out.par_chunks_mut(nw).enumerate().for_each(|(oy, row)| {
        for (ox, o) in row.iter_mut().enumerate() {
            let mut acc = 0f32;
            let mut n = 0f32;
            for dy in 0..f {
                let y = oy * f + dy;
                if y >= h {
                    break;
                }
                for dx in 0..f {
                    let x = ox * f + dx;
                    if x >= w {
                        break;
                    }
                    acc += src[y * w + x];
                    n += 1.0;
                }
            }
            *o = acc / n;
        }
    });
    (out, nw, nh)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downscale_averages() {
        let mut f = Frame::new(4, 4);
        for (i, v) in f.data.iter_mut().enumerate() {
            *v = (i / 3) as f32; // pixel index
        }
        let d = f.downscale(2);
        assert_eq!((d.w, d.h), (2, 2));
        // top-left block: pixels 0,1,4,5 -> mean 2.5
        assert!((d.data[0] - 2.5).abs() < 1e-5);
    }

    #[test]
    fn resize_identity_and_size() {
        let f = Frame::new(10, 6);
        let r = f.resize(5, 3);
        assert_eq!((r.w, r.h), (5, 3));
    }
}

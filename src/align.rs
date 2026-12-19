//! Automatic alignment: translation (phase correlation) and optional rotation.
//!
//! A [`Transform`] describes how to sample the *target* frame so that it lines up with the
//! reference: for every output pixel `p`, the source position is `q = R(theta) * (p + d - c) + c`
//! where `c` is the image centre.

use crate::frame::{downscale_plane, Frame};
use clap::ValueEnum;
use rayon::prelude::*;
use rustfft::{num_complex::Complex, Fft, FftPlanner};
use std::sync::Arc;

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum AlignMode {
    /// No alignment (tripod shots)
    None,
    /// Shift only
    Translate,
    /// Shift + small rotation (e.g. field rotation in astrophotography)
    Rotate,
}

impl AlignMode {
    pub const ALL: [AlignMode; 3] = [AlignMode::None, AlignMode::Translate, AlignMode::Rotate];
    pub fn label(&self) -> &'static str {
        match self {
            AlignMode::None => "None",
            AlignMode::Translate => "Translation",
            AlignMode::Rotate => "Translation + rotation",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Transform {
    /// Rotation in radians.
    pub theta: f32,
    pub dx: f32,
    pub dy: f32,
}

impl Transform {
    pub const IDENTITY: Transform = Transform { theta: 0.0, dx: 0.0, dy: 0.0 };
}

#[inline]
fn source_pos(t: &Transform, cx: f32, cy: f32, x: f32, y: f32) -> (f32, f32) {
    let (s, c) = t.theta.sin_cos();
    let px = x + t.dx - cx;
    let py = y + t.dy - cy;
    (c * px - s * py + cx, s * px + c * py + cy)
}

/// Warp a rectangular window `[x0, x0+ow) x [y0, y0+oh)` of the output (reference) space.
/// `src` has `ch` interleaved channels. Pixels that map outside the source become NaN.
#[allow(clippy::too_many_arguments)]
pub fn warp_region(
    src: &[f32],
    w: usize,
    h: usize,
    ch: usize,
    t: &Transform,
    x0: usize,
    y0: usize,
    ow: usize,
    oh: usize,
) -> Vec<f32> {
    let cx = (w as f32 - 1.0) / 2.0;
    let cy = (h as f32 - 1.0) / 2.0;
    let maxx = (w - 1) as f32;
    let maxy = (h - 1) as f32;
    let mut out = vec![f32::NAN; ow * oh * ch];
    out.par_chunks_mut(ow * ch).enumerate().for_each(|(iy, row)| {
        let y = (y0 + iy) as f32;
        for ix in 0..ow {
            let x = (x0 + ix) as f32;
            let (sx, sy) = source_pos(t, cx, cy, x, y);
            if !(sx >= 0.0 && sy >= 0.0 && sx <= maxx && sy <= maxy) {
                continue;
            }
            let xa = sx.floor() as usize;
            let ya = sy.floor() as usize;
            let xb = (xa + 1).min(w - 1);
            let yb = (ya + 1).min(h - 1);
            let fx = sx - xa as f32;
            let fy = sy - ya as f32;
            for c in 0..ch {
                let p = |xx: usize, yy: usize| src[(yy * w + xx) * ch + c];
                let top = p(xa, ya) * (1.0 - fx) + p(xb, ya) * fx;
                let bot = p(xa, yb) * (1.0 - fx) + p(xb, yb) * fx;
                row[ix * ch + c] = top * (1.0 - fy) + bot * fy;
            }
        }
    });
    out
}

/// Warp a whole frame (invalid areas become NaN).
pub fn warp(frame: &Frame, t: &Transform) -> Frame {
    Frame {
        w: frame.w,
        h: frame.h,
        data: warp_region(&frame.data, frame.w, frame.h, 3, t, 0, 0, frame.w, frame.h),
    }
}

fn box_blur(img: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    // horizontal
    let mut tmp = vec![0f32; w * h];
    tmp.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let mut pre = vec![0f64; w + 1];
        for x in 0..w {
            pre[x + 1] = pre[x] + img[y * w + x] as f64;
        }
        for (x, o) in row.iter_mut().enumerate() {
            let a = x.saturating_sub(r);
            let b = (x + r + 1).min(w);
            *o = ((pre[b] - pre[a]) / (b - a) as f64) as f32;
        }
    });
    // vertical
    let mut out = vec![0f32; w * h];
    let cols: Vec<Vec<f32>> = (0..w)
        .into_par_iter()
        .map(|x| {
            let mut pre = vec![0f64; h + 1];
            for y in 0..h {
                pre[y + 1] = pre[y] + tmp[y * w + x] as f64;
            }
            (0..h)
                .map(|y| {
                    let a = y.saturating_sub(r);
                    let b = (y + r + 1).min(h);
                    ((pre[b] - pre[a]) / (b - a) as f64) as f32
                })
                .collect()
        })
        .collect();
    for (x, col) in cols.iter().enumerate() {
        for y in 0..h {
            out[y * w + x] = col[y];
        }
    }
    out
}

/// Replace NaNs with the mean of valid samples, then remove low frequencies.
fn prepare_plane(mut plane: Vec<f32>, w: usize, h: usize) -> Vec<f32> {
    let (sum, cnt) = plane
        .iter()
        .filter(|v| v.is_finite())
        .fold((0f64, 0usize), |(s, c), &v| (s + v as f64, c + 1));
    let mean = if cnt > 0 { (sum / cnt as f64) as f32 } else { 0.0 };
    for v in plane.iter_mut() {
        if !v.is_finite() {
            *v = mean;
        }
    }
    let r = (w.min(h) / 32).clamp(2, 24);
    let low = box_blur(&plane, w, h, r);
    plane.par_iter_mut().zip(low.par_iter()).for_each(|(v, l)| *v -= *l);
    plane
}

/// Phase correlation against a fixed reference image.
pub struct PhaseCorr {
    aw: usize,
    ah: usize,
    pw: usize,
    ph: usize,
    row_fwd: Arc<dyn Fft<f32>>,
    row_inv: Arc<dyn Fft<f32>>,
    col_fwd: Arc<dyn Fft<f32>>,
    col_inv: Arc<dyn Fft<f32>>,
    ref_f: Vec<Complex<f32>>,
}

impl PhaseCorr {
    /// `reference` must already be prepared (mean-free) and have size `aw x ah`.
    pub fn new(reference: &[f32], aw: usize, ah: usize) -> Self {
        let pw = aw.next_power_of_two();
        let ph = ah.next_power_of_two();
        let mut planner = FftPlanner::<f32>::new();
        let mut pc = PhaseCorr {
            aw,
            ah,
            pw,
            ph,
            row_fwd: planner.plan_fft_forward(pw),
            row_inv: planner.plan_fft_inverse(pw),
            col_fwd: planner.plan_fft_forward(ph),
            col_inv: planner.plan_fft_inverse(ph),
            ref_f: Vec::new(),
        };
        pc.ref_f = pc.spectrum(reference);
        pc
    }

    fn fft2(&self, buf: &mut [Complex<f32>], inverse: bool) {
        let (pw, ph) = (self.pw, self.ph);
        let (row, col) = if inverse {
            (&self.row_inv, &self.col_inv)
        } else {
            (&self.row_fwd, &self.col_fwd)
        };
        buf.par_chunks_mut(pw).for_each(|r| row.process(r));
        // transpose -> columns become rows
        let mut t = vec![Complex::new(0.0, 0.0); pw * ph];
        for y in 0..ph {
            for x in 0..pw {
                t[x * ph + y] = buf[y * pw + x];
            }
        }
        t.par_chunks_mut(ph).for_each(|c| col.process(c));
        for y in 0..ph {
            for x in 0..pw {
                buf[y * pw + x] = t[x * ph + y];
            }
        }
    }

    fn spectrum(&self, img: &[f32]) -> Vec<Complex<f32>> {
        let (aw, ah, pw, ph) = (self.aw, self.ah, self.pw, self.ph);
        let mut buf = vec![Complex::new(0.0f32, 0.0); pw * ph];
        let hann = |i: usize, n: usize| 0.5 * (1.0 - (2.0 * std::f32::consts::PI * (i as f32 + 0.5) / n as f32).cos());
        let wx: Vec<f32> = (0..aw).map(|x| hann(x, aw)).collect();
        for y in 0..ah {
            let wy = hann(y, ah);
            for x in 0..aw {
                buf[y * pw + x].re = img[y * aw + x] * wx[x] * wy;
            }
        }
        self.fft2(&mut buf, false);
        buf
    }

    /// Returns `(dx, dy, peak)` such that `target(x) ~ reference(x - d)`.
    pub fn correlate(&self, target: &[f32]) -> (f32, f32, f32) {
        let mut r = self.spectrum(target);
        r.par_iter_mut().zip(self.ref_f.par_iter()).for_each(|(t, rf)| {
            let c = *t * rf.conj();
            let m = c.norm();
            *t = if m > 1e-12 { c / m } else { Complex::new(0.0, 0.0) };
        });
        self.fft2(&mut r, true);
        let (pw, ph) = (self.pw, self.ph);
        let (mut best, mut bi) = (f32::MIN, 0usize);
        for (i, v) in r.iter().enumerate() {
            if v.re > best {
                best = v.re;
                bi = i;
            }
        }
        let (px, py) = (bi % pw, bi / pw);
        let at = |x: usize, y: usize| r[(y % ph) * pw + (x % pw)].re;
        let sub = |m1: f32, c: f32, p1: f32| {
            let d = m1 - 2.0 * c + p1;
            if d.abs() < 1e-12 {
                0.0
            } else {
                (0.5 * (m1 - p1) / d).clamp(-0.5, 0.5)
            }
        };
        let ox = sub(at(px + pw - 1, py), best, at(px + 1, py));
        let oy = sub(at(px, py + ph - 1), best, at(px, py + 1));
        let sx = if px > pw / 2 { px as f32 - pw as f32 } else { px as f32 };
        let sy = if py > ph / 2 { py as f32 - ph as f32 } else { py as f32 };
        (sx + ox, sy + oy, best / (pw * ph) as f32)
    }
}

/// Result of aligning one frame.
#[derive(Copy, Clone, Debug)]
pub struct AlignResult {
    pub transform: Transform,
    /// Phase-correlation peak height (0..1). Low values mean an unreliable match.
    pub confidence: f32,
}

struct Window {
    corr: PhaseCorr,
    x0: usize,
    y0: usize,
    cw: usize,
    ch: usize,
}

/// Estimates transforms of target frames relative to a fixed reference frame.
pub struct Aligner {
    mode: AlignMode,
    max_rot: f32,
    w: usize,
    h: usize,
    f: usize,
    lw: usize,
    lh: usize,
    low: PhaseCorr,
    window: Option<Window>,
}

const ANALYSIS_MAX: usize = 1024;

impl Aligner {
    pub fn new(reference: &Frame, mode: AlignMode, max_rotation_deg: f32) -> Aligner {
        let (w, h) = reference.dims();
        let luma = reference.luma();
        let f = w.max(h).div_ceil(ANALYSIS_MAX).max(1);
        let (low, lw, lh) = downscale_plane(&luma, w, h, f);
        let low_prep = prepare_plane(low, lw, lh);
        let low_corr = PhaseCorr::new(&low_prep, lw, lh);

        let window = if f > 1 {
            let cw = w.min(ANALYSIS_MAX);
            let ch = h.min(ANALYSIS_MAX);
            let x0 = (w - cw) / 2;
            let y0 = (h - ch) / 2;
            let mut crop = vec![0f32; cw * ch];
            for y in 0..ch {
                crop[y * cw..(y + 1) * cw].copy_from_slice(&luma[(y + y0) * w + x0..(y + y0) * w + x0 + cw]);
            }
            let prep = prepare_plane(crop, cw, ch);
            Some(Window { corr: PhaseCorr::new(&prep, cw, ch), x0, y0, cw, ch })
        } else {
            None
        };

        Aligner {
            mode,
            max_rot: max_rotation_deg.to_radians(),
            w,
            h,
            f,
            lw,
            lh,
            low: low_corr,
            window,
        }
    }

    pub fn dims(&self) -> (usize, usize) {
        (self.w, self.h)
    }

    pub fn estimate(&self, target: &Frame) -> AlignResult {
        if self.mode == AlignMode::None {
            return AlignResult { transform: Transform::IDENTITY, confidence: 1.0 };
        }
        let luma = target.luma();
        let (low, lw, lh) = downscale_plane(&luma, self.w, self.h, self.f);
        debug_assert_eq!((lw, lh), (self.lw, self.lh));

        let eval = |theta: f32| -> (f32, f32, f32) {
            let plane = if theta == 0.0 {
                low.clone()
            } else {
                let t = Transform { theta, dx: 0.0, dy: 0.0 };
                warp_region(&low, lw, lh, 1, &t, 0, 0, lw, lh)
            };
            self.low.correlate(&prepare_plane(plane, lw, lh))
        };

        // 1. Rotation search (coarse to fine) using the peak height as the score.
        let mut theta = 0.0f32;
        let mut best = eval(0.0);
        if self.mode == AlignMode::Rotate && self.max_rot > 0.0 {
            let mut step = self.max_rot / 12.0;
            let mut centre = 0.0f32;
            let mut span: i32 = 12;
            for level in 0..4 {
                let cands: Vec<f32> = (-span..=span).map(|k| centre + k as f32 * step).collect();
                let res: Vec<(f32, (f32, f32, f32))> = cands.par_iter().map(|&a| (a, eval(a))).collect();
                for (a, r) in res {
                    if r.2 > best.2 {
                        best = r;
                        theta = a;
                    }
                }
                centre = theta;
                step /= 4.0;
                span = 4;
                let _ = level;
            }
        }

        let fs = self.f as f32;
        let mut tr = Transform { theta, dx: best.0 * fs, dy: best.1 * fs };
        let mut conf = best.2;

        // 2. Sub-pixel refinement at full resolution on a central window.
        if let Some(win) = &self.window {
            let warped = warp_region(&luma, self.w, self.h, 1, &tr, win.x0, win.y0, win.cw, win.ch);
            let (rx, ry, peak) = win.corr.correlate(&prepare_plane(warped, win.cw, win.ch));
            if rx.abs() <= fs * 2.0 && ry.abs() <= fs * 2.0 {
                tr.dx += rx;
                tr.dy += ry;
                conf = conf.max(peak);
            }
        }
        AlignResult { transform: tr, confidence: conf }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic pseudo-random star field.
    pub fn star_field(w: usize, h: usize, seed: u64) -> Frame {
        let mut s = seed;
        let mut rnd = || {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((s >> 33) as f32) / (1u64 << 31) as f32
        };
        let mut f = Frame::new(w, h);
        let n = (w * h) / 400;
        for _ in 0..n {
            let (sx, sy) = (rnd() * w as f32, rnd() * h as f32);
            let amp = 0.2 + rnd() * 0.8;
            let sig = 1.2 + rnd() * 0.8;
            let r = (sig * 4.0) as i32;
            for dy in -r..=r {
                for dx in -r..=r {
                    let x = sx as i32 + dx;
                    let y = sy as i32 + dy;
                    if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
                        continue;
                    }
                    let ddx = x as f32 - sx;
                    let ddy = y as f32 - sy;
                    let v = amp * (-(ddx * ddx + ddy * ddy) / (2.0 * sig * sig)).exp();
                    let i = (y as usize * w + x as usize) * 3;
                    for c in 0..3 {
                        f.data[i + c] += v;
                    }
                }
            }
        }
        f
    }

    #[test]
    fn recovers_translation() {
        let base = star_field(400, 300, 7);
        // target(x) = base(x - d) with d = (6.3, -4.7): warp samples base at p - d, i.e. dx = -d
        let t = Transform { theta: 0.0, dx: -6.3, dy: 4.7 };
        let target = warp(&base, &t);
        let target = Frame { data: target.data.iter().map(|v| if v.is_finite() { *v } else { 0.0 }).collect(), ..target };
        let a = Aligner::new(&base, AlignMode::Translate, 0.0);
        let r = a.estimate(&target);
        // The estimate maps reference -> target: sampling target at p + d' gives the reference.
        assert!((r.transform.dx - 6.3).abs() < 0.25, "dx {:?}", r);
        assert!((r.transform.dy + 4.7).abs() < 0.25, "dy {:?}", r);
        assert!(r.confidence > 0.05, "conf {:?}", r);
    }

    #[test]
    fn recovers_rotation_and_translation() {
        let base = star_field(500, 400, 11);
        let truth = Transform { theta: 1.3f32.to_radians(), dx: 5.0, dy: -3.0 };
        // target(q) = base(p) with q = R(p + d - c) + c  -> build target by sampling base inversely
        let target_w = {
            // Generate target by warping base with the inverse transform of `truth`.
            let (w, h) = base.dims();
            let (cx, cy) = ((w as f32 - 1.0) / 2.0, (h as f32 - 1.0) / 2.0);
            let (s, c) = truth.theta.sin_cos();
            let mut out = Frame::new(w, h);
            for y in 0..h {
                for x in 0..w {
                    // invert q = R(p + d - c) + c
                    let qx = x as f32 - cx;
                    let qy = y as f32 - cy;
                    let px = c * qx + s * qy + cx - truth.dx;
                    let py = -s * qx + c * qy + cy - truth.dy;
                    if px >= 0.0 && py >= 0.0 && px <= (w - 1) as f32 && py <= (h - 1) as f32 {
                        let (xa, ya) = (px.floor() as usize, py.floor() as usize);
                        let (xb, yb) = ((xa + 1).min(w - 1), (ya + 1).min(h - 1));
                        let (fx, fy) = (px - xa as f32, py - ya as f32);
                        for ch in 0..3 {
                            let g = |xx: usize, yy: usize| base.data[(yy * w + xx) * 3 + ch];
                            let top = g(xa, ya) * (1.0 - fx) + g(xb, ya) * fx;
                            let bot = g(xa, yb) * (1.0 - fx) + g(xb, yb) * fx;
                            out.data[(y * w + x) * 3 + ch] = top * (1.0 - fy) + bot * fy;
                        }
                    }
                }
            }
            out
        };
        let a = Aligner::new(&base, AlignMode::Rotate, 5.0);
        let r = a.estimate(&target_w);
        assert!((r.transform.theta - truth.theta).abs() < 0.1f32.to_radians(), "{:?} vs {:?}", r, truth);
        assert!((r.transform.dx - truth.dx).abs() < 0.6, "{:?}", r);
        assert!((r.transform.dy - truth.dy).abs() < 0.6, "{:?}", r);
    }
}

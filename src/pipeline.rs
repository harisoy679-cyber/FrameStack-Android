//! End-to-end processing: load -> calibrate -> align -> stack.

use crate::align::{warp, AlignMode, Aligner};
use crate::calibrate::Calibration;
use crate::frame::Frame;
use crate::io;
use crate::output::OutputParams;
use crate::stack::{self, Packed, StackParams};
use anyhow::{bail, Result};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[derive(Clone, Debug)]
pub struct Settings {
    pub lights: Vec<PathBuf>,
    pub darks: Vec<PathBuf>,
    pub flats: Vec<PathBuf>,
    pub biases: Vec<PathBuf>,
    pub align: AlignMode,
    /// Maximum rotation searched in `Rotate` mode, in degrees.
    pub max_rotation: f32,
    /// Index (0-based, into `lights`) of the reference frame.
    pub reference: usize,
    /// Frames whose alignment confidence is lower than this are skipped.
    pub min_confidence: f32,
    pub stack: StackParams,
    pub output: OutputParams,
    /// Resize frames whose size differs from the reference instead of failing.
    pub resize: bool,
    /// Apply camera white balance to RAW files.
    pub use_wb: bool,
    /// If set, process downscaled frames (longest side about this many pixels).
    pub preview_max: Option<usize>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            lights: vec![],
            darks: vec![],
            flats: vec![],
            biases: vec![],
            align: AlignMode::Translate,
            max_rotation: 5.0,
            reference: 0,
            min_confidence: 0.01,
            stack: StackParams::default(),
            output: OutputParams::default(),
            resize: false,
            use_wb: true,
            preview_max: None,
        }
    }
}

pub enum Event {
    Log(String),
    Progress { done: usize, total: usize },
}

pub struct Outcome {
    /// Stacked frame (not yet tone-mapped).
    pub frame: Frame,
    pub used: usize,
    pub skipped: usize,
    pub any_raw: bool,
}

fn check(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        bail!("dibatalkan");
    }
    Ok(())
}

pub fn run(s: &Settings, cancel: &AtomicBool, report: &(dyn Fn(Event) + Sync)) -> Result<Outcome> {
    let lights = io::expand_paths(&s.lights)?;
    let darks = io::expand_paths(&s.darks)?;
    let flats = io::expand_paths(&s.flats)?;
    let biases = io::expand_paths(&s.biases)?;
    if lights.is_empty() {
        bail!("tidak ada light frame");
    }
    let n = lights.len();
    let total = darks.len() + flats.len() + biases.len() + n + 1;
    let done = AtomicUsize::new(0);
    let step = |msg: String| {
        let d = done.fetch_add(1, Ordering::Relaxed) + 1;
        report(Event::Log(msg));
        report(Event::Progress { done: d, total });
    };
    let any_raw = lights.iter().any(|p| io::is_raw(p));

    // Reference frame (also decides the preview scale factor).
    let ref_idx = s.reference.min(n - 1);
    let ref_raw = io::load(&lights[ref_idx], s.use_wb)?;
    let scale = match s.preview_max {
        Some(m) if m > 0 => ref_raw.w.max(ref_raw.h).div_ceil(m).max(1),
        _ => {
            // Keeping every aligned frame in memory is expensive: 16-bit RGB
            // packed data costs about 6 bytes per pixel per light. On phones,
            // cap that buffer so a large DNG set cannot exhaust Android RAM.
            let budget: usize = if cfg!(target_os = "android") {
                192 * 1024 * 1024
            } else {
                1024 * 1024 * 1024
            };
            let bytes = ref_raw.w.saturating_mul(ref_raw.h)
                .saturating_mul(3).saturating_mul(2).saturating_mul(n);
            if bytes > budget {
                let ratio = (bytes as f64 / budget as f64).sqrt().ceil() as usize;
                report(Event::Log(format!(
                    "Pengaman memori aktif: resolusi kerja diturunkan 1/{} agar {} frame tidak memenuhi RAM.",
                    ratio.max(1), n
                )));
                ratio.max(1)
            } else {
                1
            }
        }
    };
    let mut ref_frame = ref_raw.downscale(scale);
    let (w, h) = ref_frame.dims();
    report(Event::Log(format!("Ukuran kerja: {}x{} (skala 1/{})", w, h, scale)));

    // Calibration frames.
    let load_set = |paths: &[PathBuf], label: &str| -> Result<Vec<Frame>> {
        let mut v = Vec::with_capacity(paths.len());
        for (i, p) in paths.iter().enumerate() {
            check(cancel)?;
            let f = io::load(p, s.use_wb)?.downscale(scale);
            v.push(f);
            step(format!("{} {}/{}: {}", label, i + 1, paths.len(), p.display()));
        }
        Ok(v)
    };
    let d = load_set(&darks, "Dark")?;
    let fl = load_set(&flats, "Flat")?;
    let b = load_set(&biases, "Bias")?;
    let cal = Calibration::build(&d, &fl, &b)?;
    drop((d, fl, b));
    cal.check_size(w, h)?;

    cal.apply(&mut ref_frame);
    let aligner = if s.align != AlignMode::None {
        report(Event::Log("Menyiapkan alignment...".into()));
        Some(Aligner::new(&ref_frame, s.align, s.max_rotation))
    } else {
        None
    };

    let mem_mb = (w * h * 3 * 2 * n) as f64 / 1e6;
    report(Event::Log(format!("Perkiraan memori frame: {:.0} MB", mem_mb)));

    // Process lights.
    let mut ref_opt = Some(ref_frame);
    let mut packed: Vec<Option<Packed>> = (0..n).map(|_| None).collect();
    let mut skipped = 0usize;
    for (i, path) in lights.iter().enumerate() {
        check(cancel)?;
        if i == ref_idx {
            let f = ref_opt.take().unwrap();
            packed[i] = Some(Packed::from_frame(&f));
            step(format!("Light {}/{}: {} (referensi)", i + 1, n, path.display()));
            continue;
        }
        let mut f = io::load(path, s.use_wb)?.downscale(scale);
        if f.dims() != (w, h) {
            if s.resize {
                f = f.resize(w, h);
            } else {
                bail!(
                    "{} berukuran {}x{}, seharusnya {}x{} (gunakan opsi resize)",
                    path.display(),
                    f.w,
                    f.h,
                    w,
                    h
                );
            }
        }
        cal.apply(&mut f);
        let mut msg = format!("Light {}/{}: {}", i + 1, n, path.display());
        if let Some(al) = &aligner {
            let r = al.estimate(&f);
            msg.push_str(&format!(
                " | dx={:.2} dy={:.2} rot={:.3}° conf={:.3}",
                r.transform.dx,
                r.transform.dy,
                r.transform.theta.to_degrees(),
                r.confidence
            ));
            if r.confidence < s.min_confidence {
                msg.push_str(" -> DILEWATI (alignment tidak yakin)");
                skipped += 1;
                step(msg);
                continue;
            }
            f = warp(&f, &r.transform);
        }
        packed[i] = Some(Packed::from_frame(&f));
        step(msg);
    }
    let frames: Vec<Packed> = packed.into_iter().flatten().collect();
    let used = frames.len();
    report(Event::Log(format!("Menumpuk {} frame ({:?})...", used, s.stack.mode)));
    let frame = stack::stack(&frames, w, h, &s.stack, cancel)?;
    step("Selesai menumpuk".into());
    Ok(Outcome { frame, used, skipped, any_raw })
}

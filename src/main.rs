use anyhow::{bail, Context, Result};
use clap::{Parser, ValueEnum};
use image::{imageops::FilterType, RgbImage};
use rayon::prelude::*;
use std::path::PathBuf;

#[derive(Copy, Clone, Debug, ValueEnum)]
enum Mode {
    /// Rata-rata: mengurangi noise
    Mean,
    /// Median: membuang objek bergerak / hot pixel
    Median,
    /// Piksel paling terang: star trails, light painting
    Max,
    /// Piksel paling gelap
    Min,
    /// Rata-rata dengan membuang outlier (kappa-sigma clipping)
    Sigma,
}

#[derive(Parser)]
#[command(name = "framestack", about = "Gabungkan banyak gambar menjadi satu")]
struct Args {
    /// Daftar gambar input
    #[arg(required = true)]
    inputs: Vec<PathBuf>,

    /// File output (format mengikuti ekstensi: png/jpg/tif)
    #[arg(short, long, default_value = "stacked.png")]
    output: PathBuf,

    #[arg(short, long, value_enum, default_value_t = Mode::Mean)]
    mode: Mode,

    /// Ambang sigma untuk mode `sigma`
    #[arg(long, default_value_t = 2.0)]
    kappa: f32,

    /// Resize semua gambar ke ukuran gambar pertama jika berbeda
    #[arg(long)]
    resize: bool,
}

fn load_all(args: &Args) -> Result<(Vec<Vec<u8>>, u32, u32)> {
    let mut frames = Vec::with_capacity(args.inputs.len());
    let (mut w, mut h) = (0u32, 0u32);
    for (i, path) in args.inputs.iter().enumerate() {
        let mut img: RgbImage = image::open(path)
            .with_context(|| format!("gagal membuka {}", path.display()))?
            .to_rgb8();
        if i == 0 {
            (w, h) = img.dimensions();
        } else if img.dimensions() != (w, h) {
            if args.resize {
                img = image::imageops::resize(&img, w, h, FilterType::Lanczos3);
            } else {
                bail!(
                    "{} berukuran {:?}, seharusnya {}x{} (gunakan --resize)",
                    path.display(),
                    img.dimensions(),
                    w,
                    h
                );
            }
        }
        eprintln!("[{}/{}] {}", i + 1, args.inputs.len(), path.display());
        frames.push(img.into_raw());
    }
    Ok((frames, w, h))
}

fn reduce(mode: Mode, kappa: f32, v: &mut [f32]) -> f32 {
    match mode {
        Mode::Mean => v.iter().sum::<f32>() / v.len() as f32,
        Mode::Max => v.iter().cloned().fold(f32::MIN, f32::max),
        Mode::Min => v.iter().cloned().fold(f32::MAX, f32::min),
        Mode::Median => {
            v.sort_unstable_by(|a, b| a.partial_cmp(b).unwrap());
            let n = v.len();
            if n % 2 == 1 {
                v[n / 2]
            } else {
                (v[n / 2 - 1] + v[n / 2]) / 2.0
            }
        }
        Mode::Sigma => {
            let mut slice: &mut [f32] = v;
            let mut mean = 0.0f32;
            for _ in 0..5 {
                let n = slice.len() as f32;
                mean = slice.iter().sum::<f32>() / n;
                let var = slice.iter().map(|x| (x - mean).powi(2)).sum::<f32>() / n;
                let limit = kappa * var.sqrt();
                // pindahkan nilai yang lolos ke depan slice
                let mut keep = 0;
                for j in 0..slice.len() {
                    if (slice[j] - mean).abs() <= limit {
                        slice.swap(keep, j);
                        keep += 1;
                    }
                }
                if keep == slice.len() || keep == 0 {
                    break;
                }
                slice = &mut slice[..keep];
            }
            mean
        }
    }
}

fn main() -> Result<()> {
    let args = Args::parse();
    let (frames, w, h) = load_all(&args)?;
    let n = frames.len();
    eprintln!("Stacking {n} gambar ({w}x{h}), mode {:?}...", args.mode);

    let mut out = vec![0u8; w as usize * h as usize * 3];
    out.par_iter_mut().enumerate().for_each_init(
        || vec![0f32; n],
        |scratch, (idx, px)| {
            for (k, f) in frames.iter().enumerate() {
                scratch[k] = f[idx] as f32;
            }
            *px = reduce(args.mode, args.kappa, scratch)
                .round()
                .clamp(0.0, 255.0) as u8;
        },
    );

    RgbImage::from_raw(w, h, out)
        .context("buffer output tidak valid")?
        .save(&args.output)?;
    eprintln!("Selesai -> {}", args.output.display());
    Ok(())
}

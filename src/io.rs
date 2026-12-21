//! Image input/output: regular images, camera RAW files, and saving results.

use crate::frame::Frame;
use anyhow::{anyhow, bail, Context, Result};
use image::{ImageBuffer, Rgb};
use rayon::prelude::*;
use std::path::{Path, PathBuf};

const RAW_EXT: &[&str] = &[
    "dng", "cr2", "nef", "nrw", "arw", "srf", "sr2", "orf", "raf", "rw2", "pef", "srw", "erf", "kdc",
    "dcr", "mef", "mos", "iiq", "3fr", "fff", "rwl", "mrw",
];
const STD_EXT: &[&str] = &["jpg", "jpeg", "png", "tif", "tiff", "bmp", "webp"];

fn ext_of(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default()
}

pub fn is_raw(path: &Path) -> bool {
    RAW_EXT.contains(&ext_of(path).as_str())
}

/// All file extensions that can be opened (for file dialogs).
pub fn supported_extensions() -> Vec<&'static str> {
    RAW_EXT.iter().chain(STD_EXT.iter()).copied().collect()
}

pub fn is_supported(path: &Path) -> bool {
    let e = ext_of(path);
    RAW_EXT.contains(&e.as_str()) || STD_EXT.contains(&e.as_str())
}

/// Expand directories into the supported image files they contain (sorted).
pub fn expand_paths(inputs: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for p in inputs {
        if p.is_dir() {
            let mut files: Vec<PathBuf> = std::fs::read_dir(p)
                .with_context(|| format!("gagal membaca folder {}", p.display()))?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|f| f.is_file() && is_supported(f))
                .collect();
            files.sort();
            out.extend(files);
        } else {
            out.push(p.clone());
        }
    }
    Ok(out)
}

/// Load any supported image as linear-ish RGB floats in 0..1.
pub fn load(path: &Path, use_wb: bool) -> Result<Frame> {
    if is_raw(path) {
        load_raw(path, use_wb)
    } else {
        let img = image::open(path)
            .with_context(|| format!("gagal membuka {}", path.display()))?
            .to_rgb32f();
        let (w, h) = img.dimensions();
        Ok(Frame { w: w as usize, h: h as usize, data: img.into_raw() })
    }
}

#[cfg(not(feature = "raw"))]
fn load_raw(path: &Path, _use_wb: bool) -> Result<Frame> {
    bail!("dukungan RAW dimatikan pada build ini (fitur `raw`): {}", path.display())
}

#[cfg(feature = "raw")]
fn load_raw(path: &Path, use_wb: bool) -> Result<Frame> {
    let raw = rawloader::decode_file(path)
        .map_err(|e| anyhow!("gagal membaca RAW {}: {}", path.display(), e))?;
    let (w, h) = (raw.width, raw.height);

    let (samples, is_float): (Vec<f32>, bool) = match &raw.data {
        rawloader::RawImageData::Integer(v) => (v.iter().map(|&x| x as f32).collect(), false),
        rawloader::RawImageData::Float(v) => (v.clone(), true),
    };
    if samples.len() < w * h * raw.cpp {
        bail!("data RAW tidak lengkap: {}", path.display());
    }

    let level = |c: usize| -> (f32, f32) {
        if is_float {
            (0.0, 1.0)
        } else {
            let b = raw.blacklevels[c] as f32;
            let mut wl = raw.whitelevels[c] as f32;
            if wl <= b + 1.0 {
                wl = 65535.0;
            }
            (b, wl)
        }
    };

    let mut frame = match raw.cpp {
        1 => {
            let mut pattern = [[0u8; 6]; 6];
            for (r, row) in pattern.iter_mut().enumerate() {
                for (c, p) in row.iter_mut().enumerate() {
                    *p = raw.cfa.color_at(r, c) as u8;
                }
            }
            let mut norm = vec![0f32; w * h];
            norm.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
                for (x, o) in row.iter_mut().enumerate() {
                    let col = pattern[y % 6][x % 6] as usize;
                    let (b, wl) = level(col.min(3));
                    *o = (samples[y * w + x] - b) / (wl - b);
                }
            });
            let data = demosaic_bilinear(&norm, w, h, &pattern);
            Frame { w, h, data }
        }
        3 => {
            let mut data = vec![0f32; w * h * 3];
            data.par_chunks_mut(3).enumerate().for_each(|(i, px)| {
                for c in 0..3 {
                    let (b, wl) = level(c);
                    px[c] = (samples[i * 3 + c] - b) / (wl - b);
                }
            });
            Frame { w, h, data }
        }
        n => bail!("RAW dengan {} komponen per piksel belum didukung", n),
    };

    if use_wb {
        let c = raw.wb_coeffs;
        let ok = c[0].is_finite() && c[1].is_finite() && c[2].is_finite() && c[0] > 0.0 && c[1] > 0.0 && c[2] > 0.0;
        if ok {
            let m = c[0].max(c[1]).max(c[2]);
            let k = [c[0] / m, c[1] / m, c[2] / m];
            frame.data.par_chunks_mut(3).for_each(|px| {
                px[0] *= k[0];
                px[1] *= k[1];
                px[2] *= k[2];
            });
        }
    }

    // Crop to the active area.
    let [top, right, bottom, left] = raw.crops;
    if top + bottom < h && left + right < w && (top + right + bottom + left) > 0 {
        let nw = w - left - right;
        let nh = h - top - bottom;
        let mut out = Frame::new(nw, nh);
        for y in 0..nh {
            let src = ((y + top) * w + left) * 3;
            out.data[y * nw * 3..(y + 1) * nw * 3].copy_from_slice(&frame.data[src..src + nw * 3]);
        }
        frame = out;
    }
    Ok(frame)
}

/// Bilinear demosaic. `pattern[y % 6][x % 6]` gives the CFA colour (0=R, 1=G, 2=B, 3=G2).
pub fn demosaic_bilinear(raw: &[f32], w: usize, h: usize, pattern: &[[u8; 6]; 6]) -> Vec<f32> {
    let chan = |c: u8| -> usize {
        match c {
            0 => 0,
            2 => 2,
            _ => 1,
        }
    };
    let mut out = vec![0f32; w * h * 3];
    out.par_chunks_mut(w * 3).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let mut sum = [0f32; 3];
            let mut cnt = [0u32; 3];
            let y0 = y.saturating_sub(1);
            let y1 = (y + 1).min(h - 1);
            let x0 = x.saturating_sub(1);
            let x1 = (x + 1).min(w - 1);
            for yy in y0..=y1 {
                for xx in x0..=x1 {
                    let c = chan(pattern[yy % 6][xx % 6]);
                    sum[c] += raw[yy * w + xx];
                    cnt[c] += 1;
                }
            }
            let own = chan(pattern[y % 6][x % 6]);
            for c in 0..3 {
                row[x * 3 + c] = if c == own {
                    raw[y * w + x]
                } else if cnt[c] > 0 {
                    sum[c] / cnt[c] as f32
                } else {
                    raw[y * w + x]
                };
            }
        }
    });
    out
}

/// Output formats supported by the stacker.
#[derive(Copy, Clone, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum OutputFormat {
    Png,
    Tiff,
    Jpeg,
}

impl OutputFormat {
    pub const ALL: [OutputFormat; 3] = [OutputFormat::Png, OutputFormat::Tiff, OutputFormat::Jpeg];

    pub fn label(&self) -> &'static str {
        match self {
            OutputFormat::Png => "PNG",
            OutputFormat::Tiff => "TIFF",
            OutputFormat::Jpeg => "JPEG",
        }
    }

    pub fn extension(&self) -> &'static str {
        match self {
            OutputFormat::Png => "png",
            OutputFormat::Tiff => "tif",
            OutputFormat::Jpeg => "jpg",
        }
    }

    pub fn supports_16bit(&self) -> bool {
        !matches!(self, OutputFormat::Jpeg)
    }

    pub fn from_path(path: &Path) -> Option<OutputFormat> {
        match ext_of(path).as_str() {
            "png" => Some(OutputFormat::Png),
            "tif" | "tiff" => Some(OutputFormat::Tiff),
            "jpg" | "jpeg" => Some(OutputFormat::Jpeg),
            _ => None,
        }
    }
}

/// Resolve an output path. Explicit format replaces the extension; otherwise the
/// extension selects the encoder and a missing extension defaults to PNG.
pub fn resolve_output(path: &Path, format: Option<OutputFormat>) -> Result<PathBuf> {
    if let Some(format) = format {
        return Ok(path.with_extension(format.extension()));
    }
    if path.extension().is_none() {
        return Ok(path.with_extension("png"));
    }
    if OutputFormat::from_path(path).is_none() {
        bail!(
            "ekstensi output tidak dikenali: {} (gunakan .png, .tif/.tiff atau .jpg/.jpeg, atau pilih format)",
            path.display()
        );
    }
    Ok(path.to_path_buf())
}

/// Save a display-ready frame (0..1). PNG and TIFF support 8/16-bit RGB;
/// JPEG is always written as 8-bit RGB. The encoder is selected explicitly.
pub fn save(path: &Path, frame: &Frame, bits: u8) -> Result<()> {
    let format = OutputFormat::from_path(path).ok_or_else(|| {
        anyhow!("ekstensi output tidak dikenali: {} (gunakan .png, .tif/.tiff atau .jpg/.jpeg)", path.display())
    })?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("gagal membuat folder {}", parent.display()))?;
        }
    }

    let (w, h) = (frame.w as u32, frame.h as u32);
    if bits > 8 && format.supports_16bit() {
        let data: Vec<u16> = frame
            .data
            .par_iter()
            .map(|&v| (v.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16)
            .collect();
        let img: ImageBuffer<Rgb<u16>, Vec<u16>> =
            ImageBuffer::from_raw(w, h, data).ok_or_else(|| anyhow!("buffer output tidak valid"))?;
        img.save_with_format(path, image_format(format))
            .with_context(|| format!("gagal menyimpan {}", path.display()))?;
    } else {
        let img: ImageBuffer<Rgb<u8>, Vec<u8>> =
            ImageBuffer::from_raw(w, h, to_rgb8(&frame.data)).ok_or_else(|| anyhow!("buffer output tidak valid"))?;
        img.save_with_format(path, image_format(format))
            .with_context(|| format!("gagal menyimpan {}", path.display()))?;
    }
    Ok(())
}

fn image_format(format: OutputFormat) -> image::ImageFormat {
    match format {
        OutputFormat::Png => image::ImageFormat::Png,
        OutputFormat::Tiff => image::ImageFormat::Tiff,
        OutputFormat::Jpeg => image::ImageFormat::Jpeg,
    }
}

pub fn to_rgb8(data: &[f32]) -> Vec<u8> {
    data.par_iter().map(|&v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demosaic_flat_colour() {
        // RGGB, scene with R=0.8, G=0.5, B=0.2 everywhere.
        let (w, h) = (8, 8);
        let mut pattern = [[0u8; 6]; 6];
        for (y, row) in pattern.iter_mut().enumerate() {
            for (x, p) in row.iter_mut().enumerate() {
                *p = match (y % 2, x % 2) {
                    (0, 0) => 0,
                    (1, 1) => 2,
                    _ => 1,
                };
            }
        }
        let mut raw = vec![0f32; w * h];
        for y in 0..h {
            for x in 0..w {
                raw[y * w + x] = match pattern[y % 6][x % 6] {
                    0 => 0.8,
                    2 => 0.2,
                    _ => 0.5,
                };
            }
        }
        let out = demosaic_bilinear(&raw, w, h, &pattern);
        for px in out.chunks(3) {
            assert!((px[0] - 0.8).abs() < 1e-5);
            assert!((px[1] - 0.5).abs() < 1e-5);
            assert!((px[2] - 0.2).abs() < 1e-5);
        }
    }

    #[test]
    fn raw_extension_detection() {
        assert!(is_raw(Path::new("a/b.CR2")));
        assert!(is_raw(Path::new("x.dng")));
        assert!(!is_raw(Path::new("x.jpg")));
        assert!(is_supported(Path::new("x.tif")));
    }
    fn gradient(w: usize, h: usize) -> Frame {
        let mut f = Frame::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 3;
                f.data[i] = x as f32 / (w - 1) as f32;
                f.data[i + 1] = y as f32 / (h - 1) as f32;
                f.data[i + 2] = 0.5;
            }
        }
        f
    }

    #[test]
    fn saves_and_reads_back_all_formats() {
        let dir = std::env::temp_dir().join(format!("framestack_save_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let frame = gradient(40, 30);
        for (name, bits, expect16) in [
            ("a.png", 8u8, false),
            ("b.png", 16, true),
            ("c.tif", 8, false),
            ("d.tif", 16, true),
            ("e.tiff", 16, true),
            ("f.jpg", 8, false),
            ("g.jpeg", 16, false),
        ] {
            let path = dir.join(name);
            save(&path, &frame, bits).unwrap_or_else(|e| panic!("{name}: {e:#}"));
            assert!(path.metadata().unwrap().len() > 0, "{name} is empty");
            let image = image::open(&path).unwrap_or_else(|e| panic!("{name}: cannot read back: {e}"));
            assert_eq!((image.width(), image.height()), (40, 30), "{name}");
            let is16 = matches!(image.color(), image::ColorType::Rgb16 | image::ColorType::Rgba16);
            assert_eq!(is16, expect16, "{name}: colour type {:?}", image.color());
        }
        let tiff = image::open(dir.join("d.tif")).unwrap().to_rgb16();
        let pixel = tiff.get_pixel(20, 0);
        assert!((pixel[0] as f32 / 65535.0 - 20.0 / 39.0).abs() < 1e-3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn output_path_resolution() {
        assert_eq!(resolve_output(Path::new("out/result"), None).unwrap(), PathBuf::from("out/result.png"));
        assert_eq!(resolve_output(Path::new("out/result"), Some(OutputFormat::Tiff)).unwrap(), PathBuf::from("out/result.tif"));
        assert_eq!(resolve_output(Path::new("a.png"), Some(OutputFormat::Tiff)).unwrap(), PathBuf::from("a.tif"));
        assert_eq!(resolve_output(Path::new("a.TIFF"), None).unwrap(), PathBuf::from("a.TIFF"));
        assert!(resolve_output(Path::new("a.xyz"), None).is_err());
        assert_eq!(OutputFormat::from_path(Path::new("x.tiff")), Some(OutputFormat::Tiff));
        assert_eq!(OutputFormat::from_path(Path::new("x.JPEG")), Some(OutputFormat::Jpeg));
    }

}
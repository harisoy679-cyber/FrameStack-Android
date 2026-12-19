mod engine;

use image::{ImageFormat, RgbImage};
use rayon::prelude::*;
use robius_file_picker::FileDialog;
use slint::{ComponentHandle, ModelRc, VecModel};
use std::io::Cursor;
use std::sync::{Arc, Mutex};

slint::include_modules!();

#[derive(Clone)]
struct FrameSet {
    width: u32,
    height: u32,
    frames: Vec<Vec<u8>>,
}

impl FrameSet {
    fn new() -> Self {
        Self { width: 0, height: 0, frames: Vec::new() }
    }

    fn add_path(&mut self, path: &std::path::Path) -> anyhow::Result<()> {
        let image = image::open(path)?.to_rgb8();
        let (width, height) = image.dimensions();
        if self.frames.is_empty() {
            self.width = width;
            self.height = height;
        } else if (width, height) != (self.width, self.height) {
            anyhow::bail!("Ukuran foto berbeda. Semua foto harus berukuran {}×{}.", self.width, self.height);
        }
        self.frames.push(image.into_raw());
        Ok(())
    }
}

fn reduce(mode: usize, values: &mut [f32]) -> f32 {
    match mode {
        1 => {
            values.sort_unstable_by(f32::total_cmp);
            let n = values.len();
            if n % 2 == 0 { (values[n / 2 - 1] + values[n / 2]) * 0.5 } else { values[n / 2] }
        }
        2 => values.iter().copied().fold(f32::MIN, f32::max),
        3 => values.iter().copied().fold(f32::MAX, f32::min),
        4 => {
            let mut kept = values.to_vec();
            for _ in 0..5 {
                if kept.len() < 2 { break; }
                let mean = kept.iter().sum::<f32>() / kept.len() as f32;
                let variance = kept.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / kept.len() as f32;
                let limit = 2.0 * variance.sqrt();
                if limit <= f32::EPSILON { break; }
                let next: Vec<f32> = kept.iter().copied().filter(|v| (*v - mean).abs() <= limit).collect();
                if next.is_empty() || next.len() == kept.len() { break; }
                kept = next;
            }
            if kept.is_empty() { values.iter().sum::<f32>() / values.len() as f32 }
            else { kept.iter().sum::<f32>() / kept.len() as f32 }
        }
        _ => values.iter().sum::<f32>() / values.len() as f32,
    }
}

fn stack_frames(set: &FrameSet, mode: usize) -> anyhow::Result<Vec<u8>> {
    anyhow::ensure!(set.frames.len() >= 2, "Pilih minimal dua foto.");
    let len = (set.width as usize).checked_mul(set.height as usize)
        .and_then(|v| v.checked_mul(3)).ok_or_else(|| anyhow::anyhow!("Resolusi gambar terlalu besar"))?;
    let mut output = vec![0u8; len];
    output.par_iter_mut().enumerate().for_each_init(
        || vec![0.0f32; set.frames.len()],
        |scratch, (index, pixel)| {
            for (i, frame) in set.frames.iter().enumerate() {
                scratch[i] = frame[index] as f32;
            }
            *pixel = reduce(mode, scratch).round().clamp(0.0, 255.0) as u8;
        },
    );
    Ok(output)
}

fn show_status(weak: slint::Weak<MainWindow>, message: String, busy: bool) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = weak.upgrade() {
            ui.set_status(message.into());
            ui.set_busy(busy);
        }
    });
}

fn run_app() -> anyhow::Result<()> {
    let ui = MainWindow::new()?;
    let frames = Arc::new(Mutex::new(FrameSet::new()));

    let weak = ui.as_weak();
    let frames_for_picker = frames.clone();
    ui.on_add_image(move || {
        let weak = weak.clone();
        let frames = frames_for_picker.clone();
        let result = FileDialog::new().pick_image(move |picked| {
            let outcome = picked
                .map_err(|e| e.to_string())
                .and_then(|maybe| maybe.ok_or_else(|| "Pemilihan dibatalkan.".to_string()))
                .and_then(|file| file.into_local_file().map_err(|e| e.to_string()))
                .and_then(|local| {
                    let mut guard = frames.lock().map_err(|_| "Frame list terkunci".to_string())?;
                    guard.add_path(local.path()).map_err(|e| e.to_string())?;
                    Ok(guard.frames.len())
                });
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    match outcome {
                        Ok(count) => {
                            ui.set_image_count(count as i32);
                            ui.set_status(format!("{count} foto siap diproses.").into());
                        }
                        Err(error) if error == "Pemilihan dibatalkan." => {}
                        Err(error) => ui.set_status(format!("Gagal membuka foto: {error}").into()),
                    }
                }
            });
        });
        if let Err(error) = result {
            if let Some(ui) = weak.upgrade() {
                ui.set_status(format!("Picker tidak dapat dibuka: {error}").into());
            }
        }
    });

    let weak = ui.as_weak();
    let frames_for_stack = frames.clone();
    ui.on_start_stack(move || {
        let snapshot = match frames_for_stack.lock() {
            Ok(guard) => guard.clone(),
            Err(_) => {
                if let Some(ui) = weak.upgrade() { ui.set_status("Gagal mengakses daftar foto.".into()); }
                return;
            }
        };
        let mode = weak.upgrade().map(|ui| ui.get_mode_index() as usize).unwrap_or(0);
        if let Some(ui) = weak.upgrade() {
            ui.set_busy(true);
            ui.set_status("Stacking berjalan. Mohon tunggu...".into());
        }
        let weak_worker = weak.clone();
        std::thread::spawn(move || {
            let result = stack_frames(&snapshot, mode).and_then(|bytes| {
                let image = RgbImage::from_raw(snapshot.width, snapshot.height, bytes)
                    .ok_or_else(|| anyhow::anyhow!("Buffer hasil tidak valid"))?;
                let mut encoded = Cursor::new(Vec::new());
                image.write_to(&mut encoded, ImageFormat::Png)?;
                Ok(encoded.into_inner())
            });
            match result {
                Ok(bytes) => {
                    let weak_save = weak_worker.clone();
                    let _ = FileDialog::new()
                        .set_file_name("FrameStack.png")
                        .set_mime_type("image/png")
                        .save_data(bytes, move |saved| {
                            let message = match saved {
                                Ok(Some(file)) => format!("Selesai. Hasil disimpan: {}", file.display_name().unwrap_or("FrameStack.png")),
                                Ok(None) => "Stacking selesai, ekspor dibatalkan.".to_string(),
                                Err(error) => format!("Stacking selesai, gagal menyimpan: {error}"),
                            };
                            show_status(weak_save, message, false);
                        });
                }
                Err(error) => show_status(weak_worker, format!("Stacking gagal: {error}"), false),
            }
        });
    });

    ui.run()?;
    Ok(())
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: slint::android::AndroidApp) {
    slint::android::init(app).expect("Slint Android backend init failed");
    if let Err(error) = run_app() {
        eprintln!("FrameStack error: {error:#}");
    }
}

#[cfg(not(target_os = "android"))]
fn main() {
    if let Err(error) = run_app() {
        eprintln!("FrameStack error: {error:#}");
    }
}

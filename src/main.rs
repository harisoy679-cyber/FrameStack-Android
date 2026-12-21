use anyhow::{bail, Result};
use clap::Parser;
use framestack::align::AlignMode;
use framestack::output::{to_display, OutputParams};
use framestack::pipeline::{self, Event, Settings};
use framestack::stack::{Mode, StackParams};
use framestack::io::{self, OutputFormat};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

#[derive(Parser)]
#[command(
    name = "framestack",
    version,
    about = "Tumpuk banyak foto: alignment otomatis, RAW, dark/flat/bias, berbagai mode blending",
    long_about = None
)]
struct Cli {
    /// Light frames (file atau folder). Kosongkan untuk membuka GUI.
    inputs: Vec<PathBuf>,

    /// File output (format mengikuti ekstensi: .png, .tif/.tiff, .jpg/.jpeg)
    #[arg(short, long, default_value = "stacked.png")]
    output: PathBuf,

    /// Format output; menggantikan ekstensi pada --output (png, tiff, jpeg)
    #[arg(short = 'f', long, value_enum)]
    format: Option<OutputFormat>,

    /// Mode blending
    #[arg(short, long, value_enum, default_value_t = Mode::Mean)]
    mode: Mode,

    /// Dark frame (file atau folder, boleh diulang)
    #[arg(long = "dark")]
    darks: Vec<PathBuf>,

    /// Flat frame (file atau folder, boleh diulang)
    #[arg(long = "flat")]
    flats: Vec<PathBuf>,

    /// Bias/offset frame (file atau folder, boleh diulang)
    #[arg(long = "bias")]
    biases: Vec<PathBuf>,

    /// Alignment otomatis
    #[arg(short, long, value_enum, default_value_t = AlignMode::Translate)]
    align: AlignMode,

    /// Rotasi maksimum yang dicari (derajat) pada --align rotate
    #[arg(long, default_value_t = 5.0)]
    max_rotation: f32,

    /// Indeks frame referensi (mulai dari 0)
    #[arg(long, default_value_t = 0)]
    reference: usize,

    /// Lewati frame dengan keyakinan alignment di bawah nilai ini
    #[arg(long, default_value_t = 0.01)]
    min_confidence: f32,

    /// Sigma clipping: batas bawah (kali sigma)
    #[arg(long, default_value_t = 2.5)]
    kappa_low: f32,

    /// Sigma clipping: batas atas (kali sigma)
    #[arg(long, default_value_t = 2.5)]
    kappa_high: f32,

    /// Sigma clipping: jumlah iterasi maksimum
    #[arg(long, default_value_t = 5)]
    iterations: usize,

    /// Min/max rejection: jumlah nilai dibuang di tiap ujung
    #[arg(long, default_value_t = 1)]
    trim: usize,

    /// Trails: faktor peredam riwayat per frame (1.0 = lighten biasa)
    #[arg(long, default_value_t = 0.9)]
    decay: f32,

    /// Auto-stretch hasil (berguna untuk astrofotografi/RAW linear)
    #[arg(long)]
    stretch: bool,

    /// Gamma output (default: 2.2 untuk RAW, 1.0 untuk lainnya)
    #[arg(long)]
    gamma: Option<f32>,

    /// Kedalaman bit output (16 hanya untuk PNG/TIFF)
    #[arg(long, default_value_t = 8, value_parser = clap::value_parser!(u8).range(8..=16))]
    bits: u8,

    /// Ubah ukuran frame yang berbeda mengikuti frame referensi
    #[arg(long)]
    resize: bool,

    /// Jangan terapkan white balance kamera pada file RAW
    #[arg(long)]
    no_wb: bool,

    /// Mode pratinjau cepat: proses dengan sisi terpanjang sekitar N piksel
    #[arg(long, value_name = "N")]
    preview: Option<usize>,

    /// Buka antarmuka grafis
    #[arg(long)]
    gui: bool,
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    if cli.gui || cli.inputs.is_empty() {
        #[cfg(feature = "gui")]
        {
            return framestack::gui::run().map_err(|e| anyhow::anyhow!("GUI error: {e}"));
        }
        #[cfg(not(feature = "gui"))]
        {
            bail!("Tidak ada input. Build ini tanpa GUI; jalankan dengan --help.");
        }
    }

    let out_path = io::resolve_output(&cli.output, cli.format)?;
    let out_format = OutputFormat::from_path(&out_path);
    let mut bits = if cli.bits > 8 { 16 } else { 8 };
    if bits == 16 && out_format == Some(OutputFormat::Jpeg) {
        eprintln!("Catatan: JPEG hanya mendukung 8-bit; memakai 8-bit.");
        bits = 8;
    }
    let settings = Settings {
        lights: cli.inputs,
        darks: cli.darks,
        flats: cli.flats,
        biases: cli.biases,
        align: cli.align,
        max_rotation: cli.max_rotation,
        reference: cli.reference,
        min_confidence: cli.min_confidence,
        stack: StackParams {
            mode: cli.mode,
            kappa_low: cli.kappa_low,
            kappa_high: cli.kappa_high,
            iterations: cli.iterations,
            trim: cli.trim,
            decay: cli.decay,
        },
        output: OutputParams { stretch: cli.stretch, gamma: cli.gamma, bits },
        resize: cli.resize,
        use_wb: !cli.no_wb,
        preview_max: cli.preview,
    };

    let cancel = AtomicBool::new(false);
    let outcome = pipeline::run(&settings, &cancel, &|e| {
        if let Event::Log(m) = e {
            eprintln!("{m}");
        }
    })?;
    if outcome.used == 0 {
        bail!("semua frame dilewati");
    }
    let display = to_display(&outcome.frame, &settings.output, outcome.any_raw);
    io::save(&out_path, &display, settings.output.bits)?;
    eprintln!(
        "Selesai: {} frame dipakai, {} dilewati -> {}",
        outcome.used,
        outcome.skipped,
        out_path.display()
    );
    Ok(())
}

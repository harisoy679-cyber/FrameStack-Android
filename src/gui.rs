//! Graphical interface (egui). Works on desktop and Android (touch friendly, responsive).

use crate::align::AlignMode;
use crate::io;
use crate::output::{to_display, OutputParams};
use crate::pipeline::{self, Event, Settings};
use crate::stack::{Mode, StackParams};
use eframe::egui;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;

enum Msg {
    Log(String),
    Progress(usize, usize),
    Done { rgb: Vec<u8>, w: usize, h: usize, info: String },
    Failed(String),
}

struct Light {
    path: PathBuf,
    enabled: bool,
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum Target {
    Lights,
    Darks,
    Flats,
    Bias,
}

impl Target {
    fn label(&self) -> &'static str {
        match self {
            Target::Lights => "Light",
            Target::Darks => "Dark",
            Target::Flats => "Flat",
            Target::Bias => "Bias",
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum Tab {
    Photos,
    Settings,
    Result,
}

/// Built-in file browser (no native dialogs, so it also works on Android).
struct Browser {
    target: Target,
    dir: PathBuf,
    // (path, is_directory, supported_image)
    entries: Vec<(PathBuf, bool, bool)>,
    selected: HashSet<PathBuf>,
    error: Option<String>,
}

impl Browser {
    fn new(target: Target, dir: PathBuf) -> Self {
        let mut b = Browser { target, dir, entries: vec![], selected: HashSet::new(), error: None };
        b.refresh();
        b
    }

    fn go(&mut self, dir: PathBuf) {
        self.dir = dir;
        self.selected.clear();
        self.refresh();
    }

    fn refresh(&mut self) {
        self.entries.clear();
        self.error = None;
        match std::fs::read_dir(&self.dir) {
            Ok(rd) => {
                for entry in rd {
                    let e = match entry {
                        Ok(e) => e,
                        Err(err) => {
                            self.error = Some(format!("Sebagian isi folder gagal dibaca: {err}"));
                            continue;
                        }
                    };
                    let p = e.path();
                    let name = e.file_name().to_string_lossy().into_owned();
                    if name.starts_with('.') {
                        continue;
                    }
                    if p.is_dir() {
                        self.entries.push((p, true, false));
                    } else if p.is_file() {
                        // Keep unsupported files visible so an empty browser cannot
                        // hide an extension mismatch from the user.
                        self.entries.push((p.clone(), false, io::is_supported(&p)));
                    }
                }
                self.entries.sort_by(|a, b| {
                    b.1.cmp(&a.1)
                        .then_with(|| b.2.cmp(&a.2))
                        .then_with(|| a.0.cmp(&b.0))
                });
            }
            Err(e) => {
                self.error = Some(format!(
                    "Tidak bisa membuka folder ({}). Di Android, izinkan akses Foto/Media untuk aplikasi ini di Pengaturan.",
                    e
                ));
            }
        }
    }
}

struct App {
    lights: Vec<Light>,
    darks: Vec<PathBuf>,
    flats: Vec<PathBuf>,
    biases: Vec<PathBuf>,

    align: AlignMode,
    max_rotation: f32,
    reference: usize, // 1-based in UI
    min_confidence: f32,
    stack: StackParams,
    stretch: bool,
    auto_gamma: bool,
    gamma: f32,
    sixteen_bit: bool,
    resize: bool,
    use_wb: bool,
    preview_size: usize,
    output_path: String,
    output_tiff: bool,

    roots: Vec<(String, PathBuf)>,
    browser: Option<Browser>,
    tab: Tab,

    texture: Option<egui::TextureHandle>,
    log: Vec<String>,
    progress: (usize, usize),
    busy: bool,
    status: String,
    cancel: Arc<AtomicBool>,
    rx: Option<Receiver<Msg>>,
    styled: bool,
}

fn short(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string())
}

fn default_roots(start: &Path) -> Vec<(String, PathBuf)> {
    let mut v: Vec<(String, PathBuf)> = vec![("Folder aplikasi".into(), start.to_path_buf())];
    let candidates: Vec<(&str, PathBuf)> = if cfg!(target_os = "android") {
        vec![
            ("DCIM", PathBuf::from("/storage/emulated/0/DCIM")),
            ("Pictures", PathBuf::from("/storage/emulated/0/Pictures")),
            ("Download", PathBuf::from("/storage/emulated/0/Download")),
            ("Penyimpanan", PathBuf::from("/storage/emulated/0")),
        ]
    } else {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from);
        match home {
            Some(h) => vec![
                ("Home", h.clone()),
                ("Pictures", h.join("Pictures")),
                ("Downloads", h.join("Downloads")),
            ],
            None => vec![],
        }
    };
    for (n, p) in candidates {
        // On Android, keep standard media roots even before the user grants
        // broad file access; checking is_dir() here can hide them permanently
        // while scoped storage is still blocking the initial probe.
        if cfg!(target_os = "android") || p.is_dir() {
            v.push((n.to_string(), p));
        }
    }
    v
}

impl App {
    fn new(start_dir: PathBuf) -> Self {
        // Save Android results to the shared Pictures directory so they are
        // visible in Gallery and other photo apps, not inside app-private data.
        let output = if cfg!(target_os = "android") {
            PathBuf::from("/storage/emulated/0/Pictures/FrameStack/FrameStack_Stacked.png")
        } else {
            start_dir.join("stacked.png")
        }
        .display()
        .to_string();
        App {
            lights: vec![],
            darks: vec![],
            flats: vec![],
            biases: vec![],
            align: AlignMode::Translate,
            max_rotation: 5.0,
            reference: 1,
            min_confidence: 0.01,
            stack: StackParams::default(),
            // Linear astro stacks need a display stretch by default; without it they often look black.
            stretch: true,
            auto_gamma: true,
            gamma: 2.2,
            sixteen_bit: false,
            resize: false,
            use_wb: true,
            preview_size: if cfg!(target_os = "android") { 800 } else { 1000 },
            output_path: output,
            output_tiff: false,
            roots: default_roots(&start_dir),
            browser: None,
            tab: Tab::Photos,
            texture: None,
            log: vec![],
            progress: (0, 1),
            busy: false,
            status: "Tambahkan light frame, lalu tekan Preview atau Stack.".into(),
            cancel: Arc::new(AtomicBool::new(false)),
            rx: None,
            styled: false,
        }
    }

    fn open_browser(&mut self, target: Target) {
        let dir = self.roots.get(1).or(self.roots.first()).map(|r| r.1.clone()).unwrap_or_else(|| PathBuf::from("."));
        self.browser = Some(Browser::new(target, dir));
    }

    fn add_to(&mut self, target: Target, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            self.status = "Tidak ada file yang dipilih.".into();
            return;
        }

        let files = match io::expand_paths(&paths) {
            Ok(files) => files,
            Err(e) => {
                self.status = format!("Gagal menambahkan frame: {e:#}");
                return;
            }
        };

        let mut added = 0usize;
        for path in files {
            if !io::is_supported(&path) || !path.is_file() {
                continue;
            }
            match target {
                Target::Lights => {
                    if !self.lights.iter().any(|item| item.path == path) {
                        self.lights.push(Light { path, enabled: true });
                        added += 1;
                    }
                }
                Target::Darks => {
                    if !self.darks.contains(&path) {
                        self.darks.push(path);
                        added += 1;
                    }
                }
                Target::Flats => {
                    if !self.flats.contains(&path) {
                        self.flats.push(path);
                        added += 1;
                    }
                }
                Target::Bias => {
                    if !self.biases.contains(&path) {
                        self.biases.push(path);
                        added += 1;
                    }
                }
            }
        }

        let total = match target {
            Target::Lights => self.lights.len(),
            Target::Darks => self.darks.len(),
            Target::Flats => self.flats.len(),
            Target::Bias => self.biases.len(),
        };
        self.status = if added > 0 {
            format!("{added} frame {} berhasil ditambahkan. Total: {total}.", target.label())
        } else {
            format!("Tidak ada frame baru yang ditambahkan. Pastikan file DNG/RAW/JPEG berada di folder yang dibuka dan belum ditambahkan.")
        };
    }

    fn settings(&self, preview: bool) -> Settings {
        Settings {
            lights: self.lights.iter().filter(|l| l.enabled).map(|l| l.path.clone()).collect(),
            darks: self.darks.clone(),
            flats: self.flats.clone(),
            biases: self.biases.clone(),
            align: self.align,
            max_rotation: self.max_rotation,
            reference: self.reference.saturating_sub(1),
            min_confidence: self.min_confidence,
            stack: self.stack.clone(),
            output: OutputParams {
                stretch: self.stretch,
                gamma: if self.auto_gamma { None } else { Some(self.gamma) },
                bits: if self.sixteen_bit { 16 } else { 8 },
            },
            resize: self.resize,
            use_wb: self.use_wb,
            preview_max: if preview { Some(self.preview_size) } else { None },
        }
    }

    fn start(&mut self, ctx: &egui::Context, preview: bool) {
        if self.busy {
            return;
        }
        let settings = self.settings(preview);
        if settings.lights.is_empty() {
            self.status = "Belum ada light frame yang aktif.".into();
            return;
        }
        let out_path = PathBuf::from(self.output_path.trim());
        if !preview && out_path.as_os_str().is_empty() {
            self.status = "Isi nama file output.".into();
            return;
        }
        let (tx, rx) = channel::<Msg>();
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = cancel.clone();
        self.rx = Some(rx);
        self.busy = true;
        self.log.clear();
        self.progress = (0, 1);
        self.status = if preview { "Membuat pratinjau…".into() } else { "Menumpuk…".into() };

        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let tx2 = tx.clone();
            let ctx2 = ctx.clone();
            let report = move |e: Event| {
                let _ = match e {
                    Event::Log(m) => tx2.send(Msg::Log(m)),
                    Event::Progress { done, total } => tx2.send(Msg::Progress(done, total)),
                };
                ctx2.request_repaint();
            };
            let result = (|| -> anyhow::Result<Msg> {
                let out = pipeline::run(&settings, &cancel, &report)?;
                let disp = to_display(&out.frame, &settings.output, out.any_raw);
                let mut info = format!("{} frame dipakai, {} dilewati", out.used, out.skipped);
                if !preview {
                    if let Some(parent) = out_path.parent() {
                        if !parent.as_os_str().is_empty() {
                            let _ = std::fs::create_dir_all(parent);
                        }
                    }
                    io::save(&out_path, &disp, settings.output.bits)?;
                    info.push_str(&format!(" → disimpan ke {}", out_path.display()));
                }
                let f = disp.w.max(disp.h).div_ceil(1600).max(1);
                let small = disp.downscale(f);
                Ok(Msg::Done { rgb: io::to_rgb8(&small.data), w: small.w, h: small.h, info })
            })();
            let _ = tx.send(match result {
                Ok(m) => m,
                Err(e) => Msg::Failed(e.to_string()),
            });
            ctx.request_repaint();
        });
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let mut finished = false;
        if let Some(rx) = &self.rx {
            while let Ok(m) = rx.try_recv() {
                match m {
                    Msg::Log(s) => self.log.push(s),
                    Msg::Progress(d, t) => self.progress = (d, t),
                    Msg::Done { rgb, w, h, info } => {
                        let img = egui::ColorImage::from_rgb([w, h], &rgb);
                        self.texture = Some(ctx.load_texture("result", img, egui::TextureOptions::LINEAR));
                        self.status = format!("Selesai: {}", info);
                        self.tab = Tab::Result;
                        finished = true;
                    }
                    Msg::Failed(e) => {
                        self.status = format!("Gagal: {}", e);
                        finished = true;
                    }
                }
            }
        }
        if finished {
            self.busy = false;
            self.rx = None;
        }
    }

    // ---------------------------------------------------------------- UI parts

    fn ui_list(&mut self, ui: &mut egui::Ui, target: Target) {
        let count = match target {
            Target::Lights => self.lights.len(),
            Target::Darks => self.darks.len(),
            Target::Flats => self.flats.len(),
            Target::Bias => self.biases.len(),
        };
        let title = format!("{} ({})", target.label(), count);
        let body = |this: &mut App, ui: &mut egui::Ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button("➕ Tambah…").clicked() {
                    this.open_browser(target);
                }
                if ui.button("Kosongkan").clicked() {
                    match target {
                        Target::Lights => this.lights.clear(),
                        Target::Darks => this.darks.clear(),
                        Target::Flats => this.flats.clear(),
                        Target::Bias => this.biases.clear(),
                    }
                }
            });
            let mut remove = None;
            match target {
                Target::Lights => {
                    for (i, l) in this.lights.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut l.enabled, "");
                            if ui.button("✕").clicked() {
                                remove = Some(i);
                            }
                            ui.label(format!("{}. {}", i + 1, short(&l.path)));
                        });
                    }
                    if let Some(i) = remove {
                        this.lights.remove(i);
                    }
                }
                _ => {
                    let list = match target {
                        Target::Darks => &mut this.darks,
                        Target::Flats => &mut this.flats,
                        _ => &mut this.biases,
                    };
                    for (i, p) in list.iter().enumerate() {
                        ui.horizontal(|ui| {
                            if ui.button("✕").clicked() {
                                remove = Some(i);
                            }
                            let name = if p.is_dir() { format!("📁 {}", short(p)) } else { short(p) };
                            ui.label(name);
                        });
                    }
                    if let Some(i) = remove {
                        list.remove(i);
                    }
                }
            }
        };
        if target == Target::Lights {
            ui.strong(title);
            body(self, ui);
        } else {
            egui::CollapsingHeader::new(title).id_salt(target.label()).show(ui, |ui| body(self, ui));
        }
    }

    fn ui_inputs(&mut self, ui: &mut egui::Ui) {
        self.ui_list(ui, Target::Lights);
        ui.separator();
        ui.strong("Kalibrasi (opsional)");
        self.ui_list(ui, Target::Darks);
        self.ui_list(ui, Target::Flats);
        self.ui_list(ui, Target::Bias);
    }

    fn ui_settings(&mut self, ui: &mut egui::Ui) {
        ui.strong("Alignment");
        egui::ComboBox::from_id_salt("align").selected_text(self.align.label()).show_ui(ui, |ui| {
            for m in AlignMode::ALL {
                ui.selectable_value(&mut self.align, m, m.label());
            }
        });
        if self.align == AlignMode::Rotate {
            ui.add(egui::Slider::new(&mut self.max_rotation, 0.5..=15.0).text("rotasi maks (°)"));
        }
        if self.align != AlignMode::None {
            ui.add(egui::Slider::new(&mut self.min_confidence, 0.0..=0.2).text("keyakinan min"));
        }
        let n = self.lights.iter().filter(|l| l.enabled).count().max(1);
        ui.horizontal(|ui| {
            ui.label("Frame referensi:");
            ui.add(egui::DragValue::new(&mut self.reference).range(1..=n));
        });

        ui.separator();
        ui.strong("Blending");
        egui::ComboBox::from_id_salt("mode").selected_text(self.stack.mode.label()).show_ui(ui, |ui| {
            for m in Mode::ALL {
                ui.selectable_value(&mut self.stack.mode, m, m.label());
            }
        });
        match self.stack.mode {
            Mode::Sigma => {
                ui.add(egui::Slider::new(&mut self.stack.kappa_low, 0.5..=5.0).text("kappa bawah"));
                ui.add(egui::Slider::new(&mut self.stack.kappa_high, 0.5..=5.0).text("kappa atas"));
                ui.add(egui::Slider::new(&mut self.stack.iterations, 1..=10).text("iterasi"));
            }
            Mode::Minmax => {
                ui.add(egui::Slider::new(&mut self.stack.trim, 1..=10).text("buang tiap ujung"));
            }
            Mode::Trails => {
                ui.add(egui::Slider::new(&mut self.stack.decay, 0.5..=1.0).text("peredam riwayat"));
            }
            _ => {}
        }

        ui.separator();
        ui.strong("Output");
        ui.checkbox(&mut self.stretch, "Auto-stretch");
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.auto_gamma, "Gamma otomatis");
            if !self.auto_gamma {
                ui.add(egui::Slider::new(&mut self.gamma, 0.5..=3.0));
            }
        });
        ui.horizontal(|ui| {
            ui.label("Format file:");
            let previous = self.output_tiff;
            egui::ComboBox::from_id_salt("output_format")
                .selected_text(if self.output_tiff { "TIFF (.tif)" } else { "PNG (.png)" })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.output_tiff, false, "PNG (.png)");
                    ui.selectable_value(&mut self.output_tiff, true, "TIFF (.tif)");
                });
            if previous != self.output_tiff {
                let mut path = PathBuf::from(self.output_path.trim());
                path.set_extension(if self.output_tiff { "tif" } else { "png" });
                self.output_path = path.display().to_string();
            }
        });
        ui.checkbox(&mut self.sixteen_bit, "16-bit (PNG/TIFF)");
        ui.checkbox(&mut self.use_wb, "White balance kamera (RAW)");
        ui.checkbox(&mut self.resize, "Samakan ukuran frame berbeda");
        ui.add(egui::Slider::new(&mut self.preview_size, 300..=2000).text("ukuran pratinjau"));
        ui.label("File output:");
        let output_edit = ui.add(egui::TextEdit::singleline(&mut self.output_path).desired_width(f32::INFINITY));
        if output_edit.changed() {
            match Path::new(self.output_path.trim())
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
                .as_deref()
            {
                Some("tif") | Some("tiff") => self.output_tiff = true,
                Some("png") => self.output_tiff = false,
                _ => {}
            }
        }
    }

    fn ui_actions(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(!self.busy, |ui| {
                if ui.button("👁 Preview").clicked() {
                    self.start(ctx, true);
                }
                if ui.button("▶ Stack & simpan").clicked() {
                    self.start(ctx, false);
                }
            });
            if self.busy && ui.button("⏹ Batal").clicked() {
                self.cancel.store(true, Ordering::Relaxed);
            }
        });
    }

    fn ui_result(&mut self, ui: &mut egui::Ui) {
        if let Some(tex) = &self.texture {
            let avail = ui.available_size();
            let size = tex.size_vec2();
            let scale = (avail.x / size.x).min(avail.y / size.y).max(0.01);
            ui.centered_and_justified(|ui| {
                ui.image((tex.id(), size * scale));
            });
        } else {
            ui.centered_and_justified(|ui| {
                ui.label("Hasil akan tampil di sini.");
            });
        }
    }

    fn ui_browser(&mut self, ui: &mut egui::Ui) {
        let Some(mut b) = self.browser.take() else { return };
        let mut close = false;
        let mut add: Vec<PathBuf> = vec![];
        let mut goto: Option<PathBuf> = None;

        ui.strong(format!("Tambah {}", b.target.label()));
        ui.horizontal_wrapped(|ui| {
            for (name, p) in &self.roots {
                if ui.button(name).clicked() {
                    goto = Some(p.clone());
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            if ui.button("⬆ Naik").clicked() {
                if let Some(parent) = b.dir.parent() {
                    goto = Some(parent.to_path_buf());
                }
            }
            ui.label(b.dir.display().to_string());
        });
        if let Some(e) = &b.error {
            ui.colored_label(egui::Color32::LIGHT_RED, e);
        }
        let folder_count = b.entries.iter().filter(|entry| entry.1).count();
        let supported_count = b.entries.iter().filter(|entry| !entry.1 && entry.2).count();
        let other_count = b.entries.iter().filter(|entry| !entry.1 && !entry.2).count();
        ui.small(format!(
            "Folder: {folder_count} · Gambar didukung: {supported_count} · File format lain: {other_count}"
        ));
        if b.entries.is_empty() && b.error.is_none() {
            ui.colored_label(
                egui::Color32::YELLOW,
                "Folder terbaca tetapi tidak ada isi yang terlihat. Periksa izin akses penyimpanan Android.",
            );
        }
        ui.separator();
        let avail = (ui.available_height() - 60.0).max(120.0);
        egui::ScrollArea::vertical().max_height(avail).auto_shrink([false, false]).show(ui, |ui| {
            let entries = b.entries.clone();
            for (p, is_dir, supported) in entries {
                if is_dir {
                    if ui.button(format!("📁 {}", short(&p))).clicked() {
                        goto = Some(p.clone());
                    }
                } else if supported {
                    let mut sel = b.selected.contains(&p);
                    if ui.checkbox(&mut sel, short(&p)).changed() {
                        if sel {
                            b.selected.insert(p.clone());
                        } else {
                            b.selected.remove(&p);
                        }
                    }
                } else {
                    ui.add_enabled(
                        false,
                        egui::Checkbox::new(&mut false, format!("{}  · format belum didukung", short(&p))),
                    );
                }
            }
        });
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            if ui.button("Pilih semua file").clicked() {
                for (p, is_dir, supported) in &b.entries {
                    if !is_dir && *supported {
                        b.selected.insert(p.clone());
                    }
                }
            }
            if ui.button(format!("Tambah terpilih ({})", b.selected.len())).clicked() && !b.selected.is_empty() {
                let mut v: Vec<PathBuf> = b.selected.iter().cloned().collect();
                v.sort();
                add = v;
                close = true;
            }
            if ui.button("Tambah folder ini").clicked() {
                add = vec![b.dir.clone()];
                close = true;
            }
            if ui.button("Tutup").clicked() {
                close = true;
            }
        });

        let target = b.target;
        if let Some(d) = goto {
            b.go(d);
        }
        if !add.is_empty() {
            self.add_to(target, add);
        }
        if !close {
            self.browser = Some(b);
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.styled {
            self.styled = true;
            if cfg!(target_os = "android") {
                ctx.set_zoom_factor(1.25);
                ctx.style_mut(|s| {
                    s.spacing.interact_size.y = 34.0;
                    s.spacing.button_padding = egui::vec2(10.0, 6.0);
                    s.spacing.item_spacing = egui::vec2(8.0, 8.0);
                });
            }
        }
        self.poll(ctx);

        // Desktop drag & drop -> light frames.
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        if !dropped.is_empty() {
            self.add_to(Target::Lights, dropped.into_iter().filter(|p| p.is_dir() || io::is_supported(p)).collect());
        }

        let narrow = ctx.screen_rect().width() < 820.0;

        egui::TopBottomPanel::bottom("bottom").show(ctx, |ui| {
            ui.add_space(4.0);
            self.ui_actions(ui, ctx);
            let frac = self.progress.0 as f32 / self.progress.1.max(1) as f32;
            ui.add(egui::ProgressBar::new(frac).show_percentage());
            ui.label(&self.status);
            if !narrow {
                egui::ScrollArea::vertical().stick_to_bottom(true).max_height(70.0).show(ui, |ui| {
                    for l in &self.log {
                        ui.monospace(l);
                    }
                });
            } else if let Some(l) = self.log.last() {
                ui.small(l);
            }
        });

        if narrow {
            egui::TopBottomPanel::top("tabs").show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.tab, Tab::Photos, "📷 Foto");
                    ui.selectable_value(&mut self.tab, Tab::Settings, "⚙ Pengaturan");
                    ui.selectable_value(&mut self.tab, Tab::Result, "🖼 Hasil");
                });
            });
            egui::CentralPanel::default().show(ctx, |ui| {
                if self.browser.is_some() {
                    self.ui_browser(ui);
                    return;
                }
                match self.tab {
                    Tab::Photos => {
                        egui::ScrollArea::vertical().show(ui, |ui| self.ui_inputs(ui));
                    }
                    Tab::Settings => {
                        egui::ScrollArea::vertical().show(ui, |ui| self.ui_settings(ui));
                    }
                    Tab::Result => self.ui_result(ui),
                }
            });
        } else {
            egui::SidePanel::left("controls").default_width(340.0).min_width(280.0).show(ctx, |ui| {
                ui.heading("FrameStack");
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.tab, Tab::Photos, "📷 Frame");
                    ui.selectable_value(&mut self.tab, Tab::Settings, "⚙ Proses");
                });
                ui.separator();
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    match self.tab {
                        Tab::Photos => self.ui_inputs(ui),
                        Tab::Settings => self.ui_settings(ui),
                        Tab::Result => self.ui_settings(ui),
                    }
                });
            });
            egui::CentralPanel::default().show(ctx, |ui| {
                if self.browser.is_some() {
                    self.ui_browser(ui);
                } else if self.tab == Tab::Result {
                    self.ui_result(ui);
                } else {
                    self.ui_result(ui);
                }
            });
        }
    }
}

/// Desktop entry point.
#[cfg(not(target_os = "android"))]
pub fn run() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([1200.0, 780.0]).with_drag_and_drop(true),
        ..Default::default()
    };
    let start = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    eframe::run_native("framestack", options, Box::new(move |_cc| Ok(Box::new(App::new(start)))))
}

/// Android entry point (called from `android_main`).
#[cfg(target_os = "android")]
pub fn run_android(app: android_activity::AndroidApp) -> eframe::Result<()> {
    let options = eframe::NativeOptions { android_app: Some(app.clone()), ..Default::default() };
    let start = app
        .external_data_path()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("/storage/emulated/0/Pictures"));
    eframe::run_native("framestack", options, Box::new(move |_cc| Ok(Box::new(App::new(start)))))
}

/// Request Android access required by the path-based image browser.
/// Android's scoped photo permission does not grant arbitrary filesystem access
/// to DNG/RAW/JPEG files in user folders, so guide the user to the app-specific
/// "All files access" setting on Android 11+.
#[cfg(target_os = "android")]
pub fn request_storage_permission() {
    use jni::objects::{JObject, JString, JValue};
    let ctx = ndk_context::android_context();
    let Ok(vm) = (unsafe { jni::JavaVM::from_raw(ctx.vm().cast()) }) else { return };
    let Ok(mut env) = vm.attach_current_thread() else { return };
    let activity = unsafe { JObject::from_raw(ctx.context().cast()) };

    let sdk = env
        .get_static_field("android/os/Build$VERSION", "SDK_INT", "I")
        .and_then(|v| v.i())
        .unwrap_or(0);

    if sdk >= 30 {
        let allowed = env
            .call_static_method(
                "android/os/Environment",
                "isExternalStorageManager",
                "()Z",
                &[],
            )
            .and_then(|v| v.z())
            .unwrap_or(false);
        if !allowed {
            let _ = (|| -> jni::errors::Result<()> {
                let intent = env.new_object("android/content/Intent", "()V", &[])?;
                let action: JString = env.new_string("android.settings.MANAGE_APP_ALL_FILES_ACCESS_PERMISSION")?;
                env.call_method(
                    &intent,
                    "setAction",
                    "(Ljava/lang/String;)Landroid/content/Intent;",
                    &[JValue::Object(&action)],
                )?;
                let package = env
                    .call_method(&activity, "getPackageName", "()Ljava/lang/String;", &[])?
                    .l()?;
                let uri_class = env.find_class("android/net/Uri")?;
                let package_text = env.call_method(&package, "toString", "()Ljava/lang/String;", &[])?.l()?;
                let package_text_value = env.get_string(&JString::from(package_text))?.to_string_lossy().into_owned();
                let uri_text = env.new_string(format!("package:{package_text_value}"))?;
                let uri = env
                    .call_static_method(
                        uri_class,
                        "parse",
                        "(Ljava/lang/String;)Landroid/net/Uri;",
                        &[JValue::Object(&uri_text)],
                    )?
                    .l()?;
                env.call_method(
                    &intent,
                    "setData",
                    "(Landroid/net/Uri;)Landroid/content/Intent;",
                    &[JValue::Object(&uri)],
                )?;
                env.call_method(
                    &activity,
                    "startActivity",
                    "(Landroid/content/Intent;)V",
                    &[JValue::Object(&intent)],
                )?;
                Ok(())
            })();
        }
    } else {
        let permissions = ["android.permission.READ_EXTERNAL_STORAGE"];
        let _ = (|| -> jni::errors::Result<()> {
            let string_class = env.find_class("java/lang/String")?;
            let arr = env.new_object_array(1, string_class, JObject::null())?;
            let value = env.new_string(permissions[0])?;
            env.set_object_array_element(&arr, 0, value)?;
            let arr_obj: JObject = arr.into();
            env.call_method(
                &activity,
                "requestPermissions",
                "([Ljava/lang/String;I)V",
                &[JValue::Object(&arr_obj), JValue::Int(1)],
            )?;
            Ok(())
        })();
    }
}

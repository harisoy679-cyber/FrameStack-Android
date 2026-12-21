# framestack

Image stacker written in Rust: CLI, desktop GUI and Android app.

## Fitur

- **Alignment otomatis**: translasi (phase correlation, sub-piksel) dan translasi + rotasi.
- **RAW** (DNG, CR2, NEF, ARW, ORF, RAF, RW2, PEF, ... tidak termasuk CR3), demosaic bilinear, white balance kamera.
- **Kalibrasi**: dark, flat, bias (master median).
- **Blending**: mean, median, lighten, darken, sigma clipping, min/max rejection, sum, trails (lighten dengan peredam).
- **Output**: auto-stretch, gamma; PNG dan TIFF menyimpan RGB 8/16-bit asli, JPEG 8-bit. Ekstensi `.tif`/`.tiff` memilih encoder TIFF secara eksplisit.
- **Preview** cepat (CLI `--preview N`, tombol Preview di GUI).
- **GUI** responsif: layout ponsel (tab) dan desktop (panel samping), file browser bawaan.

## CLI

```
framestack foto/ --dark darks/ --flat flats/ -a rotate -m sigma --stretch --bits 16 -o hasil.tif
framestack foto/ --format tiff --bits 16 -o hasil
framestack            # tanpa argumen: membuka GUI
```

## Build desktop

```
cargo build --release                                   # CLI + GUI + RAW
cargo build --release --no-default-features --features gui   # tanpa RAW (tanpa dependensi LGPL)
```

## Build Android (APK)

Prasyarat: Android SDK + NDK, target Rust `aarch64-linux-android`, dan `cargo-apk`.

```
rustup target add aarch64-linux-android
cargo install cargo-apk --locked
export ANDROID_HOME=/path/ke/Android/Sdk
export ANDROID_NDK_ROOT=$ANDROID_HOME/ndk/<versi>
cargo apk build --release --lib
```

APK ada di `target/release/apk/`. Workflow GitHub Actions (`.github/workflows/ci.yml`) membangunnya otomatis.

Catatan Android:
- Saat pertama dibuka, aplikasi meminta izin membaca foto. Jika folder DCIM/Pictures kosong, izinkan manual di
  Pengaturan > Aplikasi > framestack > Izin.
- Folder default hasil Android: `Pictures/FrameStack/`. Hasil TIFF disimpan sebagai TIFF asli, bukan PNG yang hanya diganti ekstensi.
- Memori: setiap frame disimpan 16-bit RGB di RAM (foto 12 MP ≈ 72 MB/frame). Gunakan Preview atau
  jumlah frame lebih sedikit pada ponsel dengan RAM kecil.

## Legal

Kode di repo ini ditulis dari nol (algoritma umum: phase correlation, sigma clipping, dsb.) dan berlisensi MIT.
Proyek ini tidak menyalin kode, aset, ikon, atau nama dari aplikasi lain.
Dependensi pihak ketiga ada di `THIRD_PARTY_NOTICES.md`; perhatikan bahwa fitur `raw` memakai
`rawloader` (LGPL-2.1).

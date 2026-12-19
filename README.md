# FrameStack Android

FrameStack is a native Android astrophotography stacking app written entirely in Rust.

## Technology
- Rust image-processing engine using Rayon
- Slint UI with its Android NativeActivity backend
- Android system photo picker and document export through robius-file-picker
- Android ARM64 build through cargo-apk2

## Current Android functionality
- Import images one at a time from the Android photo picker (repeat to add more)
- Mean, Median, Maximum, Minimum and Sigma Clipping stacking
- Parallel per-channel pixel processing
- Export the stacked result as PNG through Android's save dialog

All processing is performed locally on the device.

## Supported input formats
JPEG, PNG and TIFF, subject to the image decoder's supported variants. All selected images must have identical dimensions. Automatic star alignment, calibration frames, RAW/DNG decoding and 16-bit output are not implemented yet.

## Build Android APK

Install Rust, Android SDK/NDK, Java 17 and cargo-apk2, then:

```sh
rustup target add aarch64-linux-android
cargo install cargo-apk2
cargo apk2 build --target aarch64-linux-android --lib --release
```

The APK is generated in `target/release/apk/`.

## License
MIT (see LICENSE). Slint's own licensing terms also apply to the Slint dependency.

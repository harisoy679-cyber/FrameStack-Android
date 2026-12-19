# Third-party notices

framestack's own source code is MIT-licensed (see `LICENSE`). It depends on
open-source crates that keep their own licenses. Run `cargo license` or
`cargo about` to regenerate the full list for a release.

## Needs attention

### rawloader — LGPL-2.1 (optional feature `raw`, enabled by default)

Camera RAW decoding uses [rawloader](https://github.com/pedrocr/rawloader),
licensed under the GNU LGPL v2.1. A binary built with the `raw` feature
statically links this library, so when you distribute such a binary you must:

- keep the LGPL notice and a copy of the LGPL-2.1 text with the binary,
- make the complete corresponding source of this project available (it is, if
  you publish this repository) so users can modify rawloader and relink,
- not forbid modification or reverse engineering for debugging such changes.

If you do not want these obligations, build without RAW support:

    cargo build --release --no-default-features --features gui

### egui default fonts

`egui` ships fonts under their own licences (`epaint_default_fonts`:
OFL-1.1 and Ubuntu Font Licence 1.0, plus MIT/Apache-2.0 parts). Their notices
must accompany binary distributions; they are included in the egui source
packages on crates.io.

## Other dependencies (permissive)

The remaining dependencies (image, rayon, rustfft, clap, anyhow, eframe/egui,
winit, android-activity, jni, ndk-context, and their transitive crates) are
licensed under MIT, Apache-2.0, Zlib, ISC, BSL-1.0, CC0-1.0 or Unicode-3.0.
MIT/Apache/Zlib/ISC/BSL require keeping their copyright notices in
distributions; Apache-2.0 additionally requires a copy of the licence text.

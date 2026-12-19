# framestack

Image stacker berbasis Rust: menggabungkan banyak foto menjadi satu gambar
untuk mengurangi noise, menghapus objek bergerak, atau membuat star trails.

## Build

```
cargo build --release
```

## Pemakaian

```
framestack foto1.jpg foto2.jpg foto3.jpg -m median -o hasil.png
```

| Opsi | Keterangan |
|------|------------|
| `-m, --mode` | `mean`, `median`, `max`, `min`, `sigma` (default `mean`) |
| `-o, --output` | File output, format mengikuti ekstensi (default `stacked.png`) |
| `--kappa` | Ambang sigma untuk mode `sigma` (default `2.0`) |
| `--resize` | Samakan ukuran semua gambar dengan gambar pertama |

## Mode

- **mean**: rata-rata, mengurangi noise.
- **median**: membuang objek bergerak dan hot pixel.
- **max**: piksel paling terang, cocok untuk star trails.
- **min**: piksel paling gelap.
- **sigma**: rata-rata dengan membuang outlier (kappa-sigma clipping).

## Catatan

Belum ada alignment otomatis, jadi gunakan foto dari tripod.
Input harus berukuran sama, atau gunakan `--resize`.

## Lisensi

MIT

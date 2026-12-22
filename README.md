# flac2x

[![CI](https://github.com/ozeddine/flac2x/actions/workflows/ci.yml/badge.svg)](https://github.com/ozeddine/flac2x/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/ozeddine/flac2x)](https://github.com/ozeddine/flac2x/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

A parallel FLAC transcoder, hi-res downsampler, and `.torrent` builder written in Rust.

It ships as a single ~1.5 MB binary and needs only `ffmpeg` at runtime (no `flac`, `metaflac`, `lame`, `sox`, or `mktorrent`).

## Features

- **Several formats per decode**: one `ffmpeg` process per track encodes all requested formats, preserving tags and embedded cover art (the `opus` preset drops the art).
- **Parallel across albums**: tracks from all input albums share one thread pool, sized to the logical CPU count by default (`-j` to change).
- **Hi-res downsampling**: `flac16` converts sources above 16-bit or 48 kHz to 16-bit, taking 96/192 kHz to 48 kHz and 88.2/176.4 kHz to 44.1 kHz, with selectable dithering. Files already at 16-bit and 48 kHz or below are copied without re-encoding. `--force-44k` always targets 44.1 kHz.
- **Torrent creation**: optional, for any tracker, with parallel piece hashing, multiple trackers, and private/source flags.
- **TOML configuration**: custom encoder presets, folder naming templates, and named tracker profiles.
- **Safe writes**: audio and `.torrent` files are written to a temporary file and then renamed. Copies use reflinks where the filesystem supports them (e.g. APFS, Btrfs).

## Performance

Measured on an Apple M3 Pro (11 cores) across two full 16-bit / 44.1 kHz FLAC albums (38 tracks / 2h 25m 49s / 706.17 MB FLAC):

| Format | Wall Time | Throughput | Audio Size | % of FLAC | Notes |
| --- | ---: | ---: | ---: | ---: | --- |
| ALAC (`alac`) | 5.19 s | 1,686× realtime | 740.17 MB | 104.8% | Lossless (`-∞ dB` null vs FLAC) |
| V8 (`libmp3lame`) | 9.25 s | 946× realtime | 86.14 MB | 12.2% | VBR MP3 |
| V0 (`libmp3lame`) | 11.01 s | 795× realtime | 259.84 MB | 36.8% | VBR MP3 (`-49.76 dB` RMS vs FLAC) |
| V2 (`libmp3lame`) | 11.20 s | 781× realtime | 192.06 MB | 27.2% | VBR MP3 |
| AAC (`aac_at` 256k) | 11.57 s | 756× realtime | 281.61 MB | 39.9% | Apple AudioToolbox (`-49.01 dB` RMS vs FLAC) |
| Opus (`libopus` 192k) | 13.04 s | 671× realtime | 212.55 MB | 30.1% | VBR, bandwidth up to 20 kHz |
| 320 (`libmp3lame`) | 15.23 s | 574× realtime | 350.06 MB | 49.6% | CBR MP3 (`-52.75 dB` RMS vs FLAC) |
| All 5 (`v0,v2,v8,320,alac`) | 41.82 s | — | 1,628.26 MB | — | 190 output files, each source decoded once |
| All 7 (`v0,v2,v8,320,alac,aac,opus`) | 61.32 s | — | 2,122.42 MB | — | 266 output files, each source decoded once |

## Spectral Quality

120 dB Blackman-Harris spectrograms of a sample 16-bit / 44.1 kHz stereo track, comparing the original FLAC with the MP3 presets:

| Original FLAC (16-bit / 44.1 kHz) | MP3 320 CBR (`-f 320`) |
| :---: | :---: |
| ![Original FLAC spectrogram](docs/images/flac.png) | ![MP3 320 spectrogram](docs/images/320.png) |
| Full spectrum up to 22.05 kHz | Shelf at ~20.5 kHz |

| MP3 V0 VBR (`-f v0`) | MP3 V8 VBR (`-f v8`) |
| :---: | :---: |
| ![MP3 V0 spectrogram](docs/images/v0.png) | ![MP3 V8 spectrogram](docs/images/v8.png) |
| ~19.5–20 kHz shelf (~37% of FLAC) | ~15.4 kHz shelf (~12% of FLAC) |

## Requirements

`ffmpeg` on `PATH`, built with the encoders your presets use: `libmp3lame` for MP3 and `libopus` for Opus. For AAC, `flac2x` picks the first available of `aac_at`, `libfdk_aac`, and `aac`. Run `flac2x --list-presets` to see what your build supports.

## Installation

### Prebuilt Binaries (macOS & Linux)

Download the tarball for your platform from [GitHub Releases](https://github.com/ozeddine/flac2x/releases), extract it, and move `flac2x` onto your `PATH` (and optionally `flac2x.1` into your manpath):

```bash
tar -xzf flac2x-v0.1.0-<target>.tar.gz
sudo install -m 755 flac2x /usr/local/bin/flac2x
sudo install -m 644 flac2x.1 /usr/local/share/man/man1/flac2x.1
```

### Cargo

```bash
cargo install --git https://github.com/ozeddine/flac2x
```

### Build from Source

```bash
git clone https://github.com/ozeddine/flac2x.git
cd flac2x
cargo build --release
./target/release/flac2x --list-presets
man ./flac2x.1
```

## Usage

```bash
# Transcode to MP3 V0 and Opus 192k
flac2x -f v0,opus -o ~/Music/Transcodes "Artist - Album [FLAC]"

# Downsample 24-bit/96 kHz FLAC to 16-bit/48 kHz FLAC + MP3 V0
flac2x -f flac16,v0 -o ~/out "Artist - Album [24-96 FLAC]"

# Force 44.1 kHz with Shibata dithering
flac2x -f flac16 --force-44k --dither shibata -o ~/out "Artist - Album [24-96 FLAC]"

# Transcode and build private torrents
flac2x -f v0,320 -o ~/tor -t "https://tracker.example/announce" --private --source MYT "Album"

# Preview planned actions without writing anything
flac2x -f flac16,v0,opus --dry-run "Album [FLAC]"

# Show built-in + custom presets and detected ffmpeg encoders/resampler
flac2x --list-presets
```

Built-in presets: `v0`, `320`, `v2`, `v8`, `opus`, `aac`, `alac`, `flac16`, `flac`.

## Configuration

Write a commented starter config to `~/.config/flac2x/config.toml` (or `$XDG_CONFIG_HOME/flac2x/config.toml`):

```bash
flac2x --init-config
```

Example custom preset and tracker profile:

```toml
[defaults]
dither = "triangular"
force_44k = false
skip_dots = true

[presets.opus128]
ext = "opus"
label = "Opus-128"
codec = "libopus"
args = ["-b:a", "128k", "-vbr", "on"]
copy_artwork = false

[trackers.mytracker]
announce = ["https://tracker.example/announce"]
private = true
source = "MYT"
```

Then run:

```bash
flac2x -f v0,opus128 --tracker-profile mytracker -o ~/out "Album [FLAC]"
```

## License

[MIT](LICENSE)

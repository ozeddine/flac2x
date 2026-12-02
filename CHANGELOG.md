# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.0] - 2026-12-02

### Added
- Parallel multi-format FLAC transcoding across a global `rayon` work-stealing thread pool.
- Single-pass multi-output `ffmpeg` pipeline (decodes each FLAC once per track and fans out to all requested formats simultaneously).
- Built-in presets: `v0`, `320`, `v2`, `v8`, `opus`, `aac` (auto-selecting `aac_at` → `libfdk_aac` → `aac`), `alac`, `flac16`, and `flac`.
- Native RFC 9639 FLAC `STREAMINFO` header parser (with ID3v2 prefix handling) for microsecond hi-res detection without spawning `metaflac` or `ffprobe`.
- Smart hi-res FLAC downsampling and dithering (`96/192 kHz → 48 kHz`, `88.2/176.4 kHz → 44.1 kHz`, optional `--force-44k`, configurable `--dither`, and zero-reencode direct reflink/copy for files already at 16-bit ≤48 kHz).
- Pure-Rust canonical BEP 3 `.torrent` builder with parallel SHA-1 piece hashing, tracker-agnostic multi-tracker support, `--private`, `--source`, `--piece-size`, `--no-date`, and `--original`.
- TOML configuration (`~/.config/flac2x/config.toml`) for custom encoder presets, folder naming templates, and named tracker profiles (`--init-config`, `--list-presets`).
- Atomic temporary-file writes and copy-on-write reflink extra-file copying (`--no-other`, `--no-log`, `--no-cue`, `--no-dots`).
- Unix manual page (`flac2x.1`).

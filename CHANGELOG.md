# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Fixed
- Refuse to run when an output folder is also an input folder. Previously `-f flac -w` could overwrite the source FLACs.
- Refuse to run when two outputs would share a folder, such as same-named albums or a `dir_template` without `{format}`. Previously files could be lost.
- Refuse to run when two torrents would have the same file name. Previously one silently replaced the other.
- Don't copy an extra file over a transcoded track of the same name, such as an `01.mp3` next to `01.flac`.
- `--overwrite` now replaces existing extra files instead of failing with "File exists". Extra files are also written atomically.

## [0.1.0] - 2026-12-02

### Added
- Parallel FLAC transcoding, with all tracks from all input albums sharing one thread pool.
- Multiple output formats per track from a single `ffmpeg` decode.
- Built-in presets: `v0`, `320`, `v2`, `v8`, `opus`, `aac` (first available of `aac_at`, `libfdk_aac`, `aac`), `alac`, `flac16`, and `flac`.
- Native FLAC `STREAMINFO` parser, including files with a leading ID3v2 tag.
- Hi-res downsampling to 16-bit (96/192 kHz to 48 kHz, 88.2/176.4 kHz to 44.1 kHz) with `--force-44k` and `--dither`. `flac16` copies files already at 16-bit and 48 kHz or below without re-encoding.
- `.torrent` creation with parallel SHA-1 piece hashing, multiple trackers, `--private`, `--source`, `--piece-size`, `--no-date`, and `--original`.
- TOML configuration for custom presets, folder naming templates, and tracker profiles, plus `--init-config` and `--list-presets`.
- Atomic writes for audio and `.torrent` files.
- Copying of non-audio files, using reflinks where supported, filtered by `--no-other`, `--no-log`, `--no-cue`, and `--no-dots`.
- Manual page (`flac2x.1`).

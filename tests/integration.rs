use std::fs;
use std::path::Path;
use std::process::Command;

use flac2x::flac::parse_flac_info;
use flac2x::torrent::{BValue, bencode_decode};
use sha1::{Digest, Sha1};
use tempfile::TempDir;

fn run_flac2x(args: &[&str], inputs: &[&Path]) {
    let output = Command::new(env!("CARGO_BIN_EXE_flac2x"))
        .args(args)
        .args(inputs)
        .output()
        .expect("failed to execute flac2x binary");
    assert!(
        output.status.success(),
        "flac2x failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Run flac2x expecting it to fail, and return its stderr.
fn run_flac2x_err(args: &[&str], inputs: &[&Path]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_flac2x"))
        .args(args)
        .args(inputs)
        .output()
        .expect("failed to execute flac2x binary");
    assert!(!output.status.success(), "flac2x unexpectedly succeeded");
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn generate_flac(path: &Path, sample_rate: u32, sample_fmt: &str, title: &str, artist: &str) {
    let status = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            &format!("sine=frequency=440:sample_rate={sample_rate}:duration=0.5"),
            "-ac",
            "2",
            "-sample_fmt",
            sample_fmt,
            "-metadata",
            &format!("TITLE={title}"),
            "-metadata",
            &format!("ARTIST={artist}"),
            "-metadata",
            "ALBUM=Test Album",
            "-metadata",
            "TRACKNUMBER=01",
            "-c:a",
            "flac",
        ])
        .arg(path)
        .status()
        .expect("failed to invoke ffmpeg to generate test fixture");
    assert!(
        status.success(),
        "ffmpeg failed generating {}",
        path.display()
    );
}

fn ffprobe_tags_and_rate(path: &Path) -> (u32, String) {
    let out = Command::new("ffprobe")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-show_entries",
            "stream=sample_rate:format_tags:stream_tags",
            "-of",
            "default=noprint_wrappers=1",
        ])
        .arg(path)
        .output()
        .expect("failed to invoke ffprobe");
    assert!(
        out.status.success(),
        "ffprobe failed on {}: {}",
        path.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let sr = text
        .lines()
        .find_map(|l| l.strip_prefix("sample_rate="))
        .and_then(|v| v.trim().parse::<u32>().ok())
        .unwrap_or_else(|| panic!("missing sample_rate in ffprobe output:\n{text}"));
    (sr, text)
}

fn verify_torrent_file(torrent_path: &Path, target_dir: &Path, expected_source: &str) {
    let raw = fs::read(torrent_path).expect("read torrent");
    let BValue::Dict(root) = bencode_decode(&raw).expect("decode torrent") else {
        panic!("torrent root is not dict");
    };
    let BValue::Dict(info) = root.get(&b"info"[..]).expect("missing info dict") else {
        panic!("info is not dict");
    };

    assert_eq!(info.get(&b"private"[..]), Some(&BValue::Int(1)));
    assert_eq!(
        info.get(&b"source"[..]),
        Some(&BValue::str_bytes(expected_source))
    );

    let BValue::Int(piece_len) = *info.get(&b"piece length"[..]).unwrap() else {
        panic!("piece length not int");
    };
    let BValue::Bytes(pieces) = info.get(&b"pieces"[..]).unwrap() else {
        panic!("pieces not bytes");
    };
    let BValue::List(files) = info.get(&b"files"[..]).unwrap() else {
        panic!("files not list");
    };

    // Reconstruct the concatenated file byte stream from disk and verify every SHA-1 piece.
    let mut stream = Vec::new();
    for item in files {
        let BValue::Dict(fd) = item else {
            panic!("file entry not dict");
        };
        let BValue::Int(len) = *fd.get(&b"length"[..]).unwrap() else {
            panic!("length not int");
        };
        let BValue::List(path_comps) = fd.get(&b"path"[..]).unwrap() else {
            panic!("path not list");
        };
        let mut p = target_dir.to_path_buf();
        for c in path_comps {
            let BValue::Bytes(b) = c else {
                panic!("path component not bytes");
            };
            p.push(std::str::from_utf8(b).unwrap());
        }
        let bytes = fs::read(&p).unwrap_or_else(|e| panic!("missing file {}: {e}", p.display()));
        assert_eq!(bytes.len() as i64, len);
        stream.extend_from_slice(&bytes);
    }

    let mut expected = Vec::new();
    for chunk in stream.chunks(piece_len as usize) {
        let digest: [u8; 20] = Sha1::digest(chunk).into();
        expected.extend_from_slice(&digest);
    }
    assert_eq!(pieces, &expected, "torrent piece hashes mismatch");
}

#[test]
fn end_to_end_multi_format_transcode_downsample_and_torrent() {
    let tmp = TempDir::new().unwrap();
    let cd_album = tmp.path().join("Artist - CD Album [FLAC]");
    let hires_album = tmp.path().join("Artist - HiRes Album [24-96 FLAC]");
    let out_dir = tmp.path().join("out");
    let tor_dir = tmp.path().join("torrents");

    fs::create_dir_all(&cd_album).unwrap();
    fs::create_dir_all(&hires_album).unwrap();

    // Tricky filename with $, %, quotes, spaces.
    let cd_track = cd_album.join("01 - $100% 'Test' Track.flac");
    generate_flac(&cd_track, 44_100, "s16", "CD Song", "Test Artist");
    fs::write(cd_album.join("cover.jpg"), b"fake-jpeg-data").unwrap();
    fs::write(cd_album.join("album.cue"), b"REM GENRE Electronic").unwrap();
    fs::write(cd_album.join("rip.log"), b"EAC log").unwrap();
    fs::write(cd_album.join(".DS_Store"), b"mac-junk").unwrap();

    let hires_track = hires_album.join("01 - HiRes Track.flac");
    generate_flac(&hires_track, 96_000, "s32", "HiRes Song", "HiRes Artist");

    // Sanity check input FLAC headers via native parser.
    let hr_info = parse_flac_info(&hires_track).unwrap();
    assert_eq!(hr_info.sample_rate, 96_000);
    assert_eq!(hr_info.bits_per_sample, 24);

    run_flac2x(
        &[
            "-f",
            "v0,320,opus,aac,alac,flac16",
            "-o",
            out_dir.to_str().unwrap(),
            "-O",
            tor_dir.to_str().unwrap(),
            "-t",
            "https://tracker.invalid/announce",
            "--private",
            "--source",
            "FLAC2X",
            "--no-log",
            "--no-dots",
            "--original",
            "--quiet",
        ],
        &[&cd_album, &hires_album],
    );

    // 1. Verify CD album outputs, extra-file filters, and byte-exact direct copy for flac16.
    let cd_v0_dir = out_dir.join("Artist - CD Album [V0]");
    let cd_flac16_dir = out_dir.join("Artist - CD Album [FLAC-16]");
    assert!(cd_v0_dir.join("01 - $100% 'Test' Track.mp3").exists());
    assert!(cd_v0_dir.join("cover.jpg").exists());
    assert!(cd_v0_dir.join("album.cue").exists());
    assert!(!cd_v0_dir.join("rip.log").exists());
    assert!(!cd_v0_dir.join(".DS_Store").exists());

    assert_eq!(
        fs::read(&cd_track).unwrap(),
        fs::read(cd_flac16_dir.join("01 - $100% 'Test' Track.flac")).unwrap(),
        "already-16bit/44.1kHz FLAC should be direct-copied without re-encoding"
    );

    // 2. Verify HiRes album smart downsampling: 24/96 -> 16/48 for flac16, 48kHz for v0.
    let hr_flac16 = out_dir.join("Artist - HiRes Album [24-96 FLAC-16]/01 - HiRes Track.flac");
    let hr_flac16_info = parse_flac_info(&hr_flac16).unwrap();
    assert_eq!(hr_flac16_info.bits_per_sample, 16);
    assert_eq!(hr_flac16_info.sample_rate, 48_000);

    let (v0_sr, v0_tags) = ffprobe_tags_and_rate(
        &out_dir.join("Artist - HiRes Album [24-96 V0]/01 - HiRes Track.mp3"),
    );
    assert_eq!(v0_sr, 48_000);
    assert!(v0_tags.contains("HiRes Song"));
    assert!(v0_tags.contains("HiRes Artist"));

    for (label, ext) in [
        ("320", "mp3"),
        ("Opus", "opus"),
        ("AAC", "m4a"),
        ("ALAC", "m4a"),
    ] {
        let path = out_dir.join(format!(
            "Artist - CD Album [{label}]/01 - $100% 'Test' Track.{ext}"
        ));
        let (_, tags) = ffprobe_tags_and_rate(&path);
        assert!(tags.contains("CD Song"), "missing title tag in {label}");
    }

    // 3. Verify torrents for transcoded outputs and original FLAC dirs.
    verify_torrent_file(
        &tor_dir.join("Artist - CD Album [V0].torrent"),
        &cd_v0_dir,
        "FLAC2X",
    );
    verify_torrent_file(
        &tor_dir.join("Artist - HiRes Album [24-96 FLAC-16].torrent"),
        &out_dir.join("Artist - HiRes Album [24-96 FLAC-16]"),
        "FLAC2X",
    );
    verify_torrent_file(
        &tor_dir.join("Artist - CD Album [FLAC].torrent"),
        &cd_album,
        "FLAC2X",
    );
}

#[test]
fn force_44k_and_custom_toml_config() {
    let tmp = TempDir::new().unwrap();
    let album = tmp.path().join("Solo - HiRes");
    let out_dir = tmp.path().join("out");
    fs::create_dir_all(&album).unwrap();

    let track = album.join("01.flac");
    generate_flac(&track, 96_000, "s32", "FortyFour", "Solo");

    let cfg_path = tmp.path().join("config.toml");
    fs::write(
        &cfg_path,
        r#"
[defaults]
dir_template = "{name} ({format})"

[presets.opus128]
ext = "opus"
label = "Opus-128"
codec = "libopus"
args = ["-b:a", "128k", "-vbr", "on"]
copy_artwork = false

[trackers.custom]
announce = ["https://custom.invalid/announce"]
private = true
source = "CUSTOM"
"#,
    )
    .unwrap();

    run_flac2x(
        &[
            "--config",
            cfg_path.to_str().unwrap(),
            "-f",
            "flac16,opus128",
            "--force-44k",
            "--dither",
            "shibata",
            "--tracker-profile",
            "custom",
            "-o",
            out_dir.to_str().unwrap(),
            "--quiet",
        ],
        &[&album],
    );

    let f16 = out_dir.join("Solo - HiRes (FLAC-16)/01.flac");
    let info = parse_flac_info(&f16).unwrap();
    assert_eq!(info.bits_per_sample, 16);
    assert_eq!(info.sample_rate, 44_100);

    assert!(out_dir.join("Solo - HiRes (Opus-128)/01.opus").exists());
    verify_torrent_file(
        &out_dir.join("Solo - HiRes (Opus-128).torrent"),
        &out_dir.join("Solo - HiRes (Opus-128)"),
        "CUSTOM",
    );
}

#[test]
fn refuses_to_write_into_an_input_folder() {
    let tmp = TempDir::new().unwrap();
    // The `flac` preset's label is "FLAC", so this album's output folder has the same name.
    let album = tmp.path().join("Album [FLAC]");
    fs::create_dir_all(&album).unwrap();
    let track = album.join("01.flac");
    generate_flac(&track, 96_000, "s32", "Source", "Artist");
    let original = fs::read(&track).unwrap();

    let out = tmp.path().to_str().unwrap();
    let stderr = run_flac2x_err(&["-f", "flac", "--downsample", "-w", "-o", out], &[&album]);

    assert!(stderr.contains("is also an input folder"), "{stderr}");
    assert!(fs::read(&track).unwrap() == original, "source was modified");
}

#[test]
fn refuses_outputs_that_share_a_folder() {
    let tmp = TempDir::new().unwrap();
    let first = tmp.path().join("a/Greatest Hits");
    let second = tmp.path().join("b/Greatest Hits");
    for album in [&first, &second] {
        fs::create_dir_all(album).unwrap();
        generate_flac(&album.join("01.flac"), 44_100, "s16", "Song", "Artist");
    }
    let out_dir = tmp.path().join("out");
    let out = out_dir.to_str().unwrap();

    let stderr = run_flac2x_err(&["-f", "flac16", "-o", out], &[&first, &second]);
    assert!(stderr.contains("more than one output"), "{stderr}");

    let cfg_path = tmp.path().join("config.toml");
    fs::write(&cfg_path, "[defaults]\ndir_template = \"{name}-x\"\n").unwrap();
    let cfg = cfg_path.to_str().unwrap();
    let stderr = run_flac2x_err(&["--config", cfg, "-f", "v0,320", "-o", out], &[&first]);
    assert!(stderr.contains("more than one output"), "{stderr}");

    assert!(!out_dir.exists(), "nothing should be written");
}

#[test]
fn refuses_torrents_that_share_a_name() {
    let tmp = TempDir::new().unwrap();
    let album = tmp.path().join("Album [FLAC]");
    fs::create_dir_all(&album).unwrap();
    generate_flac(&album.join("01.flac"), 44_100, "s16", "Song", "Artist");
    let out_dir = tmp.path().join("out");
    let out = out_dir.to_str().unwrap();

    // The original and the `flac` output are both called "Album [FLAC]".
    let args = ["-f", "flac", "--original", "-o", out];
    let tracker = ["-t", "https://tracker.invalid/announce"];
    let stderr = run_flac2x_err(&[&args[..], &tracker].concat(), &[&album]);
    assert!(stderr.contains("more than one torrent"), "{stderr}");
    assert!(!out_dir.exists(), "nothing should be written");

    // Without a tracker no torrents are created, so there is no conflict.
    run_flac2x(&args, &[&album]);
}

#[test]
fn extra_files_never_replace_transcoded_tracks() {
    let tmp = TempDir::new().unwrap();
    let album = tmp.path().join("Album");
    fs::create_dir_all(&album).unwrap();
    generate_flac(&album.join("01.flac"), 44_100, "s16", "Song", "Artist");
    fs::write(album.join("01.mp3"), b"old mp3").unwrap();
    let out_dir = tmp.path().join("out");

    let args = ["-f", "v0", "-w", "-o", out_dir.to_str().unwrap()];
    run_flac2x(&args, &[&album]);

    let (_, tags) = ffprobe_tags_and_rate(&out_dir.join("Album [V0]/01.mp3"));
    assert!(tags.contains("Song"));
}

#[test]
fn overwrite_replaces_existing_extra_files() {
    let tmp = TempDir::new().unwrap();
    let album = tmp.path().join("Album");
    fs::create_dir_all(&album).unwrap();
    generate_flac(&album.join("01.flac"), 44_100, "s16", "Song", "Artist");
    let cover = album.join("cover.jpg");
    let out_dir = tmp.path().join("out");
    let out = out_dir.to_str().unwrap();
    let copied = out_dir.join("Album [V0]/cover.jpg");

    fs::write(&cover, b"old").unwrap();
    run_flac2x(&["-f", "v0", "-o", out], &[&album]);
    fs::write(&cover, b"new").unwrap();

    run_flac2x(&["-f", "v0", "-o", out], &[&album]);
    assert_eq!(fs::read(&copied).unwrap(), b"old", "kept without -w");

    let tracker = "https://tracker.invalid/announce";
    run_flac2x(&["-f", "v0", "-w", "-t", tracker, "-o", out], &[&album]);
    assert_eq!(fs::read(&copied).unwrap(), b"new", "replaced with -w");
    assert!(out_dir.join("Album [V0].torrent").exists());
}

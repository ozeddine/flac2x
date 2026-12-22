use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use sha1::{Digest, Sha1};
use walkdir::WalkDir;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BValue {
    Int(i64),
    Bytes(Vec<u8>),
    List(Vec<BValue>),
    Dict(BTreeMap<Vec<u8>, BValue>),
}

impl BValue {
    pub fn str_bytes(s: impl AsRef<str>) -> Self {
        BValue::Bytes(s.as_ref().as_bytes().to_vec())
    }

    fn dict<'a>(entries: impl IntoIterator<Item = (&'a str, BValue)>) -> Self {
        BValue::Dict(
            entries
                .into_iter()
                .map(|(k, v)| (k.as_bytes().to_vec(), v))
                .collect(),
        )
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.encode_into(&mut out);
        out
    }

    fn encode_into(&self, out: &mut Vec<u8>) {
        match self {
            BValue::Int(n) => {
                out.push(b'i');
                out.extend_from_slice(n.to_string().as_bytes());
                out.push(b'e');
            }
            BValue::Bytes(b) => encode_bytes(b, out),
            BValue::List(items) => {
                out.push(b'l');
                for item in items {
                    item.encode_into(out);
                }
                out.push(b'e');
            }
            BValue::Dict(map) => {
                out.push(b'd');
                for (k, v) in map {
                    encode_bytes(k, out);
                    v.encode_into(out);
                }
                out.push(b'e');
            }
        }
    }
}

fn encode_bytes(bytes: &[u8], out: &mut Vec<u8>) {
    out.extend_from_slice(bytes.len().to_string().as_bytes());
    out.push(b':');
    out.extend_from_slice(bytes);
}

/// Minimal bencode decoder, public so the integration tests can verify generated torrents.
pub fn bencode_decode(input: &[u8]) -> Result<BValue> {
    let (val, rest) = decode_one(input)?;
    if !rest.is_empty() {
        bail!("trailing bytes in bencode stream ({} bytes)", rest.len());
    }
    Ok(val)
}

fn decode_one(input: &[u8]) -> Result<(BValue, &[u8])> {
    if input.is_empty() {
        bail!("unexpected end of bencode input");
    }
    match input[0] {
        b'i' => {
            let end = input
                .iter()
                .position(|&b| b == b'e')
                .context("unterminated bencode integer")?;
            let num_str = std::str::from_utf8(&input[1..end])?;
            let n: i64 = num_str.parse()?;
            Ok((BValue::Int(n), &input[end + 1..]))
        }
        b'l' => {
            let mut rest = &input[1..];
            let mut items = Vec::new();
            while !rest.starts_with(b"e") {
                let (v, next) = decode_one(rest)?;
                items.push(v);
                rest = next;
            }
            Ok((BValue::List(items), &rest[1..]))
        }
        b'd' => {
            let mut rest = &input[1..];
            let mut map = BTreeMap::new();
            while !rest.starts_with(b"e") {
                let (k, next) = decode_one(rest)?;
                let key = match k {
                    BValue::Bytes(b) => b,
                    _ => bail!("bencode dict key must be bytes"),
                };
                let (v, next2) = decode_one(next)?;
                map.insert(key, v);
                rest = next2;
            }
            Ok((BValue::Dict(map), &rest[1..]))
        }
        b'0'..=b'9' => {
            let colon = input
                .iter()
                .position(|&b| b == b':')
                .context("missing colon in bencode byte string")?;
            let len: usize = std::str::from_utf8(&input[..colon])?.parse()?;
            let start = colon + 1;
            let end = start + len;
            if end > input.len() {
                bail!("truncated bencode byte string");
            }
            Ok((BValue::Bytes(input[start..end].to_vec()), &input[end..]))
        }
        other => bail!("invalid bencode prefix byte: 0x{other:02x}"),
    }
}

#[derive(Debug, Clone)]
pub struct TorrentOptions {
    pub announce: Vec<String>,
    pub private: bool,
    pub source: Option<String>,
    pub no_date: bool,
    pub piece_size_kib: Option<u64>,
    pub created_by: String,
}

#[derive(Debug, Clone)]
pub struct TorrentSummary {
    pub torrent_path: PathBuf,
    pub piece_length: u64,
    pub num_pieces: usize,
    pub file_count: usize,
}

/// Choose a power-of-two piece length between 256 KiB and 16 MiB targeting <= 1500 pieces,
/// or validate an explicit user-supplied piece size in KiB.
fn choose_piece_length(total_size: u64, explicit_kib: Option<u64>) -> Result<u64> {
    if let Some(kib) = explicit_kib {
        if kib < 16 || !kib.is_power_of_two() {
            bail!("--piece-size must be a power of two >= 16 KiB (got {kib})");
        }
        return Ok(kib * 1024);
    }

    const MIN_PIECE: u64 = 256 * 1024;
    const MAX_PIECE: u64 = 16 * 1024 * 1024;
    let mut piece_len = MIN_PIECE;
    while piece_len < MAX_PIECE && total_size / piece_len > 1500 {
        piece_len *= 2;
    }
    Ok(piece_len)
}

struct FileEntry {
    rel_components: Vec<String>,
    abs_path: PathBuf,
    size: u64,
    /// Position of this file's first byte in the concatenated torrent stream.
    start_offset: u64,
}

impl FileEntry {
    fn end_offset(&self) -> u64 {
        self.start_offset + self.size
    }
}

/// List the files under `target_dir` in torrent order, along with their total size.
fn collect_entries(target_dir: &Path) -> Result<(Vec<FileEntry>, u64)> {
    let mut entries = Vec::new();
    for entry in WalkDir::new(target_dir).follow_links(true) {
        let entry = entry?;
        let is_temp = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.contains(".flac2x.tmp."));
        if !entry.file_type().is_file() || is_temp {
            continue;
        }
        let abs_path = entry.into_path();
        let rel_components = abs_path
            .strip_prefix(target_dir)?
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        let size = fs::metadata(&abs_path)?.len();
        entries.push(FileEntry {
            rel_components,
            abs_path,
            size,
            start_offset: 0, // assigned below, once the order is known
        });
    }

    if entries.is_empty() {
        bail!(
            "cannot create torrent for empty directory {}",
            target_dir.display()
        );
    }

    entries.sort_by(|a, b| a.rel_components.cmp(&b.rel_components));
    let mut total_size = 0;
    for entry in &mut entries {
        entry.start_offset = total_size;
        total_size += entry.size;
    }
    Ok((entries, total_size))
}

/// Hash all BitTorrent pieces in parallel across `rayon` threads.
/// Each piece hashes only the exact overlapping byte slices from the sorted file stream.
fn hash_pieces_parallel(entries: &[FileEntry], total_size: u64, piece_len: u64) -> Result<Vec<u8>> {
    let digests = (0..total_size.div_ceil(piece_len))
        .into_par_iter()
        .map(|piece_idx| {
            let piece_start = piece_idx * piece_len;
            let piece_end = (piece_start + piece_len).min(total_size);
            hash_range(entries, piece_start, piece_end)
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(digests.concat())
}

/// SHA-1 of bytes `start..end` of the concatenated file stream.
fn hash_range(entries: &[FileEntry], start: u64, end: u64) -> Result<[u8; 20]> {
    let mut hasher = Sha1::new();
    let mut buf = [0u8; 64 * 1024];
    let mut cursor = start;

    let first = entries.partition_point(|e| e.end_offset() <= start);
    for entry in entries[first..].iter().filter(|e| e.size > 0) {
        if cursor >= end {
            break;
        }
        let mut file = File::open(&entry.abs_path)
            .with_context(|| format!("failed to open {} for hashing", entry.abs_path.display()))?;
        file.seek(SeekFrom::Start(cursor - entry.start_offset))?;

        let slice_end = end.min(entry.end_offset());
        while cursor < slice_end {
            let chunk = (slice_end - cursor).min(buf.len() as u64) as usize;
            file.read_exact(&mut buf[..chunk])?;
            hasher.update(&buf[..chunk]);
            cursor += chunk as u64;
        }
    }
    Ok(hasher.finalize().into())
}

/// Build a multi-file torrent for the directory `target_dir`.
pub fn create_torrent(
    target_dir: &Path,
    output_torrent_path: &Path,
    opts: &TorrentOptions,
) -> Result<TorrentSummary> {
    if opts.announce.is_empty() {
        bail!("at least one tracker announce URL is required to build a torrent");
    }

    let (entries, total_size) = collect_entries(target_dir)?;
    let piece_length = choose_piece_length(total_size, opts.piece_size_kib)?;
    let pieces = hash_pieces_parallel(&entries, total_size, piece_length)?;
    let num_pieces = pieces.len() / 20;

    let name = target_dir
        .file_name()
        .and_then(|n| n.to_str())
        .with_context(|| format!("invalid target name: {}", target_dir.display()))?;

    let metainfo = build_metainfo(name, &entries, piece_length, pieces, opts);
    write_atomically(output_torrent_path, &metainfo.encode())?;

    Ok(TorrentSummary {
        torrent_path: output_torrent_path.to_path_buf(),
        piece_length,
        num_pieces,
        file_count: entries.len(),
    })
}

fn build_metainfo(
    name: &str,
    entries: &[FileEntry],
    piece_length: u64,
    pieces: Vec<u8>,
    opts: &TorrentOptions,
) -> BValue {
    let files = entries
        .iter()
        .map(|e| {
            let path = e.rel_components.iter().map(BValue::str_bytes).collect();
            BValue::dict([
                ("length", BValue::Int(e.size as i64)),
                ("path", BValue::List(path)),
            ])
        })
        .collect();

    let mut info = vec![
        ("name", BValue::str_bytes(name)),
        ("piece length", BValue::Int(piece_length as i64)),
        ("pieces", BValue::Bytes(pieces)),
        ("files", BValue::List(files)),
    ];
    if opts.private {
        info.push(("private", BValue::Int(1)));
    }
    if let Some(source) = &opts.source {
        info.push(("source", BValue::str_bytes(source)));
    }

    let mut root = vec![
        ("announce", BValue::str_bytes(&opts.announce[0])),
        ("created by", BValue::str_bytes(&opts.created_by)),
        ("info", BValue::dict(info)),
    ];
    if opts.announce.len() > 1 {
        let tiers = opts
            .announce
            .iter()
            .map(|url| BValue::List(vec![BValue::str_bytes(url)]))
            .collect();
        root.push(("announce-list", BValue::List(tiers)));
    }
    if !opts.no_date {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        root.push(("creation date", BValue::Int(now)));
    }
    BValue::dict(root)
}

fn write_atomically(path: &Path, contents: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_path = path.with_extension("torrent.flac2x.tmp");
    fs::write(&tmp_path, contents)
        .with_context(|| format!("failed to write {}", tmp_path.display()))?;
    fs::rename(&tmp_path, path).with_context(|| {
        format!(
            "failed to rename {} -> {}",
            tmp_path.display(),
            path.display()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn bencode_roundtrip_and_canonical_key_order() {
        let val = BValue::dict([
            ("z", BValue::Int(42)),
            ("a", BValue::str_bytes("hello")),
            (
                "m",
                BValue::List(vec![BValue::Int(-1), BValue::str_bytes("")]),
            ),
        ]);
        let encoded = val.encode();
        assert_eq!(encoded, b"d1:a5:hello1:mli-1e0:e1:zi42ee");
        assert_eq!(bencode_decode(&encoded).unwrap(), val);
    }

    #[test]
    fn parallel_piece_hashing_matches_sequential_stream() {
        let dir = TempDir::new().unwrap();
        let album = dir.path().join("Test Album");
        fs::create_dir_all(album.join("CD1")).unwrap();

        // Create multiple files that straddle piece boundaries (16 KiB pieces).
        let data1: Vec<u8> = (0..25_000u32).map(|i| (i % 251) as u8).collect();
        let data2: Vec<u8> = (0..10_000u32).map(|i| ((i * 7) % 251) as u8).collect();
        let data3: Vec<u8> = (0..40_000u32).map(|i| ((i * 13) % 251) as u8).collect();

        fs::write(album.join("01.bin"), &data1).unwrap();
        fs::write(album.join("CD1/02.bin"), &data2).unwrap();
        fs::write(album.join("CD1/03.bin"), &data3).unwrap();

        let torrent_path = dir.path().join("Test Album.torrent");
        let opts = TorrentOptions {
            announce: vec![
                "https://tracker1.invalid/announce".into(),
                "https://tracker2.invalid/announce".into(),
            ],
            private: true,
            source: Some("UNIT".into()),
            no_date: true,
            piece_size_kib: Some(16),
            created_by: "flac2x test".into(),
        };

        let summary = create_torrent(&album, &torrent_path, &opts).unwrap();
        assert_eq!(summary.file_count, 3);
        assert_eq!(summary.piece_length, 16 * 1024);

        // Compute reference sequential SHA-1 hashes.
        let concat = [data1, data2, data3].concat();

        let mut expected_pieces = Vec::new();
        for chunk in concat.chunks(16 * 1024) {
            let d: [u8; 20] = Sha1::digest(chunk).into();
            expected_pieces.extend_from_slice(&d);
        }

        let raw = fs::read(&torrent_path).unwrap();
        let parsed = bencode_decode(&raw).unwrap();
        let BValue::Dict(root) = parsed else {
            panic!("expected root dict");
        };
        assert!(!root.contains_key(&b"creation date"[..]));
        assert!(root.contains_key(&b"announce-list"[..]));

        let BValue::Dict(info) = root.get(&b"info"[..]).unwrap() else {
            panic!("expected info dict");
        };
        assert_eq!(info.get(&b"private"[..]), Some(&BValue::Int(1)));
        assert_eq!(info.get(&b"source"[..]), Some(&BValue::str_bytes("UNIT")));
        assert_eq!(
            info.get(&b"pieces"[..]),
            Some(&BValue::Bytes(expected_pieces))
        );
    }
}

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

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.encode_into(&mut out);
        out
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) {
        match self {
            BValue::Int(n) => {
                out.push(b'i');
                out.extend_from_slice(n.to_string().as_bytes());
                out.push(b'e');
            }
            BValue::Bytes(b) => {
                out.extend_from_slice(b.len().to_string().as_bytes());
                out.push(b':');
                out.extend_from_slice(b);
            }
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
                    out.extend_from_slice(k.len().to_string().as_bytes());
                    out.push(b':');
                    out.extend_from_slice(k);
                    v.encode_into(out);
                }
                out.push(b'e');
            }
        }
    }
}

/// Minimal bencode decoder (used for validation and tests).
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
    pub total_size: u64,
    pub piece_length: u64,
    pub num_pieces: usize,
    pub file_count: usize,
}

/// Choose a power-of-two piece length between 256 KiB and 16 MiB targeting <= 1500 pieces,
/// or validate an explicit user-supplied piece size in KiB.
pub fn choose_piece_length(total_size: u64, explicit_kib: Option<u64>) -> Result<u64> {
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

#[derive(Debug, Clone)]
struct FileEntry {
    rel_components: Vec<String>,
    abs_path: PathBuf,
    size: u64,
    start_offset: u64,
    end_offset: u64,
}

fn collect_entries(target: &Path) -> Result<(bool, Vec<FileEntry>, u64)> {
    if target.is_file() {
        let size = fs::metadata(target)?.len();
        let name = target
            .file_name()
            .and_then(|n| n.to_str())
            .context("invalid file name")?
            .to_string();
        return Ok((
            false,
            vec![FileEntry {
                rel_components: vec![name],
                abs_path: target.to_path_buf(),
                size,
                start_offset: 0,
                end_offset: size,
            }],
            size,
        ));
    }

    let mut raw = Vec::new();
    for entry in WalkDir::new(target).follow_links(true) {
        let entry = entry?;
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.into_path();
        if let Some(fname) = path.file_name().and_then(|s| s.to_str())
            && fname.contains(".flac2x.tmp.")
        {
            continue;
        }
        let rel = path.strip_prefix(target)?;
        let comps: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        let size = fs::metadata(&path)?.len();
        raw.push((comps, path, size));
    }

    raw.sort_by(|a, b| a.0.cmp(&b.0));
    if raw.is_empty() {
        bail!(
            "cannot create torrent for empty directory {}",
            target.display()
        );
    }

    let mut entries = Vec::with_capacity(raw.len());
    let mut offset = 0u64;
    for (rel_components, abs_path, size) in raw {
        let start_offset = offset;
        let end_offset = offset + size;
        offset = end_offset;
        entries.push(FileEntry {
            rel_components,
            abs_path,
            size,
            start_offset,
            end_offset,
        });
    }

    Ok((true, entries, offset))
}

/// Hash all BitTorrent pieces in parallel across `rayon` threads.
/// Each piece hashes only the exact overlapping byte slices from the sorted file stream.
fn hash_pieces_parallel(entries: &[FileEntry], total_size: u64, piece_len: u64) -> Result<Vec<u8>> {
    if total_size == 0 {
        return Ok(Vec::new());
    }

    let num_pieces = total_size.div_ceil(piece_len) as usize;
    let digests: Result<Vec<[u8; 20]>> = (0..num_pieces)
        .into_par_iter()
        .map(|piece_idx| {
            let piece_start = piece_idx as u64 * piece_len;
            let piece_end = (piece_start + piece_len).min(total_size);
            let mut hasher = Sha1::new();
            let mut buf = [0u8; 64 * 1024];

            // Binary-search the first file whose end_offset > piece_start.
            let mut idx = entries.partition_point(|f| f.end_offset <= piece_start);
            let mut cursor = piece_start;

            while cursor < piece_end && idx < entries.len() {
                let file_entry = &entries[idx];
                if file_entry.size == 0 {
                    idx += 1;
                    continue;
                }
                let file_offset = cursor - file_entry.start_offset;
                let to_read = (piece_end - cursor).min(file_entry.end_offset - cursor);

                let mut f = File::open(&file_entry.abs_path).with_context(|| {
                    format!(
                        "failed to open {} for hashing",
                        file_entry.abs_path.display()
                    )
                })?;
                if file_offset > 0 {
                    f.seek(SeekFrom::Start(file_offset))?;
                }

                let mut remaining = to_read as usize;
                while remaining > 0 {
                    let chunk = remaining.min(buf.len());
                    f.read_exact(&mut buf[..chunk])?;
                    hasher.update(&buf[..chunk]);
                    remaining -= chunk;
                }

                cursor += to_read;
                idx += 1;
            }

            let digest: [u8; 20] = hasher.finalize().into();
            Ok(digest)
        })
        .collect();

    let digests = digests?;
    let mut flat = Vec::with_capacity(digests.len() * 20);
    for d in digests {
        flat.extend_from_slice(&d);
    }
    Ok(flat)
}

pub fn create_torrent(
    target: &Path,
    output_torrent_path: &Path,
    opts: &TorrentOptions,
) -> Result<TorrentSummary> {
    if opts.announce.is_empty() {
        bail!("at least one tracker announce URL is required to build a torrent");
    }

    let (is_dir, entries, total_size) = collect_entries(target)?;
    let piece_length = choose_piece_length(total_size, opts.piece_size_kib)?;
    let pieces = hash_pieces_parallel(&entries, total_size, piece_length)?;
    let num_pieces = pieces.len() / 20;

    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .with_context(|| format!("invalid target name: {}", target.display()))?;

    let mut info = BTreeMap::new();
    info.insert(b"name".to_vec(), BValue::str_bytes(name));
    info.insert(b"piece length".to_vec(), BValue::Int(piece_length as i64));
    info.insert(b"pieces".to_vec(), BValue::Bytes(pieces));

    if is_dir {
        let files_list = entries
            .iter()
            .map(|e| {
                let mut fd = BTreeMap::new();
                fd.insert(b"length".to_vec(), BValue::Int(e.size as i64));
                fd.insert(
                    b"path".to_vec(),
                    BValue::List(e.rel_components.iter().map(BValue::str_bytes).collect()),
                );
                BValue::Dict(fd)
            })
            .collect();
        info.insert(b"files".to_vec(), BValue::List(files_list));
    } else {
        info.insert(b"length".to_vec(), BValue::Int(total_size as i64));
    }

    if opts.private {
        info.insert(b"private".to_vec(), BValue::Int(1));
    }
    if let Some(ref src) = opts.source {
        info.insert(b"source".to_vec(), BValue::str_bytes(src));
    }

    let mut root = BTreeMap::new();
    root.insert(b"announce".to_vec(), BValue::str_bytes(&opts.announce[0]));
    if opts.announce.len() > 1 {
        let tiers = opts
            .announce
            .iter()
            .map(|url| BValue::List(vec![BValue::str_bytes(url)]))
            .collect();
        root.insert(b"announce-list".to_vec(), BValue::List(tiers));
    }
    root.insert(b"created by".to_vec(), BValue::str_bytes(&opts.created_by));
    if !opts.no_date {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        root.insert(b"creation date".to_vec(), BValue::Int(now));
    }
    root.insert(b"info".to_vec(), BValue::Dict(info));

    let encoded = BValue::Dict(root).encode();

    if let Some(parent) = output_torrent_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_path = output_torrent_path.with_extension("torrent.flac2x.tmp");
    fs::write(&tmp_path, &encoded)
        .with_context(|| format!("failed to write {}", tmp_path.display()))?;
    fs::rename(&tmp_path, output_torrent_path).with_context(|| {
        format!(
            "failed to rename {} -> {}",
            tmp_path.display(),
            output_torrent_path.display()
        )
    })?;

    Ok(TorrentSummary {
        torrent_path: output_torrent_path.to_path_buf(),
        total_size,
        piece_length,
        num_pieces,
        file_count: entries.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn bencode_roundtrip_and_canonical_key_order() {
        let mut dict = BTreeMap::new();
        dict.insert(b"z".to_vec(), BValue::Int(42));
        dict.insert(b"a".to_vec(), BValue::str_bytes("hello"));
        dict.insert(
            b"m".to_vec(),
            BValue::List(vec![BValue::Int(-1), BValue::str_bytes("")]),
        );
        let val = BValue::Dict(dict);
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
        let mut concat = Vec::new();
        concat.extend_from_slice(&data1);
        concat.extend_from_slice(&data2);
        concat.extend_from_slice(&data3);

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

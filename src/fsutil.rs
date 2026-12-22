use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// Hidden sibling of `final_path` to write to before renaming. Keeps the extension, which
/// `ffmpeg` uses to pick the output format.
pub fn temp_output_path(final_path: &Path) -> PathBuf {
    let stem = final_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("out");
    let ext = final_path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("tmp");
    final_path.with_file_name(format!(".{stem}.flac2x.tmp.{ext}"))
}

/// Copy `src` to `dst` (reflink where supported) via a temporary file, replacing any existing `dst`.
pub fn copy_atomically(src: &Path, dst: &Path) -> Result<()> {
    let tmp = temp_output_path(dst);
    let _ = fs::remove_file(&tmp);
    reflink_copy::reflink_or_copy(src, &tmp)
        .with_context(|| format!("failed to copy {} -> {}", src.display(), dst.display()))?;
    fs::rename(&tmp, dst)
        .with_context(|| format!("failed to finalize {} -> {}", tmp.display(), dst.display()))
}

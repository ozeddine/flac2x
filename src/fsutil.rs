use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// Hidden sibling of `final_path` to write to before renaming. Keeps the extension, which
/// `ffmpeg` uses to pick the output format.
pub fn temp_output_path(final_path: &Path) -> PathBuf {
    // Built from the raw name so files copied in parallel never share a temporary path.
    let mut name = OsString::from(".");
    name.push(final_path.file_stem().unwrap_or_default());
    name.push(".flac2x.tmp.");
    name.push(final_path.extension().unwrap_or_default());
    final_path.with_file_name(name)
}

/// Copy `src` to `dst` (reflink where supported) via a temporary file, replacing any existing `dst`.
pub fn copy_atomically(src: &Path, dst: &Path) -> Result<()> {
    let tmp = temp_output_path(dst);
    let _ = fs::remove_file(&tmp);
    let result = reflink_copy::reflink_or_copy(src, &tmp)
        .with_context(|| format!("failed to copy {} -> {}", src.display(), dst.display()))
        .and_then(|_| {
            fs::rename(&tmp, dst).with_context(|| {
                format!("failed to finalize {} -> {}", tmp.display(), dst.display())
            })
        });
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_paths_keep_the_extension_and_stay_distinct() {
        let temp = |name| temp_output_path(&Path::new("dir").join(name));
        assert_eq!(temp("01.mp3"), Path::new("dir/.01.flac2x.tmp.mp3"));
        assert_ne!(temp("README"), temp("README.tmp"));
    }
}

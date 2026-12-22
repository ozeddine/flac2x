use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use walkdir::WalkDir;

use crate::config::Preset;
use crate::ffmpeg::TrackOutputTarget;
use crate::flac::{DownsampleOpts, FlacInfo, parse_flac_info};

#[derive(Debug, Clone, Copy)]
pub struct CopyFilter {
    pub copy_other: bool,
    pub skip_logs: bool,
    pub skip_cues: bool,
    pub skip_dots: bool,
}

#[derive(Debug, Clone)]
pub struct TrackJob {
    /// Index into `ExecutionPlan::albums`.
    pub album_id: usize,
    pub input_path: PathBuf,
    pub flac_info: FlacInfo,
    pub targets: Vec<TrackOutputTarget>,
}

#[derive(Debug, Clone)]
pub struct ExtraCopyJob {
    /// Index into `ExecutionPlan::albums`.
    pub album_id: usize,
    pub src: PathBuf,
    pub dst: PathBuf,
}

#[derive(Debug, Clone)]
pub struct AlbumPlan {
    pub input_dir: PathBuf,
    pub output_dirs: Vec<(String, PathBuf)>,
}

#[derive(Debug, Clone)]
pub struct ExecutionPlan {
    pub albums: Vec<AlbumPlan>,
    pub track_jobs: Vec<TrackJob>,
    pub extra_copies: Vec<ExtraCopyJob>,
}

impl ExecutionPlan {
    /// Refuse plans where two torrents would get the same file name, as each is named after its
    /// folder and they all go to one directory.
    pub fn check_torrent_names(&self, include_originals: bool) -> Result<()> {
        let mut seen = HashSet::new();
        for album in &self.albums {
            let original = include_originals.then_some(&album.input_dir);
            let outputs = album.output_dirs.iter().map(|(_, dir)| dir);
            for name in original
                .into_iter()
                .chain(outputs)
                .filter_map(|dir| dir.file_name())
            {
                if !seen.insert(path_key(Path::new(name))) {
                    bail!(
                        "more than one torrent would be named {}.torrent (create them in separate runs with different --torrent-dir folders)",
                        name.to_string_lossy()
                    );
                }
            }
        }
        Ok(())
    }
}

/// Generate the output directory name for a given input album basename and format label.
///
/// If `template` is provided, replaces `{name}` and `{format}`.
/// Otherwise, replaces the first case-insensitive occurrence of `FLAC` with `label`,
/// or appends ` [{label}]` if no `FLAC` token is present.
fn format_output_dirname(input_name: &str, label: &str, template: Option<&str>) -> String {
    if let Some(tmpl) = template {
        return tmpl
            .replace("{name}", input_name)
            .replace("{format}", label);
    }

    match input_name.to_ascii_lowercase().find("flac") {
        Some(pos) => format!("{}{label}{}", &input_name[..pos], &input_name[pos + 4..]),
        None => format!("{input_name} [{label}]"),
    }
}

fn is_flac_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("flac"))
}

fn should_copy_extra(rel_path: &Path, filter: &CopyFilter) -> bool {
    if !filter.copy_other {
        return false;
    }

    if filter.skip_dots
        && rel_path
            .components()
            .any(|c| c.as_os_str().to_string_lossy().starts_with('.'))
    {
        return false;
    }

    if let Some(ext) = rel_path.extension().and_then(|e| e.to_str()) {
        let lower = ext.to_ascii_lowercase();
        if matches!(lower.as_str(), "flac" | "m3u" | "m3u8") {
            return false;
        }
        if filter.skip_logs && lower == "log" {
            return false;
        }
        if filter.skip_cues && lower == "cue" {
            return false;
        }
    }

    true
}

/// Walk an album directory, returning its FLAC files (absolute paths) and the extra files
/// to copy (paths relative to `input_dir`), both sorted.
fn scan_album(input_dir: &Path, copy_filter: &CopyFilter) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    let mut flac_files = Vec::new();
    let mut extra_files = Vec::new();

    for entry in WalkDir::new(input_dir).follow_links(true) {
        let entry = entry.with_context(|| format!("error walking {}", input_dir.display()))?;
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.into_path();
        if is_flac_path(&path) {
            flac_files.push(path);
        } else {
            let rel = path.strip_prefix(input_dir).unwrap_or(&path);
            if should_copy_extra(rel, copy_filter) {
                extra_files.push(rel.to_path_buf());
            }
        }
    }

    flac_files.sort();
    extra_files.sort();
    Ok((flac_files, extra_files))
}

/// Key for comparing planned paths; macOS and Windows filesystems usually ignore case.
fn path_key(path: &Path) -> PathBuf {
    if cfg!(any(target_os = "macos", windows)) {
        path.to_string_lossy().to_lowercase().into()
    } else {
        path.to_path_buf()
    }
}

/// Refuse plans that would write into an album being read, which could overwrite its FLACs,
/// or that would write two outputs into the same folder.
fn check_output_dirs(albums: &[AlbumPlan]) -> Result<()> {
    let input_dirs: HashSet<&Path> = albums.iter().map(|a| a.input_dir.as_path()).collect();
    let mut seen = HashSet::new();
    for (format, out_dir) in albums.iter().flat_map(|a| &a.output_dirs) {
        // Input dirs are canonical, and an output dir that doesn't exist yet can't be one of them.
        if let Ok(resolved) = out_dir.canonicalize()
            && input_dirs.contains(resolved.as_path())
        {
            bail!(
                "output folder for `{format}` is also an input folder: {} (use a different --output or dir_template)",
                resolved.display()
            );
        }
        if !seen.insert(path_key(out_dir)) {
            bail!(
                "more than one output would be written to {} (run same-named albums separately with \
                 different --output folders, and include {{format}} in dir_template)",
                out_dir.display()
            );
        }
    }
    Ok(())
}

pub fn build_plan(
    inputs: &[PathBuf],
    formats: &[(String, Preset)],
    output_root: &Path,
    dir_template: Option<&str>,
    downsample_opts: &DownsampleOpts,
    copy_filter: &CopyFilter,
    ignore_empty: bool,
) -> Result<ExecutionPlan> {
    let mut albums = Vec::new();
    let mut track_jobs = Vec::new();
    let mut extra_copies = Vec::new();

    for raw_input in inputs {
        let input_dir = raw_input
            .canonicalize()
            .with_context(|| format!("input directory not found: {}", raw_input.display()))?;
        if !input_dir.is_dir() {
            bail!("input path is not a directory: {}", input_dir.display());
        }

        let input_basename = input_dir
            .file_name()
            .and_then(|n| n.to_str())
            .with_context(|| format!("invalid directory name: {}", input_dir.display()))?;

        let (flac_files, extra_files) = scan_album(&input_dir, copy_filter)?;
        if flac_files.is_empty() {
            if ignore_empty {
                continue;
            }
            bail!(
                "no .flac files found in {} (pass --ignore-empty to skip)",
                input_dir.display()
            );
        }

        let album_id = albums.len();
        let output_dirs: Vec<(String, PathBuf)> = formats
            .iter()
            .map(|(preset_name, preset)| {
                let dirname = format_output_dirname(input_basename, &preset.label, dir_template);
                (preset_name.clone(), output_root.join(dirname))
            })
            .collect();

        for input_path in flac_files {
            let flac_info = parse_flac_info(&input_path).with_context(|| {
                format!("failed to inspect FLAC header: {}", input_path.display())
            })?;
            let rel = input_path.strip_prefix(&input_dir).unwrap_or(&input_path);

            let targets: Vec<TrackOutputTarget> = formats
                .iter()
                .zip(&output_dirs)
                .map(|((preset_name, preset), (_, out_dir))| {
                    TrackOutputTarget::new(
                        preset_name.clone(),
                        preset.clone(),
                        out_dir.join(rel.with_extension(&preset.ext)),
                        &flac_info,
                        downsample_opts,
                    )
                })
                .collect();

            // `--original` without any formats only builds torrents.
            if !targets.is_empty() {
                track_jobs.push(TrackJob {
                    album_id,
                    input_path,
                    flac_info,
                    targets,
                });
            }
        }

        // An extra like `01.mp3` next to `01.flac` must not replace the transcoded track.
        let track_outputs: HashSet<PathBuf> = track_jobs
            .iter()
            .filter(|job| job.album_id == album_id)
            .flat_map(|job| &job.targets)
            .map(|target| path_key(&target.final_path))
            .collect();
        for rel in &extra_files {
            for (_, out_dir) in &output_dirs {
                let dst = out_dir.join(rel);
                if !track_outputs.contains(&path_key(&dst)) {
                    extra_copies.push(ExtraCopyJob {
                        album_id,
                        src: input_dir.join(rel),
                        dst,
                    });
                }
            }
        }

        albums.push(AlbumPlan {
            input_dir,
            output_dirs,
        });
    }

    check_output_dirs(&albums)?;

    Ok(ExecutionPlan {
        albums,
        track_jobs,
        extra_copies,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dirname_replaces_flac_case_insensitively_or_appends() {
        assert_eq!(
            format_output_dirname("Artist - Album [FLAC]", "V0", None),
            "Artist - Album [V0]"
        );
        assert_eq!(
            format_output_dirname("Artist - Album (flac)", "Opus", None),
            "Artist - Album (Opus)"
        );
        assert_eq!(
            format_output_dirname("Artist - Album", "320", None),
            "Artist - Album [320]"
        );
        assert_eq!(
            format_output_dirname("Artist - Album", "V0", Some("{name} ({format})")),
            "Artist - Album (V0)"
        );
    }

    #[test]
    fn copy_filter_handles_dots_logs_cues_and_playlists() {
        let filter = CopyFilter {
            copy_other: true,
            skip_logs: true,
            skip_cues: false,
            skip_dots: true,
        };

        assert!(should_copy_extra(Path::new("cover.jpg"), &filter));
        assert!(should_copy_extra(Path::new("Scans/booklet.png"), &filter));
        assert!(should_copy_extra(Path::new("album.cue"), &filter));
        assert!(!should_copy_extra(Path::new("rip.log"), &filter));
        assert!(!should_copy_extra(Path::new("RIP.LOG"), &filter));
        assert!(!should_copy_extra(Path::new(".DS_Store"), &filter));
        assert!(!should_copy_extra(Path::new(".hidden/cover.jpg"), &filter));
        assert!(!should_copy_extra(Path::new("01.flac"), &filter));
        assert!(!should_copy_extra(Path::new("album.m3u"), &filter));
        assert!(!should_copy_extra(Path::new("album.m3u8"), &filter));
    }
}

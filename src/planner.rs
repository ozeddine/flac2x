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
    pub album_id: usize,
    pub input_path: PathBuf,
    pub flac_info: FlacInfo,
    pub targets: Vec<TrackOutputTarget>,
}

#[derive(Debug, Clone)]
pub struct ExtraCopyJob {
    pub album_id: usize,
    pub src: PathBuf,
    pub dst: PathBuf,
}

#[derive(Debug, Clone)]
pub struct AlbumPlan {
    pub album_id: usize,
    pub input_dir: PathBuf,
    pub output_dirs: Vec<(String, PathBuf)>,
    pub track_count: usize,
}

#[derive(Debug, Clone)]
pub struct ExecutionPlan {
    pub albums: Vec<AlbumPlan>,
    pub track_jobs: Vec<TrackJob>,
    pub extra_copies: Vec<ExtraCopyJob>,
}

/// Generate the output directory name for a given input album basename and format label.
///
/// If `template` is provided, replaces `{name}` and `{format}`.
/// Otherwise, replaces the first case-insensitive occurrence of `FLAC` with `label`,
/// or appends ` [{label}]` if no `FLAC` token is present.
pub fn format_output_dirname(input_name: &str, label: &str, template: Option<&str>) -> String {
    if let Some(tmpl) = template {
        return tmpl
            .replace("{name}", input_name)
            .replace("{format}", label);
    }

    let lower = input_name.to_ascii_lowercase();
    if let Some(pos) = lower.find("flac") {
        let mut out = String::with_capacity(input_name.len() + label.len());
        out.push_str(&input_name[..pos]);
        out.push_str(label);
        out.push_str(&input_name[pos + 4..]);
        out
    } else {
        format!("{input_name} [{label}]")
    }
}

pub fn is_flac_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("flac"))
}

pub fn should_copy_extra(rel_path: &Path, filter: &CopyFilter) -> bool {
    if !filter.copy_other {
        return false;
    }

    if filter.skip_dots {
        for comp in rel_path.components() {
            if comp.as_os_str().to_string_lossy().starts_with('.') {
                return false;
            }
        }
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

#[allow(clippy::too_many_arguments)]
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

        let mut flac_files = Vec::new();
        let mut other_files = Vec::new();

        for entry in WalkDir::new(&input_dir).follow_links(true) {
            let entry = entry.with_context(|| format!("error walking {}", input_dir.display()))?;
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.into_path();
            if is_flac_path(&path) {
                flac_files.push(path);
            } else {
                let rel = path.strip_prefix(&input_dir).unwrap_or(&path);
                if should_copy_extra(rel, copy_filter) {
                    other_files.push((path.clone(), rel.to_path_buf()));
                }
            }
        }

        flac_files.sort();
        other_files.sort_by(|a, b| a.1.cmp(&b.1));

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
        let mut output_dirs = Vec::with_capacity(formats.len());
        for (preset_name, preset) in formats {
            let out_dirname = format_output_dirname(input_basename, &preset.label, dir_template);
            output_dirs.push((preset_name.clone(), output_root.join(out_dirname)));
        }

        for flac_path in &flac_files {
            let flac_info = parse_flac_info(flac_path).with_context(|| {
                format!("failed to inspect FLAC header: {}", flac_path.display())
            })?;
            let rel = flac_path.strip_prefix(&input_dir).unwrap_or(flac_path);

            let mut targets = Vec::with_capacity(formats.len());
            for ((preset_name, preset), (_, out_dir)) in formats.iter().zip(&output_dirs) {
                let mut rel_target = rel.to_path_buf();
                rel_target.set_extension(&preset.ext);
                let final_path = out_dir.join(rel_target);
                targets.push(TrackOutputTarget::new(
                    preset_name.clone(),
                    preset.clone(),
                    final_path,
                    &flac_info,
                    downsample_opts,
                ));
            }

            if !targets.is_empty() {
                track_jobs.push(TrackJob {
                    album_id,
                    input_path: flac_path.clone(),
                    flac_info,
                    targets,
                });
            }
        }

        for (src, rel) in &other_files {
            for (_, out_dir) in &output_dirs {
                extra_copies.push(ExtraCopyJob {
                    album_id,
                    src: src.clone(),
                    dst: out_dir.join(rel),
                });
            }
        }

        albums.push(AlbumPlan {
            album_id,
            input_dir,
            output_dirs,
            track_count: flac_files.len(),
        });
    }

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

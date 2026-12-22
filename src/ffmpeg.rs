use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::config::Preset;
use crate::flac::{DownsampleOpts, FlacInfo, ResamplePlan, plan_resample};

#[derive(Debug, Clone)]
pub struct FfmpegCaps {
    pub version_line: String,
    pub has_soxr: bool,
    pub encoders: HashSet<String>,
}

impl FfmpegCaps {
    pub fn probe() -> Result<Self> {
        let ver_out = Command::new("ffmpeg")
            .args(["-hide_banner", "-version"])
            .output()
            .context("failed to execute `ffmpeg` — is FFmpeg installed and on PATH?")?;

        if !ver_out.status.success() {
            bail!(
                "`ffmpeg -version` failed: {}",
                String::from_utf8_lossy(&ver_out.stderr).trim()
            );
        }

        let ver_stdout = String::from_utf8_lossy(&ver_out.stdout);
        let version_line = ver_stdout.lines().next().unwrap_or("ffmpeg").to_string();
        let has_soxr = ver_stdout.contains("--enable-libsoxr");

        let enc_out = Command::new("ffmpeg")
            .args(["-hide_banner", "-encoders"])
            .output()
            .context("failed to query `ffmpeg -encoders`")?;

        let enc_stdout = String::from_utf8_lossy(&enc_out.stdout);
        // Audio encoder lines start with 6 flag chars, e.g. " A....D libmp3lame ..."
        let encoders = enc_stdout
            .lines()
            .filter(|line| line.trim_start().starts_with('A'))
            .filter_map(|line| line.split_whitespace().nth(1))
            .map(String::from)
            .collect();

        Ok(Self {
            version_line,
            has_soxr,
            encoders,
        })
    }

    /// Resolve a preset's codec name (handling virtual aliases like `auto_aac`)
    /// and verify that the local `ffmpeg` build supports it.
    pub fn resolve_codec<'a>(&self, codec: &'a str) -> Result<&'a str> {
        if codec == "auto_aac" {
            return ["aac_at", "libfdk_aac", "aac"]
                .into_iter()
                .find(|c| self.encoders.contains(*c))
                .context(
                    "no AAC encoder found in local ffmpeg build (tried aac_at, libfdk_aac, aac)",
                );
        }

        if !self.encoders.contains(codec) {
            bail!(
                "ffmpeg encoder `{codec}` is not available in your local ffmpeg build ({})",
                self.version_line
            );
        }
        Ok(codec)
    }

    pub fn resampler_name(&self) -> &'static str {
        if self.has_soxr {
            "soxr"
        } else {
            "swr (kaiser)"
        }
    }
}

#[derive(Debug, Clone)]
pub struct TrackOutputTarget {
    pub preset_name: String,
    pub preset: Preset,
    pub final_path: PathBuf,
    pub resample: ResamplePlan,
    /// When true (e.g. `flac16` on an already 16-bit <=48 kHz file), reflink/copy directly.
    pub direct_copy: bool,
}

impl TrackOutputTarget {
    pub fn new(
        preset_name: String,
        preset: Preset,
        final_path: PathBuf,
        flac_info: &FlacInfo,
        downsample_opts: &DownsampleOpts,
    ) -> Self {
        let resample = plan_resample(flac_info, &preset, downsample_opts);
        let direct_copy =
            preset.codec == "flac" && preset.target_bit_depth == Some(16) && resample.is_noop();
        Self {
            preset_name,
            preset,
            final_path,
            resample,
            direct_copy,
        }
    }
}

fn build_aresample_filter(plan: &ResamplePlan, caps: &FfmpegCaps) -> Option<String> {
    if plan.is_noop() {
        return None;
    }

    let mut filter = String::from(if caps.has_soxr {
        "aresample=resampler=soxr:precision=28"
    } else {
        "aresample=resampler=swr:filter_type=kaiser:kaiser_beta=12:filter_size=64:exact_rational=1"
    });
    if let Some(sr) = plan.target_sample_rate {
        filter.push_str(&format!(":osr={sr}"));
    }
    if plan.target_bit_depth == Some(16) {
        filter.push_str(":osf=s16");
    }
    if let Some(dither) = plan.dither.as_ffmpeg_str() {
        filter.push_str(&format!(":dither_method={dither}"));
    }
    Some(filter)
}

fn temp_output_path(final_path: &Path) -> PathBuf {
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

/// Format an `ffmpeg` command line for `--verbose` diagnostics.
fn format_command(cmd: &Command) -> String {
    let mut s = String::from("ffmpeg");
    for arg in cmd.get_args() {
        s.push(' ');
        let a = arg.to_string_lossy();
        if a.contains(' ') || a.contains('\'') || a.contains('"') || a.contains('$') {
            s.push('\'');
            s.push_str(&a.replace('\'', "'\"'\"'"));
            s.push('\'');
        } else {
            s.push_str(&a);
        }
    }
    s
}

/// Build the single-pass `ffmpeg` command that encodes `input` to every target's temp path.
fn build_encode_command(
    input: &Path,
    encode_targets: &[(&TrackOutputTarget, PathBuf)],
    caps: &FfmpegCaps,
) -> Result<Command> {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-hide_banner", "-nostdin", "-loglevel", "error", "-y", "-i"])
        .arg(input);

    for (target, tmp_path) in encode_targets {
        let preset = &target.preset;
        let codec = caps.resolve_codec(&preset.codec)?;

        cmd.args(["-map", "0:a:0"]);
        if preset.copy_artwork {
            cmd.args(["-map", "0:v?", "-c:v", "copy"]);
            cmd.args(["-disposition:v", "attached_pic"]);
        } else {
            cmd.arg("-vn");
        }

        cmd.args(["-map_metadata", "0"]);
        if preset.id3v2_v3 {
            cmd.args(["-id3v2_version", "3"]);
        }

        if let Some(filter) = build_aresample_filter(&target.resample, caps) {
            cmd.args(["-af", &filter]);
        }
        if target.resample.target_bit_depth == Some(16) && codec == "flac" {
            cmd.args(["-sample_fmt", "s16"]);
        }

        cmd.args(["-c:a", codec]).args(&preset.args).arg(tmp_path);
    }

    Ok(cmd)
}

/// Transcode a single input FLAC into all requested `targets` in one single-pass `ffmpeg` invocation
/// (plus instant reflink/copy for any `direct_copy` targets).
pub fn execute_track(
    input: &Path,
    targets: &[TrackOutputTarget],
    caps: &FfmpegCaps,
    overwrite: bool,
    verbose: bool,
) -> Result<usize> {
    let mut produced = 0usize;
    let mut encode_targets: Vec<(&TrackOutputTarget, PathBuf)> = Vec::new();

    for target in targets {
        if target.final_path.exists() && !overwrite {
            continue;
        }
        if let Some(parent) = target.final_path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create directory {}", parent.display()))?;
        }

        let tmp = temp_output_path(&target.final_path);
        if target.direct_copy {
            let _ = fs::remove_file(&tmp);
            reflink_copy::reflink_or_copy(input, &tmp).with_context(|| {
                format!(
                    "failed to copy {} -> {}",
                    input.display(),
                    target.final_path.display()
                )
            })?;
            fs::rename(&tmp, &target.final_path).with_context(|| {
                format!(
                    "failed to finalize {} -> {}",
                    tmp.display(),
                    target.final_path.display()
                )
            })?;
            produced += 1;
        } else {
            encode_targets.push((target, tmp));
        }
    }

    if encode_targets.is_empty() {
        return Ok(produced);
    }

    let mut cmd = build_encode_command(input, &encode_targets, caps)?;
    if verbose {
        eprintln!("{}", format_command(&cmd));
    }

    let output = cmd
        .output()
        .with_context(|| format!("failed to spawn ffmpeg for {}", input.display()))?;

    if !output.status.success() {
        for (_, tmp_path) in &encode_targets {
            let _ = fs::remove_file(tmp_path);
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "ffmpeg failed for {} (exit {:?}): {}",
            input.display(),
            output.status.code(),
            stderr.trim()
        );
    }

    for (target, tmp_path) in &encode_targets {
        fs::rename(tmp_path, &target.final_path).with_context(|| {
            format!(
                "failed to rename {} -> {}",
                tmp_path.display(),
                target.final_path.display()
            )
        })?;
        produced += 1;
    }

    Ok(produced)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::DitherMethod;

    fn mock_caps(has_soxr: bool) -> FfmpegCaps {
        FfmpegCaps {
            version_line: "ffmpeg mock".to_string(),
            has_soxr,
            encoders: ["libmp3lame", "libopus", "aac_at", "aac", "alac", "flac"]
                .map(String::from)
                .into(),
        }
    }

    #[test]
    fn resolves_auto_aac_in_priority_order() {
        let caps = mock_caps(false);
        assert_eq!(caps.resolve_codec("auto_aac").unwrap(), "aac_at");

        let mut no_at = caps.clone();
        no_at.encoders.remove("aac_at");
        assert_eq!(no_at.resolve_codec("auto_aac").unwrap(), "aac");
    }

    #[test]
    fn builds_soxr_or_swr_filter_based_on_caps() {
        let plan = ResamplePlan {
            target_sample_rate: Some(48_000),
            target_bit_depth: Some(16),
            dither: DitherMethod::Triangular,
        };

        assert_eq!(
            build_aresample_filter(&plan, &mock_caps(true)).unwrap(),
            "aresample=resampler=soxr:precision=28:osr=48000:osf=s16:dither_method=triangular"
        );
        assert_eq!(
            build_aresample_filter(&plan, &mock_caps(false)).unwrap(),
            "aresample=resampler=swr:filter_type=kaiser:kaiser_beta=12:filter_size=64\
             :exact_rational=1:osr=48000:osf=s16:dither_method=triangular"
        );
    }
}

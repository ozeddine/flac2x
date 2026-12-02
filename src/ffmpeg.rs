use std::collections::HashSet;
use std::ffi::OsString;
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
        let mut encoders = HashSet::new();
        for line in enc_stdout.lines() {
            // Encoder lines start with 6 flag chars, e.g. " A....D libmp3lame ..."
            let trimmed = line.trim_start();
            if trimmed.starts_with('A') {
                let mut parts = trimmed.split_whitespace();
                let _flags = parts.next();
                if let Some(name) = parts.next() {
                    encoders.insert(name.to_string());
                }
            }
        }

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
            for candidate in ["aac_at", "libfdk_aac", "aac"] {
                if self.encoders.contains(candidate) {
                    return Ok(candidate);
                }
            }
            bail!("no AAC encoder found in local ffmpeg build (tried aac_at, libfdk_aac, aac)");
        }

        if self.encoders.contains(codec) {
            Ok(codec)
        } else {
            bail!(
                "ffmpeg encoder `{codec}` is not available in your local ffmpeg build ({})",
                self.version_line
            );
        }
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

pub fn build_aresample_filter(plan: &ResamplePlan, caps: &FfmpegCaps) -> Option<String> {
    if plan.is_noop() {
        return None;
    }

    let mut parts = Vec::new();
    if caps.has_soxr {
        parts.push("resampler=soxr".to_string());
        parts.push("precision=28".to_string());
    } else {
        parts.push("resampler=swr".to_string());
        parts.push("filter_type=kaiser".to_string());
        parts.push("kaiser_beta=12".to_string());
        parts.push("filter_size=64".to_string());
        parts.push("exact_rational=1".to_string());
    }

    if let Some(sr) = plan.target_sample_rate {
        parts.push(format!("osr={sr}"));
    }
    if plan.target_bit_depth == Some(16) {
        parts.push("osf=s16".to_string());
    }
    if let Some(dither) = plan.dither.as_ffmpeg_str() {
        parts.push(format!("dither_method={dither}"));
    }

    Some(format!("aresample={}", parts.join(":")))
}

fn temp_output_path(final_path: &Path) -> PathBuf {
    let parent = final_path.parent().unwrap_or_else(|| Path::new("."));
    let stem = final_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("out");
    let ext = final_path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("tmp");
    parent.join(format!(".{stem}.flac2x.tmp.{ext}"))
}

/// Format an argv slice for `--verbose` diagnostics.
pub fn format_command_args(args: &[OsString]) -> String {
    let mut s = String::from("ffmpeg");
    for arg in args {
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

        if target.direct_copy {
            let tmp = temp_output_path(&target.final_path);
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
            let tmp = temp_output_path(&target.final_path);
            encode_targets.push((target, tmp));
        }
    }

    if encode_targets.is_empty() {
        return Ok(produced);
    }

    let mut args: Vec<OsString> = vec![
        "-hide_banner".into(),
        "-nostdin".into(),
        "-loglevel".into(),
        "error".into(),
        "-y".into(),
        "-i".into(),
        input.as_os_str().to_os_string(),
    ];

    for (target, tmp_path) in &encode_targets {
        let resolved_codec = caps.resolve_codec(&target.preset.codec)?;

        args.push("-map".into());
        args.push("0:a:0".into());

        if target.preset.copy_artwork {
            args.push("-map".into());
            args.push("0:v?".into());
            args.push("-c:v".into());
            args.push("copy".into());
            args.push("-disposition:v".into());
            args.push("attached_pic".into());
        } else {
            args.push("-vn".into());
        }

        args.push("-map_metadata".into());
        args.push("0".into());

        if target.preset.id3v2_v3 {
            args.push("-id3v2_version".into());
            args.push("3".into());
        }

        if let Some(af) = build_aresample_filter(&target.resample, caps) {
            args.push("-af".into());
            args.push(af.into());
        }

        if target.resample.target_bit_depth == Some(16) && resolved_codec == "flac" {
            args.push("-sample_fmt".into());
            args.push("s16".into());
        }

        args.push("-c:a".into());
        args.push(resolved_codec.into());

        for extra in &target.preset.args {
            args.push(extra.into());
        }

        args.push(tmp_path.as_os_str().to_os_string());
    }

    if verbose {
        eprintln!("{}", format_command_args(&args));
    }

    let output = Command::new("ffmpeg")
        .args(&args)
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
        let mut encoders = HashSet::new();
        for e in ["libmp3lame", "libopus", "aac_at", "aac", "alac", "flac"] {
            encoders.insert(e.to_string());
        }
        FfmpegCaps {
            version_line: "ffmpeg mock".to_string(),
            has_soxr,
            encoders,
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

        let f_soxr = build_aresample_filter(&plan, &mock_caps(true)).unwrap();
        assert!(f_soxr.contains("resampler=soxr"));
        assert!(f_soxr.contains("osr=48000"));
        assert!(f_soxr.contains("osf=s16"));
        assert!(f_soxr.contains("dither_method=triangular"));

        let f_swr = build_aresample_filter(&plan, &mock_caps(false)).unwrap();
        assert!(f_swr.contains("resampler=swr"));
        assert!(f_swr.contains("filter_type=kaiser"));
        assert!(f_swr.contains("osr=48000"));
        assert!(f_swr.contains("osf=s16"));
        assert!(f_swr.contains("dither_method=triangular"));
    }
}

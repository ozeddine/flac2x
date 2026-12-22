use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use clap::Parser;

use flac2x::cli::Cli;
use flac2x::config::{Config, Preset, TrackerProfile};
use flac2x::ffmpeg::FfmpegCaps;
use flac2x::flac::DownsampleOpts;
use flac2x::planner::{CopyFilter, ExecutionPlan, build_plan};
use flac2x::runner::{RunOptions, execute_plan};
use flac2x::torrent::TorrentOptions;

fn main() -> ExitCode {
    run().unwrap_or_else(|err| {
        eprintln!("error: {err:#}");
        ExitCode::FAILURE
    })
}

fn run() -> Result<ExitCode> {
    let cli = Cli::parse();

    if cli.init_config {
        init_config(&cli)?;
        return Ok(ExitCode::SUCCESS);
    }

    let cfg = Config::load(cli.config_path.as_deref())?;
    let caps = FfmpegCaps::probe()?;

    if cli.list_presets {
        list_presets(&cfg, &caps);
        return Ok(ExitCode::SUCCESS);
    }

    if cli.inputs.is_empty() {
        bail!("no input directories provided (run `flac2x --help` for usage)");
    }
    if cli.formats.is_empty() && !cli.original {
        bail!("specify at least one format with -f/--format (or pass --original)");
    }

    let selected_formats = select_formats(&cli.formats, &cfg, &caps)?;
    let torrent_opts = resolve_torrent_options(&cli, &cfg)?;

    let output_root = cli
        .output
        .or(cfg.defaults.output)
        .unwrap_or_else(|| PathBuf::from("."));
    let torrent_dir = cli
        .torrent_dir
        .or(cfg.defaults.torrent_dir)
        .unwrap_or_else(|| output_root.clone());

    let downsample_opts = DownsampleOpts {
        enable_downsample: cli.downsample,
        force_44k: cli.force_44k || cfg.defaults.force_44k,
        dither: cli.dither.unwrap_or(cfg.defaults.dither),
    };

    let copy_filter = CopyFilter {
        copy_other: !cli.no_other && cfg.defaults.copy_other,
        skip_logs: cli.no_log || cfg.defaults.skip_logs,
        skip_cues: cli.no_cue || cfg.defaults.skip_cues,
        skip_dots: cli.no_dots || cfg.defaults.skip_dots,
    };

    let plan = build_plan(
        &cli.inputs,
        &selected_formats,
        &output_root,
        cfg.defaults.dir_template.as_deref(),
        &downsample_opts,
        &copy_filter,
        cli.ignore_empty,
    )?;
    if torrent_opts.is_some() {
        plan.check_torrent_names(cli.original)?;
    }

    if cli.dry_run {
        print_dry_run(&plan, &caps);
        if torrent_opts.is_some() {
            println!("  Torrents output dir: {}", torrent_dir.display());
        }
        return Ok(ExitCode::SUCCESS);
    }

    let run_opts = RunOptions {
        jobs: cli
            .jobs
            .unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get())),
        overwrite: cli.overwrite,
        verbose: cli.verbose,
        quiet: cli.quiet,
        torrent_opts,
        torrent_dir,
        original_torrent: cli.original,
    };

    let start = Instant::now();
    let report = execute_plan(&plan, &caps, &run_opts)?;
    let elapsed = start.elapsed();

    for err in &report.errors {
        eprintln!("ERROR: {err}");
    }

    if !cli.quiet {
        println!(
            "Done in {:.2}s — {} tracks ({} outputs), {} extra files copied, {} torrents created{}",
            elapsed.as_secs_f64(),
            report.tracks_processed,
            report.outputs_written,
            report.extra_files_copied,
            report.torrents_created,
            if report.tracks_failed > 0 {
                format!(", {} FAILED", report.tracks_failed)
            } else {
                String::new()
            }
        );
    }

    Ok(if report.errors.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn init_config(cli: &Cli) -> Result<()> {
    let path = cli
        .config_path
        .clone()
        .or_else(Config::default_path)
        .context("could not determine default config path")?;
    if path.exists() && !cli.overwrite {
        bail!(
            "config already exists at {} (pass --overwrite to replace)",
            path.display()
        );
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&path, Config::sample_toml())?;
    println!("Wrote sample config to {}", path.display());
    Ok(())
}

fn list_presets(cfg: &Config, caps: &FfmpegCaps) {
    println!("FFmpeg:    {}", caps.version_line);
    println!("Resampler: {}", caps.resampler_name());
    println!("\nPresets:");
    for (name, preset) in &cfg.presets {
        let resolved = match caps.resolve_codec(&preset.codec) {
            Ok(c) => c.to_string(),
            Err(_) => format!("{} (unavailable)", preset.codec),
        };
        println!(
            "  {name:<10} .{:<5} label={:<8} codec={resolved:<14} args={}",
            preset.ext,
            preset.label,
            preset.args.join(" ")
        );
    }
    if !cfg.trackers.is_empty() {
        println!("\nTracker profiles:");
        for (name, tr) in &cfg.trackers {
            println!(
                "  {name:<12} private={} source={} announce={}",
                tr.private,
                tr.source.as_deref().unwrap_or("-"),
                tr.announce.join(", ")
            );
        }
    }
}

/// Deduplicate requested presets and check them against ffmpeg's capabilities before any work starts.
fn select_formats(
    requested: &[String],
    cfg: &Config,
    caps: &FfmpegCaps,
) -> Result<Vec<(String, Preset)>> {
    let mut selected: Vec<(String, Preset)> = Vec::new();
    for raw_fmt in requested {
        let key = raw_fmt.trim().to_lowercase();
        if key.is_empty() || selected.iter().any(|(k, _)| *k == key) {
            continue;
        }
        let preset = cfg.get_preset(&key).with_context(|| {
            let available: Vec<&str> = cfg.presets.keys().map(String::as_str).collect();
            format!(
                "unknown preset `{raw_fmt}` (available: {})",
                available.join(", ")
            )
        })?;
        caps.resolve_codec(&preset.codec)?;
        selected.push((key, preset.clone()));
    }
    Ok(selected)
}

/// CLI flags override tracker profile settings; `None` means no torrents are created.
fn resolve_torrent_options(cli: &Cli, cfg: &Config) -> Result<Option<TorrentOptions>> {
    if cli.no_torrent {
        return Ok(None);
    }

    let profile = match &cli.tracker_profile {
        Some(name) => cfg
            .trackers
            .get(name)
            .cloned()
            .with_context(|| format!("unknown tracker profile `{name}`"))?,
        None => TrackerProfile::default(),
    };
    let announce = if cli.trackers.is_empty() {
        profile.announce
    } else {
        cli.trackers.clone()
    };
    if announce.is_empty() {
        return Ok(None);
    }

    Ok(Some(TorrentOptions {
        announce,
        private: cli.private || profile.private,
        source: cli.source.clone().or(profile.source),
        no_date: cli.no_date || profile.no_date,
        piece_size_kib: cli.piece_size_kib.or(profile.piece_size_kib),
        created_by: format!("flac2x {}", env!("CARGO_PKG_VERSION")),
    }))
}

fn print_dry_run(plan: &ExecutionPlan, caps: &FfmpegCaps) {
    println!(
        "Dry run ({} albums, {} tracks, {} extra file copies, resampler: {}):",
        plan.albums.len(),
        plan.track_jobs.len(),
        plan.extra_copies.len(),
        caps.resampler_name()
    );
    for album in &plan.albums {
        println!("  Input: {}", album.input_dir.display());
        for (fmt, out_dir) in &album.output_dirs {
            println!("    -> [{fmt}] {}", out_dir.display());
        }
    }
    for job in &plan.track_jobs {
        for t in &job.targets {
            let action = if t.direct_copy {
                "copy".to_string()
            } else if t.resample.is_noop() {
                format!("encode {}", t.preset_name)
            } else {
                format!(
                    "encode {} (resample {:?} Hz, {:?}-bit, dither={:?})",
                    t.preset_name,
                    t.resample.target_sample_rate,
                    t.resample.target_bit_depth,
                    t.resample.dither
                )
            };
            println!(
                "    {} ({}b/{}Hz) -> {} [{action}]",
                job.input_path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy(),
                job.flac_info.bits_per_sample,
                job.flac_info.sample_rate,
                t.final_path.display(),
            );
        }
    }
}

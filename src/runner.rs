use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result};
use indicatif::{ProgressBar, ProgressStyle};
use rayon::ThreadPoolBuilder;
use rayon::prelude::*;

use crate::ffmpeg::{FfmpegCaps, execute_track};
use crate::planner::ExecutionPlan;
use crate::torrent::{TorrentOptions, create_torrent};

#[derive(Debug, Clone)]
pub struct RunOptions {
    pub jobs: usize,
    pub overwrite: bool,
    pub verbose: bool,
    pub quiet: bool,
    pub torrent_opts: Option<TorrentOptions>,
    pub torrent_dir: PathBuf,
    pub original_torrent: bool,
}

#[derive(Debug, Default)]
pub struct RunReport {
    pub tracks_processed: usize,
    pub outputs_written: usize,
    pub tracks_failed: usize,
    pub extra_files_copied: usize,
    pub torrents_created: usize,
    pub errors: Vec<String>,
}

pub fn execute_plan(
    plan: &ExecutionPlan,
    caps: &FfmpegCaps,
    opts: &RunOptions,
) -> Result<RunReport> {
    let jobs = opts.jobs.max(1);
    let pool = ThreadPoolBuilder::new()
        .num_threads(jobs)
        .build()
        .context("failed to build rayon thread pool")?;

    let album_failures: Vec<AtomicUsize> = (0..plan.albums.len())
        .map(|_| AtomicUsize::new(0))
        .collect();
    let tracks_processed = AtomicUsize::new(0);
    let outputs_written = AtomicUsize::new(0);
    let tracks_failed = AtomicUsize::new(0);
    let extra_files_copied = AtomicUsize::new(0);
    let errors: Mutex<Vec<String>> = Mutex::new(Vec::new());

    let pb = if opts.quiet || plan.track_jobs.is_empty() {
        ProgressBar::hidden()
    } else {
        let bar = ProgressBar::new(plan.track_jobs.len() as u64);
        bar.set_style(
            ProgressStyle::with_template(
                "{spinner:.green} [{elapsed_precise}] [{wide_bar:.cyan/blue}] {pos}/{len} tracks ({eta})",
            )
            .unwrap()
            .progress_chars("=> "),
        );
        bar
    };

    pool.install(|| {
        // 1. Create output album directories up front to avoid redundant mkdir races.
        for album in &plan.albums {
            for (_, out_dir) in &album.output_dirs {
                if let Err(e) = fs::create_dir_all(out_dir) {
                    album_failures[album.album_id].fetch_add(1, Ordering::Relaxed);
                    errors
                        .lock()
                        .unwrap()
                        .push(format!("failed to create {}: {e:#}", out_dir.display()));
                }
            }
        }

        // 2. Global work-stealing transcoding across ALL (album, track) jobs.
        plan.track_jobs.par_iter().for_each(|job| {
            match execute_track(
                &job.input_path,
                &job.targets,
                caps,
                opts.overwrite,
                opts.verbose,
            ) {
                Ok(n) => {
                    tracks_processed.fetch_add(1, Ordering::Relaxed);
                    outputs_written.fetch_add(n, Ordering::Relaxed);
                }
                Err(e) => {
                    tracks_failed.fetch_add(1, Ordering::Relaxed);
                    album_failures[job.album_id].fetch_add(1, Ordering::Relaxed);
                    errors.lock().unwrap().push(format!("{e:#}"));
                }
            }
            pb.inc(1);
        });
        pb.finish_and_clear();

        // 3. Copy extra files concurrently using CoW reflinks where supported.
        plan.extra_copies.par_iter().for_each(|copy_job| {
            if copy_job.dst.exists() && !opts.overwrite {
                return;
            }
            if let Some(parent) = copy_job.dst.parent()
                && let Err(e) = fs::create_dir_all(parent)
            {
                album_failures[copy_job.album_id].fetch_add(1, Ordering::Relaxed);
                errors
                    .lock()
                    .unwrap()
                    .push(format!("failed to create {}: {e:#}", parent.display()));
                return;
            }
            match reflink_copy::reflink_or_copy(&copy_job.src, &copy_job.dst) {
                Ok(_) => {
                    extra_files_copied.fetch_add(1, Ordering::Relaxed);
                }
                Err(e) => {
                    album_failures[copy_job.album_id].fetch_add(1, Ordering::Relaxed);
                    errors.lock().unwrap().push(format!(
                        "failed to copy {} -> {}: {e:#}",
                        copy_job.src.display(),
                        copy_job.dst.display()
                    ));
                }
            }
        });
    });

    // 4. Build .torrent files for every succeeded album (each torrent hashes pieces in parallel).
    let mut torrents_created = 0usize;
    if let Some(ref t_opts) = opts.torrent_opts {
        let mut targets_to_torrent: Vec<PathBuf> = Vec::new();
        for album in &plan.albums {
            if opts.original_torrent {
                targets_to_torrent.push(album.input_dir.clone());
            }
            if album_failures[album.album_id].load(Ordering::Relaxed) == 0 {
                for (_, out_dir) in &album.output_dirs {
                    targets_to_torrent.push(out_dir.clone());
                }
            }
        }

        pool.install(|| {
            for target_dir in targets_to_torrent {
                let Some(base) = target_dir.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                let torrent_path = opts.torrent_dir.join(format!("{base}.torrent"));
                match create_torrent(&target_dir, &torrent_path, t_opts) {
                    Ok(summary) => {
                        torrents_created += 1;
                        if opts.verbose {
                            eprintln!(
                                "torrent: {} ({} files, {} pieces @ {} KiB)",
                                summary.torrent_path.display(),
                                summary.file_count,
                                summary.num_pieces,
                                summary.piece_length / 1024
                            );
                        }
                    }
                    Err(e) => {
                        errors.lock().unwrap().push(format!(
                            "failed to create torrent for {}: {e:#}",
                            target_dir.display()
                        ));
                    }
                }
            }
        });
    }

    Ok(RunReport {
        tracks_processed: tracks_processed.load(Ordering::Relaxed),
        outputs_written: outputs_written.load(Ordering::Relaxed),
        tracks_failed: tracks_failed.load(Ordering::Relaxed),
        extra_files_copied: extra_files_copied.load(Ordering::Relaxed),
        torrents_created,
        errors: errors.into_inner().unwrap(),
    })
}

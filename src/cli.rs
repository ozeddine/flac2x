use std::path::PathBuf;

use clap::{Parser, ValueEnum};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DitherMethod {
    #[default]
    Triangular,
    #[value(name = "triangular_hp")]
    TriangularHp,
    Shibata,
    Lipshitz,
    None,
}

impl DitherMethod {
    pub fn as_ffmpeg_str(self) -> Option<&'static str> {
        match self {
            DitherMethod::Triangular => Some("triangular"),
            DitherMethod::TriangularHp => Some("triangular_hp"),
            DitherMethod::Shibata => Some("shibata"),
            DitherMethod::Lipshitz => Some("lipshitz"),
            DitherMethod::None => None,
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "flac2x",
    version,
    about = "Fast, tracker-agnostic parallel FLAC transcoder, smart hi-res downsampler, and native BitTorrent builder",
    after_help = "Examples:\n  flac2x -f v0,opus -o ~/Music/Transcodes \"Artist - Album [FLAC]\"\n  flac2x -f flac16,v0 -o ~/out \"Artist - Album [24-96 FLAC]\"\n  flac2x -f v0,320 -t https://tracker.example/announce --private \"Album\""
)]
pub struct Cli {
    /// Target format preset(s), comma-separated or repeatable (e.g. -f v0,opus,flac16)
    #[arg(short = 'f', long = "format", value_delimiter = ',')]
    pub formats: Vec<String>,

    /// Output directory for transcoded albums (default: current directory or config default)
    #[arg(short = 'o', long = "output")]
    pub output: Option<PathBuf>,

    /// Independent output directory for .torrent files (defaults to --output)
    #[arg(short = 'O', long = "torrent-dir")]
    pub torrent_dir: Option<PathBuf>,

    /// Number of parallel worker threads (defaults to logical CPU count)
    #[arg(short = 'j', long = "jobs")]
    pub jobs: Option<usize>,

    /// Enable smart hi-res downsampling/dithering for 'flac' outputs (always active for 'flac16')
    #[arg(long = "downsample")]
    pub downsample: bool,

    /// Force 44.1 kHz when downsampling instead of integer-multiple 48 kHz for 96/192 kHz sources
    #[arg(long = "force-44k")]
    pub force_44k: bool,

    /// Dither method when downsampling to 16-bit
    #[arg(long = "dither", value_enum)]
    pub dither: Option<DitherMethod>,

    /// Do not copy non-audio files (artwork, logs, cues, etc.)
    #[arg(long = "no-other")]
    pub no_other: bool,

    /// Do not copy *.log files
    #[arg(long = "no-log")]
    pub no_log: bool,

    /// Do not copy *.cue files
    #[arg(long = "no-cue")]
    pub no_cue: bool,

    /// Do not copy hidden dotfiles (e.g. .DS_Store)
    #[arg(long = "no-dots")]
    pub no_dots: bool,

    /// Overwrite existing transcoded files and non-audio files
    #[arg(short = 'w', long = "overwrite")]
    pub overwrite: bool,

    /// Tracker announce URL (repeatable for multi-tracker torrents)
    #[arg(short = 't', long = "tracker")]
    pub trackers: Vec<String>,

    /// Named tracker profile from config.toml
    #[arg(long = "tracker-profile")]
    pub tracker_profile: Option<String>,

    /// Mark generated .torrent files as private (private=1)
    #[arg(long = "private")]
    pub private: bool,

    /// Optional 'source' tag written into the torrent info dictionary
    #[arg(long = "source")]
    pub source: Option<String>,

    /// Explicit torrent piece size in KiB (power of two, e.g. 256, 512, 1024; auto if omitted)
    #[arg(long = "piece-size")]
    pub piece_size_kib: Option<u64>,

    /// Omit creation date from generated .torrent files
    #[arg(long = "no-date")]
    pub no_date: bool,

    /// Also create a .torrent for each original input FLAC directory
    #[arg(long = "original")]
    pub original: bool,

    /// Skip torrent creation even if a tracker or tracker profile is configured
    #[arg(long = "no-torrent")]
    pub no_torrent: bool,

    /// Skip input directories that contain no .flac files instead of erroring
    #[arg(long = "ignore-empty")]
    pub ignore_empty: bool,

    /// Path to a custom TOML config file
    #[arg(long = "config")]
    pub config_path: Option<PathBuf>,

    /// Write a sample config.toml to the default config path and exit
    #[arg(long = "init-config")]
    pub init_config: bool,

    /// Print all available presets (built-in + user config) and detected ffmpeg capabilities
    #[arg(long = "list-presets")]
    pub list_presets: bool,

    /// Show planned transcode/copy/torrent actions without modifying any files
    #[arg(long = "dry-run")]
    pub dry_run: bool,

    /// Print executed ffmpeg commands and extra diagnostic info
    #[arg(short = 'v', long = "verbose")]
    pub verbose: bool,

    /// Suppress progress output
    #[arg(short = 'q', long = "quiet")]
    pub quiet: bool,

    /// Input album directories containing .flac files
    #[arg(value_name = "INPUT_DIR")]
    pub inputs: Vec<PathBuf>,
}

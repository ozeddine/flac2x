use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use directories::BaseDirs;
use serde::{Deserialize, Serialize};

use crate::cli::DitherMethod;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DefaultsConfig {
    pub output: Option<PathBuf>,
    pub torrent_dir: Option<PathBuf>,
    pub dither: DitherMethod,
    pub force_44k: bool,
    pub copy_other: bool,
    pub skip_dots: bool,
    pub skip_logs: bool,
    pub skip_cues: bool,
    /// Optional folder naming template supporting `{name}` and `{format}`.
    /// When omitted, `flac2x` replaces case-insensitive `FLAC` tokens or appends ` [{format}]`.
    pub dir_template: Option<String>,
}

impl Default for DefaultsConfig {
    fn default() -> Self {
        Self {
            output: None,
            torrent_dir: None,
            dither: DitherMethod::Triangular,
            force_44k: false,
            copy_other: true,
            skip_dots: true,
            skip_logs: false,
            skip_cues: false,
            dir_template: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Preset {
    /// File extension without leading dot (e.g. "mp3", "opus", "m4a", "flac")
    pub ext: String,
    /// Display label used in output folder names (e.g. "V0", "320", "Opus", "FLAC-16")
    pub label: String,
    /// FFmpeg audio encoder name or virtual alias ("auto_aac")
    pub codec: String,
    /// Extra encoder arguments passed to ffmpeg
    #[serde(default)]
    pub args: Vec<String>,
    /// Maximum supported sample rate; sources above this are resampled cleanly
    #[serde(default)]
    pub max_sample_rate: Option<u32>,
    /// Target bit depth for lossless downsampling (e.g. 16 for flac16)
    #[serde(default)]
    pub target_bit_depth: Option<u8>,
    /// Copy attached cover art stream if present in source FLAC
    #[serde(default = "default_true")]
    pub copy_artwork: bool,
    /// Write ID3v2.3 tags (recommended for MP3 player compatibility)
    #[serde(default)]
    pub id3v2_v3: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct TrackerProfile {
    pub announce: Vec<String>,
    pub private: bool,
    pub source: Option<String>,
    pub no_date: bool,
    pub piece_size_kib: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct RawConfig {
    defaults: Option<DefaultsConfig>,
    presets: BTreeMap<String, Preset>,
    trackers: BTreeMap<String, TrackerProfile>,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub defaults: DefaultsConfig,
    pub presets: BTreeMap<String, Preset>,
    pub trackers: BTreeMap<String, TrackerProfile>,
}

impl Config {
    pub fn builtin() -> Self {
        let mut presets = BTreeMap::new();

        presets.insert(
            "v0".into(),
            Preset {
                ext: "mp3".into(),
                label: "V0".into(),
                codec: "libmp3lame".into(),
                args: vec!["-q:a".into(), "0".into()],
                max_sample_rate: Some(48_000),
                target_bit_depth: None,
                copy_artwork: true,
                id3v2_v3: true,
            },
        );

        presets.insert(
            "320".into(),
            Preset {
                ext: "mp3".into(),
                label: "320".into(),
                codec: "libmp3lame".into(),
                args: vec!["-b:a".into(), "320k".into()],
                max_sample_rate: Some(48_000),
                target_bit_depth: None,
                copy_artwork: true,
                id3v2_v3: true,
            },
        );

        presets.insert(
            "v2".into(),
            Preset {
                ext: "mp3".into(),
                label: "V2".into(),
                codec: "libmp3lame".into(),
                args: vec!["-q:a".into(), "2".into()],
                max_sample_rate: Some(48_000),
                target_bit_depth: None,
                copy_artwork: true,
                id3v2_v3: true,
            },
        );

        presets.insert(
            "v8".into(),
            Preset {
                ext: "mp3".into(),
                label: "V8".into(),
                codec: "libmp3lame".into(),
                args: vec!["-q:a".into(), "8".into()],
                max_sample_rate: Some(48_000),
                target_bit_depth: None,
                copy_artwork: true,
                id3v2_v3: true,
            },
        );

        presets.insert(
            "opus".into(),
            Preset {
                ext: "opus".into(),
                label: "Opus".into(),
                codec: "libopus".into(),
                args: vec!["-b:a".into(), "192k".into(), "-vbr".into(), "on".into()],
                max_sample_rate: None,
                target_bit_depth: None,
                copy_artwork: false,
                id3v2_v3: false,
            },
        );

        presets.insert(
            "aac".into(),
            Preset {
                ext: "m4a".into(),
                label: "AAC".into(),
                codec: "auto_aac".into(),
                args: vec!["-b:a".into(), "256k".into()],
                max_sample_rate: Some(48_000),
                target_bit_depth: None,
                copy_artwork: true,
                id3v2_v3: false,
            },
        );

        presets.insert(
            "alac".into(),
            Preset {
                ext: "m4a".into(),
                label: "ALAC".into(),
                codec: "alac".into(),
                args: vec![],
                max_sample_rate: None,
                target_bit_depth: None,
                copy_artwork: true,
                id3v2_v3: false,
            },
        );

        presets.insert(
            "flac16".into(),
            Preset {
                ext: "flac".into(),
                label: "FLAC-16".into(),
                codec: "flac".into(),
                args: vec!["-compression_level".into(), "8".into()],
                max_sample_rate: Some(48_000),
                target_bit_depth: Some(16),
                copy_artwork: true,
                id3v2_v3: false,
            },
        );

        presets.insert(
            "flac".into(),
            Preset {
                ext: "flac".into(),
                label: "FLAC".into(),
                codec: "flac".into(),
                args: vec!["-compression_level".into(), "8".into()],
                max_sample_rate: None,
                target_bit_depth: None,
                copy_artwork: true,
                id3v2_v3: false,
            },
        );

        Self {
            defaults: DefaultsConfig::default(),
            presets,
            trackers: BTreeMap::new(),
        }
    }

    pub fn default_path() -> Option<PathBuf> {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
            && !xdg.trim().is_empty()
        {
            return Some(PathBuf::from(xdg).join("flac2x").join("config.toml"));
        }
        BaseDirs::new().map(|b| {
            b.home_dir()
                .join(".config")
                .join("flac2x")
                .join("config.toml")
        })
    }

    pub fn load(explicit_path: Option<&Path>) -> Result<Self> {
        let mut cfg = Self::builtin();

        let path = match explicit_path {
            Some(p) => {
                if !p.exists() {
                    anyhow::bail!("config file not found: {}", p.display());
                }
                Some(p.to_path_buf())
            }
            None => Self::default_path().filter(|p| p.exists()),
        };

        if let Some(p) = path {
            let content = fs::read_to_string(&p)
                .with_context(|| format!("failed to read config file {}", p.display()))?;
            cfg.merge_toml(&content)
                .with_context(|| format!("failed to parse config file {}", p.display()))?;
        }

        Ok(cfg)
    }

    pub fn merge_toml(&mut self, toml_str: &str) -> Result<()> {
        let raw: RawConfig = toml::from_str(toml_str)?;
        if let Some(defaults) = raw.defaults {
            self.defaults = defaults;
        }
        for (name, preset) in raw.presets {
            self.presets.insert(name.to_lowercase(), preset);
        }
        for (name, tracker) in raw.trackers {
            self.trackers.insert(name, tracker);
        }
        Ok(())
    }

    pub fn get_preset(&self, name: &str) -> Option<&Preset> {
        self.presets.get(&name.to_lowercase())
    }

    pub fn sample_toml() -> &'static str {
        r#"# flac2x configuration file

[defaults]
# output = "."
# torrent_dir = "."
dither = "triangular"     # triangular | triangular_hp | shibata | lipshitz | none
force_44k = false         # true to always downsample to 44.1 kHz instead of 48 kHz
copy_other = true         # copy non-audio files (artwork, logs, cues)
skip_dots = true          # skip dotfiles like .DS_Store
skip_logs = false
skip_cues = false
# dir_template = "{name} [{format}]"

# Add custom presets or override built-in ones (v0, 320, v2, v8, opus, aac, alac, flac16, flac):
[presets.opus128]
ext = "opus"
label = "Opus-128"
codec = "libopus"
args = ["-b:a", "128k", "-vbr", "on"]
copy_artwork = false

# Optional named tracker profiles (use with --tracker-profile <name>):
# [trackers.mytracker]
# announce = ["https://tracker.example/announce"]
# private = true
# source = "MYT"
# no_date = false
"#
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_presets_exist() {
        let cfg = Config::builtin();
        for name in [
            "v0", "320", "v2", "v8", "opus", "aac", "alac", "flac16", "flac",
        ] {
            assert!(cfg.get_preset(name).is_some(), "missing preset {name}");
        }
    }

    #[test]
    fn merge_toml_adds_and_overrides_presets_and_trackers() {
        let mut cfg = Config::builtin();
        let custom = r#"
[defaults]
dither = "shibata"
force_44k = true

[presets.opus128]
ext = "opus"
label = "Opus-128"
codec = "libopus"
args = ["-b:a", "128k"]
copy_artwork = false

[presets.V0]
ext = "mp3"
label = "MP3-V0"
codec = "libmp3lame"
args = ["-q:a", "0"]
max_sample_rate = 48000
copy_artwork = true
id3v2_v3 = true

[trackers.home]
announce = ["https://example.invalid/announce"]
private = true
source = "HOME"
"#;
        cfg.merge_toml(custom).unwrap();
        assert_eq!(cfg.defaults.dither, DitherMethod::Shibata);
        assert!(cfg.defaults.force_44k);
        assert_eq!(cfg.get_preset("v0").unwrap().label, "MP3-V0");
        assert_eq!(cfg.get_preset("opus128").unwrap().ext, "opus");
        assert!(cfg.get_preset("320").is_some());

        let tr = cfg.trackers.get("home").unwrap();
        assert!(tr.private);
        assert_eq!(tr.source.as_deref(), Some("HOME"));
        assert_eq!(tr.announce, vec!["https://example.invalid/announce"]);
    }
}

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use thiserror::Error;

use crate::cli::DitherMethod;
use crate::config::Preset;

#[derive(Debug, Error)]
pub enum FlacError {
    #[error("I/O error reading FLAC header: {0}")]
    Io(#[from] io::Error),
    #[error("not a valid FLAC file (missing fLaC marker)")]
    InvalidMagic,
    #[error("invalid FLAC STREAMINFO block")]
    InvalidStreamInfo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlacInfo {
    pub sample_rate: u32,
    pub channels: u8,
    pub bits_per_sample: u8,
    pub total_samples: u64,
}

impl FlacInfo {
    pub fn is_hires(&self) -> bool {
        self.bits_per_sample > 16 || self.sample_rate > 48_000
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownsampleOpts {
    pub enable_downsample: bool,
    pub force_44k: bool,
    pub dither: DitherMethod,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResamplePlan {
    pub target_sample_rate: Option<u32>,
    pub target_bit_depth: Option<u8>,
    pub dither: DitherMethod,
}

impl ResamplePlan {
    pub fn is_noop(&self) -> bool {
        self.target_sample_rate.is_none() && self.target_bit_depth.is_none()
    }
}

pub fn parse_flac_info(path: &Path) -> Result<FlacInfo, FlacError> {
    let file = File::open(path)?;
    parse_flac_info_from_reader(file)
}

pub fn parse_flac_info_from_reader<R: Read>(mut reader: R) -> Result<FlacInfo, FlacError> {
    let mut magic = [0u8; 4];
    reader.read_exact(&mut magic)?;

    // Some FLAC files in the wild are prepended with an ID3v2 tag; skip it cleanly.
    if &magic[..3] == b"ID3" {
        let mut rest_id3_header = [0u8; 6];
        reader.read_exact(&mut rest_id3_header)?;
        let flags = rest_id3_header[1];
        let size = ((rest_id3_header[2] as u64 & 0x7F) << 21)
            | ((rest_id3_header[3] as u64 & 0x7F) << 14)
            | ((rest_id3_header[4] as u64 & 0x7F) << 7)
            | (rest_id3_header[5] as u64 & 0x7F);
        let footer = if (flags & 0x10) != 0 { 10 } else { 0 };
        io::copy(&mut reader.by_ref().take(size + footer), &mut io::sink())?;
        reader.read_exact(&mut magic)?;
    }

    if &magic != b"fLaC" {
        return Err(FlacError::InvalidMagic);
    }

    let mut block_header = [0u8; 4];
    reader.read_exact(&mut block_header)?;
    let block_type = block_header[0] & 0x7F;
    let block_len = ((block_header[1] as usize) << 16)
        | ((block_header[2] as usize) << 8)
        | (block_header[3] as usize);

    // Per RFC 9639, STREAMINFO (type 0) must be the first metadata block and 34 bytes long.
    if block_type != 0 || block_len < 34 {
        return Err(FlacError::InvalidStreamInfo);
    }

    let mut streaminfo = [0u8; 34];
    reader.read_exact(&mut streaminfo)?;

    // Bytes 10..18 pack:
    //   sample_rate:     20 bits
    //   channels - 1:     3 bits
    //   bps - 1:          5 bits
    //   total_samples:   36 bits
    let packed = u64::from_be_bytes(streaminfo[10..18].try_into().unwrap());
    let sample_rate = (packed >> 44) as u32;
    let channels = (((packed >> 41) & 0x7) + 1) as u8;
    let bits_per_sample = (((packed >> 36) & 0x1F) + 1) as u8;
    let total_samples = packed & 0x000F_FFFF_FFFF;

    if sample_rate == 0 {
        return Err(FlacError::InvalidStreamInfo);
    }

    Ok(FlacInfo {
        sample_rate,
        channels,
        bits_per_sample,
        total_samples,
    })
}

/// Compute whether resampling and/or 16-bit dithering should be applied for a given preset.
///
/// Design rules:
/// - Lossy codecs never truncate/dither to 16-bit; they only resample if the source exceeds
///   the codec's `max_sample_rate` (e.g. >48 kHz for MP3/AAC).
/// - 16-bit lossless targets (`flac16`, or `flac` with `--downsample`) only resample/dither
///   when the input is hi-res (`>16-bit` or `>48 kHz`), or when `--force-44k` is explicitly set.
/// - Sample rate downsampling prefers exact integer multiples:
///   - `88.2 / 176.4 kHz` -> `44.1 kHz`
///   - `96 / 192 kHz`     -> `48 kHz` (unless `--force-44k`)
pub fn plan_resample(info: &FlacInfo, preset: &Preset, opts: &DownsampleOpts) -> ResamplePlan {
    let want_16bit =
        preset.target_bit_depth == Some(16) || (opts.enable_downsample && preset.codec == "flac");

    let max_rate = if want_16bit {
        Some(preset.max_sample_rate.unwrap_or(48_000))
    } else {
        preset.max_sample_rate
    };

    let target_sample_rate = if want_16bit && opts.force_44k && info.sample_rate != 44_100 {
        Some(44_100)
    } else if let Some(max_sr) = max_rate
        && info.sample_rate > max_sr
    {
        if opts.force_44k || info.sample_rate.is_multiple_of(44_100) {
            Some(44_100)
        } else {
            Some(48_000)
        }
    } else {
        None
    };

    let target_bit_depth =
        if want_16bit && (info.bits_per_sample > 16 || target_sample_rate.is_some()) {
            Some(16)
        } else {
            None
        };

    let dither = if target_bit_depth == Some(16) {
        opts.dither
    } else {
        DitherMethod::None
    };

    ResamplePlan {
        target_sample_rate,
        target_bit_depth,
        dither,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn make_synthetic_flac_header(
        sample_rate: u32,
        channels: u8,
        bps: u8,
        total_samples: u64,
    ) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"fLaC");
        // Last metadata block (0x80) | STREAMINFO (0x00), length = 34
        buf.extend_from_slice(&[0x80, 0x00, 0x00, 34]);
        let mut si = [0u8; 34];
        let packed = ((sample_rate as u64) << 44)
            | (((channels - 1) as u64) << 41)
            | (((bps - 1) as u64) << 36)
            | (total_samples & 0x000F_FFFF_FFFF);
        si[10..18].copy_from_slice(&packed.to_be_bytes());
        buf.extend_from_slice(&si);
        buf
    }

    #[test]
    fn parses_standard_and_hires_streaminfo() {
        let h1 = make_synthetic_flac_header(44_100, 2, 16, 123_456);
        let info1 = parse_flac_info_from_reader(&h1[..]).unwrap();
        assert_eq!(info1.sample_rate, 44_100);
        assert_eq!(info1.channels, 2);
        assert_eq!(info1.bits_per_sample, 16);
        assert_eq!(info1.total_samples, 123_456);
        assert!(!info1.is_hires());

        let h2 = make_synthetic_flac_header(96_000, 2, 24, 9_999_999);
        let info2 = parse_flac_info_from_reader(&h2[..]).unwrap();
        assert_eq!(info2.sample_rate, 96_000);
        assert_eq!(info2.bits_per_sample, 24);
        assert!(info2.is_hires());
    }

    #[test]
    fn skips_leading_id3v2_tag() {
        let mut buf = Vec::new();
        // ID3v2.3 header with 5-byte payload
        buf.extend_from_slice(b"ID3");
        buf.extend_from_slice(&[3, 0, 0, 0, 0, 0, 5]);
        buf.extend_from_slice(b"hello");
        buf.extend_from_slice(&make_synthetic_flac_header(88_200, 2, 24, 42));

        let info = parse_flac_info_from_reader(&buf[..]).unwrap();
        assert_eq!(info.sample_rate, 88_200);
        assert_eq!(info.bits_per_sample, 24);
    }

    #[test]
    fn rejects_non_flac() {
        let err = parse_flac_info_from_reader(&b"RIFF12345678"[..]).unwrap_err();
        assert!(matches!(err, FlacError::InvalidMagic));
    }

    #[test]
    fn smart_resample_targets_integer_multiples() {
        let cfg = Config::builtin();
        let flac16 = cfg.get_preset("flac16").unwrap();
        let v0 = cfg.get_preset("v0").unwrap();
        let opts = DownsampleOpts {
            enable_downsample: false,
            force_44k: false,
            dither: DitherMethod::Triangular,
        };

        // 16/44.1 -> noop for flac16
        let cd = FlacInfo {
            sample_rate: 44_100,
            channels: 2,
            bits_per_sample: 16,
            total_samples: 1000,
        };
        assert!(plan_resample(&cd, flac16, &opts).is_noop());

        // 24/96 -> 16/48 + dither for flac16; 48kHz (no 16-bit truncation) for v0
        let hr96 = FlacInfo {
            sample_rate: 96_000,
            channels: 2,
            bits_per_sample: 24,
            total_samples: 1000,
        };
        let p_flac = plan_resample(&hr96, flac16, &opts);
        assert_eq!(p_flac.target_sample_rate, Some(48_000));
        assert_eq!(p_flac.target_bit_depth, Some(16));
        assert_eq!(p_flac.dither, DitherMethod::Triangular);

        let p_v0 = plan_resample(&hr96, v0, &opts);
        assert_eq!(p_v0.target_sample_rate, Some(48_000));
        assert_eq!(p_v0.target_bit_depth, None);
        assert_eq!(p_v0.dither, DitherMethod::None);

        // 24/88.2 -> 16/44.1
        let hr88 = FlacInfo {
            sample_rate: 88_200,
            channels: 2,
            bits_per_sample: 24,
            total_samples: 1000,
        };
        assert_eq!(
            plan_resample(&hr88, flac16, &opts).target_sample_rate,
            Some(44_100)
        );

        // --force-44k turns 24/96 into 16/44.1
        let force_opts = DownsampleOpts {
            force_44k: true,
            ..opts
        };
        assert_eq!(
            plan_resample(&hr96, flac16, &force_opts).target_sample_rate,
            Some(44_100)
        );
    }
}

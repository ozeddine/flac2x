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
    pub bits_per_sample: u8,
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
    parse_flac_info_from_reader(File::open(path)?)
}

fn parse_flac_info_from_reader<R: Read>(mut reader: R) -> Result<FlacInfo, FlacError> {
    let mut magic = [0u8; 4];
    reader.read_exact(&mut magic)?;

    // Some FLAC files in the wild are prepended with an ID3v2 tag; skip it cleanly.
    if &magic[..3] == b"ID3" {
        let mut rest_id3_header = [0u8; 6];
        reader.read_exact(&mut rest_id3_header)?;
        let flags = rest_id3_header[1];
        // The tag size is "synchsafe": 7 bits per byte.
        let size = rest_id3_header[2..]
            .iter()
            .fold(0u64, |acc, &b| (acc << 7) | u64::from(b & 0x7F));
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
    let block_len = u32::from_be_bytes([0, block_header[1], block_header[2], block_header[3]]);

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
    let bits_per_sample = (((packed >> 36) & 0x1F) + 1) as u8;

    if sample_rate == 0 {
        return Err(FlacError::InvalidStreamInfo);
    }

    Ok(FlacInfo {
        sample_rate,
        bits_per_sample,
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

    let max_rate = preset.max_sample_rate.or(want_16bit.then_some(48_000));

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
        (want_16bit && (info.bits_per_sample > 16 || target_sample_rate.is_some())).then_some(16);

    let dither = if target_bit_depth.is_some() {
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

    fn make_synthetic_flac_header(sample_rate: u32, bps: u8) -> Vec<u8> {
        // Last metadata block (0x80) | STREAMINFO (0x00), length = 34
        let mut buf = b"fLaC\x80\x00\x00\x22".to_vec();
        let mut si = [0u8; 34];
        // Fill the neighbouring fields (stereo, 123,456 samples) so bad masking shows up.
        let packed =
            (u64::from(sample_rate) << 44) | (1 << 41) | (u64::from(bps - 1) << 36) | 123_456;
        si[10..18].copy_from_slice(&packed.to_be_bytes());
        buf.extend_from_slice(&si);
        buf
    }

    #[test]
    fn parses_standard_and_hires_streaminfo() {
        for (sample_rate, bits_per_sample) in [(44_100, 16), (96_000, 24)] {
            let header = make_synthetic_flac_header(sample_rate, bits_per_sample);
            assert_eq!(
                parse_flac_info_from_reader(&header[..]).unwrap(),
                FlacInfo {
                    sample_rate,
                    bits_per_sample
                }
            );
        }
    }

    #[test]
    fn skips_leading_id3v2_tag() {
        let mut buf = Vec::new();
        // ID3v2.3 header with 5-byte payload
        buf.extend_from_slice(b"ID3");
        buf.extend_from_slice(&[3, 0, 0, 0, 0, 0, 5]);
        buf.extend_from_slice(b"hello");
        buf.extend_from_slice(&make_synthetic_flac_header(88_200, 24));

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
            bits_per_sample: 16,
        };
        assert!(plan_resample(&cd, flac16, &opts).is_noop());

        // 24/96 -> 16/48 + dither for flac16; 48kHz (no 16-bit truncation) for v0
        let hr96 = FlacInfo {
            sample_rate: 96_000,
            bits_per_sample: 24,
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
            bits_per_sample: 24,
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

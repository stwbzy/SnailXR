//! Codec capability resolution and 10-bit pixel-format policy for the frame host.
#![forbid(unsafe_code)]

use snail_codec::VideoCodec;
use snail_gpu::{PixelFormat, VaapiCodec, ZeroCopyVideoSession};
use snail_protocol::{CodecId, CodecSet, ColorDepth};

use crate::control::CodecPreference;

pub(super) fn video_codec_for(codec: CodecId) -> Result<VideoCodec, String> {
    VideoCodec::from_codec_id(codec).map_err(|error| error.to_string())
}

pub(super) fn vaapi_codec_for(codec: CodecId) -> Result<VaapiCodec, String> {
    if codec == CodecId::HEVC {
        Ok(VaapiCodec::Hevc)
    } else if codec == CodecId::AVC {
        Ok(VaapiCodec::H264)
    } else if codec == CodecId::AV1 {
        Ok(VaapiCodec::Av1)
    } else {
        Err(format!("unsupported VA-API codec {codec:?}"))
    }
}

pub(super) fn session_video_codec(session: &ZeroCopyVideoSession) -> VideoCodec {
    match session.codec() {
        VaapiCodec::H264 => VideoCodec::Avc,
        VaapiCodec::Hevc => VideoCodec::Hevc,
        VaapiCodec::Av1 => VideoCodec::Av1,
    }
}

/// Reads whether the optional 10-bit pipeline is requested via `SNAILXR_10BIT`.
pub fn ten_bit_requested_from_env() -> bool {
    parse_ten_bit_env(std::env::var("SNAILXR_10BIT").ok().as_deref())
}

pub(super) fn parse_ten_bit_env(raw: Option<&str>) -> bool {
    matches!(
        raw.map(str::trim).map(str::to_ascii_lowercase).as_deref(),
        Some("1" | "true" | "yes" | "on" | "10" | "p010")
    )
}

pub(super) const fn pixel_format_for_depth(depth: ColorDepth) -> PixelFormat {
    match depth {
        ColorDepth::Bit8 => PixelFormat::Nv12,
        ColorDepth::Bit10 => PixelFormat::P010,
    }
}

/// Resolves a [`CodecPreference`] against the PC's hardware capabilities and the
/// connected headset's advertised codecs (when a session is active).
pub fn resolve_codec_for_caps(
    pref: CodecPreference,
    hardware_codecs: CodecSet,
    headset_codecs: Option<CodecSet>,
) -> Result<CodecId, String> {
    match pref {
        CodecPreference::Auto => {
            let available =
                headset_codecs.map_or(hardware_codecs, |hs| hardware_codecs.intersection(hs));
            if available.contains(CodecId::HEVC) {
                Ok(CodecId::HEVC)
            } else if available.contains(CodecId::AVC) {
                Ok(CodecId::AVC)
            } else {
                Err("no common video codec between PC GPU and connected headset".to_string())
            }
        }
        CodecPreference::Avc => {
            if !hardware_codecs.contains(CodecId::AVC) {
                return Err("PC GPU does not support H.264/AVC".to_string());
            }
            if let Some(hs) = headset_codecs {
                if !hs.contains(CodecId::AVC) {
                    return Err("connected headset does not support H.264/AVC".to_string());
                }
            }
            Ok(CodecId::AVC)
        }
        CodecPreference::Hevc => {
            if !hardware_codecs.contains(CodecId::HEVC) {
                return Err("PC GPU does not support HEVC".to_string());
            }
            if let Some(hs) = headset_codecs {
                if !hs.contains(CodecId::HEVC) {
                    return Err("connected headset does not support HEVC".to_string());
                }
            }
            Ok(CodecId::HEVC)
        }
        CodecPreference::Av1 => {
            if !hardware_codecs.contains(CodecId::AV1) {
                return Err("PC GPU does not support AV1".to_string());
            }
            if let Some(hs) = headset_codecs {
                if !hs.contains(CodecId::AV1) {
                    // Decision D4: fall back to Auto (HEVC -> AVC) with a warning
                    // when the connected headset does not advertise AV1.
                    eprintln!(
                        "warning: codec=av1 requested, but connected headset does not advertise AV1; falling back to Auto"
                    );
                    return resolve_codec_for_caps(
                        CodecPreference::Auto,
                        hardware_codecs,
                        headset_codecs,
                    );
                }
            }
            Ok(CodecId::AV1)
        }
    }
}

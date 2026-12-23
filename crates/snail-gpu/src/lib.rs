#![doc = include_str!("../README.md")]

#[cfg(not(target_os = "linux"))]
compile_error!("snail-gpu currently supports Linux hosts only");

mod bitstream_pool;
#[allow(unsafe_code)]
mod capture;
#[allow(unsafe_code)]
mod depth;
#[allow(unsafe_code)]
mod device;
#[allow(unsafe_code)]
pub mod dmabuf;
#[allow(unsafe_code)]
mod encoder;
#[allow(unsafe_code)]
mod eye_readback;
#[allow(unsafe_code)]
mod hsaa;
#[allow(unsafe_code)]
mod hsaa_motion;
#[cfg(test)]
#[allow(unsafe_code)]
mod lavapipe_smoke;
#[allow(unsafe_code)]
mod live_encoder;
#[allow(unsafe_code)]
mod luma_readback;
#[allow(unsafe_code)]
mod motion;
#[allow(unsafe_code)]
pub mod nvenc_encoder;
pub mod sampling;
#[allow(unsafe_code)]
mod scene;
#[allow(unsafe_code)]
pub mod spectator;
#[allow(unsafe_code)]
pub mod vaapi_encoder;
#[allow(unsafe_code)]
pub mod vk_video_encoder;

pub use dmabuf::{
    configured_encoder_preference, import_dmabuf_image, parse_encoder_preference,
    supports_zero_copy_codec, supports_zero_copy_codec_with_format, CompositedEncodeTimings,
    CompositorRenderParams, DesktopCompose, DesktopCursor, DynamicSbsNv12Pipeline,
    EncodeBackendKind, EncoderPreference, ExportedDmaBufRgba, ExternalDmaBufPlaneDesc,
    ImportedDmaBufImage, NvencNv12Target, OverlayRenderQuad, VaapiNv12Target, VkVideoNv12Target,
    ZeroCopyVaapiSession, ZeroCopyVideoSession,
};
pub use nvenc_encoder::{
    normalize_nvenc_av1_au, supports_any_nvenc_codec, supports_any_nvenc_codec_with_format,
    supports_nvenc_codec, supports_nvenc_codec_with_format, NvencCudaEncoder,
};
pub use sampling::{
    luma_edge_contrast_score, I420Frame, I420Geometry, I420Resampler, ResampleQuality,
    SamplingError, SamplingStats,
};
pub use vaapi_encoder::{
    supports_vaapi_codec, supports_vaapi_codec_with_format, PixelFormat, VaapiCodec,
    VaapiDmaBufEncoder, VaapiSurfaceDescriptor, VaapiTuning, FINE_CHROMA_QP_BOOST,
};
pub use vk_video_encoder::{supports_vk_video_codec_with_format, VkVideoEncoder};

mod staging;

pub use bitstream_pool::recycle_bitstream;
pub use capture::{CapturePool, CaptureReport, CapturedEye, SubmitResult};
pub use depth::STAGES as DEPTH_STAGES;
pub use device::{
    discover_render_node, scanout_vk_format, select_hardware, DiscoveredRenderNode, GpuDevice,
    GpuError, GpuImage, PciBusInfo, DEFAULT_RENDER_NODE,
};
pub use encoder::{
    encode_finite_avc, verify_avc_bt709_vui, verify_finite_avc_decode, EncodedAccessUnit,
    EncoderFrame, EncoderReport, HardwareAvcBackend,
};
pub use hsaa::{GpuHsaa, GpuHsaaOutput, GpuHsaaTiming, HsaaMotionSeed};
pub use live_encoder::{StreamingAvcEncoder, StreamingEncoderReport};
pub use motion::{GpuMotionEstimator, GpuMotionTiming, HeadPose};
pub use scene::{CalibrationScene, SceneEye};
pub use spectator::{
    camera_to_eye, quat_to_matrix, spectator_fov, SpectatorRenderer, SpectatorView,
    SPECTATOR_CANVAS_SLOTS, SPECTATOR_FOV_ZOOM,
};
pub use staging::{rgba_stereo_to_nv12, StagingError};

/// Maximum laboratory image storage, before bounded slot duplication.
pub const MAX_RGBA_BYTES: usize = 16 * 1024 * 1024;

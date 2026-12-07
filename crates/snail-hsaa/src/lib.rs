#![doc = include_str!("../README.md")]

pub mod accumulate;
pub mod color;
pub mod image;
pub mod jitter;
pub mod metrics;
pub mod motion;
pub mod view;

pub use accumulate::{
    frame_params, view_params, view_params_with_motion_layout, FrameInput, FrameStats, Hsaa,
    HsaaConfig, HsaaError,
};
pub use image::{Image, ImageError, Rgb};
pub use jitter::{
    angular_amplitude_deg, halton, jitter_rotation, jitter_tangents, Jitter, JitterSequence,
    DEFAULT_PHASES, LIVE_PHASES, MAX_AMPLITUDE_PX,
};
pub use metrics::{
    edge_acutance, flicker, flip_mean, linear_to_srgb, mean_abs_luma_error, psnr, srgb_to_linear,
    wake_error_srgb, EdgeScore, WakeError, VR_DEFAULT_PPD,
};
pub use motion::MotionGrid;
pub use view::{EyeView, ViewMap};

pub use snail_ssw::{EyeIntrinsics, Quat};

/// The per-pixel kernel shared with the GPU.
pub use snail_hsaa_kernel as kernel;

/// [`kernel::Math`] on the CPU, from `std`.
pub struct StdMath;

impl kernel::Math for StdMath {
    #[inline]
    fn floor(x: f32) -> f32 {
        x.floor()
    }
    #[inline]
    fn sqrt(x: f32) -> f32 {
        x.sqrt()
    }
    #[inline]
    fn exp(x: f32) -> f32 {
        x.exp()
    }
}

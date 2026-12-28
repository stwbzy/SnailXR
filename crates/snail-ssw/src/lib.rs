#![doc = include_str!("../README.md")]

pub mod codec;
pub mod decision;
pub mod depth;
pub mod depth_wire;
pub mod estimate;
pub mod field;
pub mod geometry;
pub mod hand_path;
mod hands;
mod hands_wire;
pub mod pacing;
mod panels;
pub mod plane;
pub mod reflex;
pub mod settle;
pub mod stick;
pub mod testscene;
pub mod warp;

pub use codec::{
    budget_bytes_per_field, decode_payload, decode_with_depth, decode_with_hands, encode_payload,
    encode_with_depth, field_budget_kbps, fit_to_budget, CodecError, Encoding, FittedField,
    MAX_BUDGET_KBPS, MAX_FIELD_PAYLOAD, MAX_MOTION_CHUNKS, MOTION_CHUNK_BYTES,
};
pub use decision::{
    decide, extrapolation_ratio, Decision, FieldInfo, PresentedFrame, RefreshContext, SkipBucket,
    SkipReason, SswCounters, DEAD_FRAME_NS, EXTRAPOLATION_HEADROOM, MAX_LINEAR_NS, STALE_FRAME_NS,
};
pub use depth::{
    attach_to_head, compensate_head, estimate_depth, eye_translation, reproject, DepthConfig,
    DepthField, DepthInput, EyeLens,
};
pub use depth_wire::{WireDepth, WIRE_DEPTH_BLOCK_PX, WIRE_DEPTH_TOP, WIRE_MAX_INVERSE};
pub use estimate::{
    calm_penalty, estimate, estimate_compensated, finish, parallel_update, temporal_qpel,
    CompensatedEye, Estimate, EstimateError, EstimatorConfig, EyeInput, EyeRaw, Scan, UPDATES,
};
pub use field::{
    FieldError, FieldShape, MotionField, MAX_CONFIDENCE, MAX_GRID_DIM, MAX_MOTION_FIELD_DECODED,
};
pub use geometry::{prewarp_rotation, EyeIntrinsics, Quat};
pub use hand_path::ControllerPath;
pub use hands::{
    between, HandConfig, HandField, HandFrames, HandMove, HandPicture, HandTracker, PanelMove,
    Rigid, Steered,
};
pub use pacing::{LadderConfig, LadderStage, PacingController, PacingTarget, SswMode, WindowLoad};
pub use plane::{mean_abs_diff, psnr, Plane, PlaneError, PlaneRef};
pub use reflex::{
    frame_supports_reflex2, FieldChoice, LateWarpDecision, Reflex2Counters, Reflex2EyeOrigin,
    UnifiedLateWarp, UnifiedLateWarpConfig,
};
pub use settle::{settle, BlockEvidence, SettleConfig};
pub use stick::{estimate_field_yaw_rad, StickCalibratorConfig, StickHistory, StickTurnCalibrator};
pub use warp::{
    anchor_mask, build_mesh, draw_mesh, draw_mesh_inpainted, mesh_warp, reproject_with_rotation,
    rotate_rodrigues, EyeMesh, HeadMotion, InpaintContext, InpaintStats, MeshVertex,
    ANCHOR_CONFIDENCE, DEFAULT_DEPTH_CUT_THRESHOLD, DEFAULT_DEPTH_GATE_TOLERANCE, HAND_NEARER,
    SHARP_CONFIDENCE,
};

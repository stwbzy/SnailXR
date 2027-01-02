//! Shared world-offset space-drag state machine (`SPACE_DRAG_V1`).
//!
//! Lives in `snail-runtime` so both the native OpenVR runtime (`snail-vrclient`)
//! and the native OpenXR runtime (`snail-openxr-provider`) behave identically.

pub use snail_runtime::{SpaceDrag, SpaceKey};

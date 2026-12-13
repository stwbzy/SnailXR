//! Spout camera for OBS (docs/plans/SPOUT_CAMERA_OBS_PLAN.md): the pure parts
//! shared by the helper (a Windows program inside the game's Wine prefix) and
//! the bridge (Linux), with no `unsafe` and no dependencies, so it builds for
//! both `x86_64-unknown-linux-gnu` and `x86_64-pc-windows-gnu`.
//!
//! - [`sender`]: the Spout2 shared-memory layout and pixel conversion.
//! - [`channel`]: the text protocol between bridge and helper.
//! - [`game`]: finding the running game and the helper's environment.
//!
//! The bridge serves the frames to OBS on [`SPOUT_SOCKET_NAME`] with the
//! existing mirror protocol (`snail_local_ipc::mirror`, SHM mode).

pub mod channel;
pub mod game;
pub mod sender;

/// Socket file name, next to `spectator.sock` in the SnailXR IPC directory.
pub const SPOUT_SOCKET_NAME: &str = "spout.sock";
/// Name of the helper program.
pub const HELPER_EXE: &str = "snail-spout-helper.exe";
/// Ring slots per generation.
pub const RING_SLOTS: u32 = 4;

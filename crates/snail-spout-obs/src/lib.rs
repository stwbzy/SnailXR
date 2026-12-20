//! The «VRChat camera (SnailXR)» OBS source (plan SPT-4).
//!
//! It shows what VRChat publishes over Spout. `snail-spout-bridge` serves
//! `spout.sock` with the SXMR mirror protocol in shared-memory mode; this
//! source connects only while OBS shows it (so nothing runs next to the game
//! otherwise), sends its preferences (`Prefs`), and uploads the newest frame
//! to an OBS texture.
//!
//! - [`state`]: the frame queue and checks, pure and tested.
//! - [`texts`]: Spanish and English strings.
//! - `obs`: hand-written libobs FFI. Nothing links libobs here: the symbols
//!   resolve when this static library is linked into `snailxr-source.so`.
//! - `source`: the OBS callbacks and the socket worker.
//!
//! The C module calls [`snail_spout_register`] from `obs_module_load`.

pub mod state;
pub mod texts;

#[cfg(not(test))]
#[allow(unsafe_code)]
mod obs;
#[cfg(not(test))]
#[allow(unsafe_code)]
mod source;

/// Registers the source with OBS. Called once from the C `obs_module_load`.
#[cfg(not(test))]
#[allow(unsafe_code)]
#[no_mangle]
pub extern "C" fn snail_spout_register() {
    source::register();
}

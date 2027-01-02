//! Everything the SnailXR Server app does that is not drawing a window (ADR-0014).
//!
//! The UI (`apps/snailxr-hub`) and the headless CLI (`snailxr-hub-cli`) are thin
//! layers over this crate, so every behavior here is tested without a screen:
//!
//! * [`paths`]: where SnailXR keeps things, with the same overrides as the shell tools.
//! * [`payload`]: the release the app came in, and installing it for the user.
//! * [`store`]: the app's own settings file (`hub.conf`).
//! * [`net`]: strict IPv4 CIDR handling, because a CIDR ends up inside `sudo` commands.
//! * [`system`]: the only door to the machine (files, commands) so checks can be faked.
//! * [`firewall`]: ufw and firewalld, read without root.
//! * [`preflight`]: read-only system checks, each with the fix to show.
//! * [`scripts`]: the one copyable administrator script (firewall, capture helper, uinput).
//! * [`supervisor`]: starts `snail-capture` then `snail-server`, restarts, stops cleanly.
//! * [`json`]: the small JSON reader/writer for the server's events and the daemon's replies.
//! * [`daemon`]: the supervisor in its own process, with a local socket for the window and the CLI.
//! * [`usb`]: a Quest on a cable: `adb reverse` for the server ports.
//! * [`autostart`]: start the daemon at login (desktop autostart, systemd user unit, or the line to add).
//! * [`obs_plugin`]: the OBS source the release carries, copied into native OBS and/or the Flatpak.
//! * [`roblox_vr`]: the optional Roblox VR companion bridge (Sober read-only + native OpenXR).
//! * [`cli`]: the `doctor | stage | script | run | daemon | ctl | autostart | obs | roblox` commands.
//!
//! The app never runs `sudo` itself: it only generates text for the user to run.

#![warn(missing_docs)]

pub mod autostart;
pub mod cli;
pub mod clock;
pub mod daemon;
pub mod firewall;
pub mod json;
pub mod logfile;
pub mod net;
pub mod obs_plugin;
pub mod paths;
pub mod payload;
pub mod preflight;
pub mod roblox_vr;
pub mod scripts;
pub mod server_link;
pub mod sha256;
pub mod signal;
pub mod store;
pub mod supervisor;
pub mod system;
pub mod usb;

/// TCP port of the server control channel.
pub const CONTROL_PORT: u16 = 39451;
/// UDP port of the discovery beacon.
pub const DISCOVERY_PORT: u16 = 39450;
/// UDP port of video, audio and tracking.
pub const REALTIME_PORT: u16 = 39452;

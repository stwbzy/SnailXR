//! Operator control of a running stream (UX-3).
//!
//! - [`settings`]: stable setting keys, typed values, ranges and snapshots.
//! - [`command`]: typed [`ControlCommand`]s and the stdin grammar.
//! - [`applier`]: [`ControlApplier`], the single place that validates and
//!   applies changes through a [`StreamControl`] backend.
//! - [`config_file`]: `server.conf` (`key=value`, versioned, unknown keys kept).
//! - [`remote`]: the v0.7 `SettingsQuery` / `SettingsUpdate` from the headset,
//!   answered by the same applier as stdin (UX-5).
//! - [`local_socket`]: `control.sock`, the stdin grammar for
//!   `snail-server ctl` (RFC-0010).

pub mod applier;
pub mod command;
pub mod config_file;
pub mod local_socket;
pub mod remote;
pub mod settings;
pub mod settings_json;

pub use applier::{ApplyReport, ControlApplier, SettingOutcome, SettingResult, StreamControl};
pub use command::{
    format_value, parse_command, parse_value, BodyAction, BodyRecordAction, ControlCommand,
    COMMAND_HELP,
};
pub use config_file::{
    default_server_conf_path, load_server_conf, parse_server_conf, render_server_conf,
    render_tracking_conf, resolve_startup_settings, save_server_conf, save_setting, save_settings,
    save_tracking_conf, tracking_conf_path, tracking_proportions, tracking_values, ServerConf,
    TrackingValues, SERVER_CONF_VERSION, TRACKING_KEYS, TRACKING_PROPORTIONS_KEY,
};
pub use local_socket::{
    send_control_line, spawn_control_socket, ControlRequest, ControlSocketGuard,
    CONTROL_SOCKET_NAME,
};
pub use remote::{
    is_audio_setting, is_body_setting, is_desktop_layer_setting, is_foveation_setting,
    is_hand_tracking_setting, is_meta_body_setting, is_mic_setting, is_space_drag_setting,
    is_ssw_setting, is_streamers_setting, is_ten_bit_setting, is_tracking_setting, settings_link,
    snapshot_to_wire, OpenSettingsSession, SessionSettings, SettingsHost, SettingsReply,
    SettingsRequest, MAX_PENDING_SETTINGS_REQUESTS,
};
pub use settings::{
    default_bitrate_kbps_for_eye, desktop_resolution_height, floor_to_wire, parse_resample,
    resample_name, ApplyClass, CodecPreference, RejectReason, ServerSettings, SettingChange,
    SettingEntry, SettingKey, SettingRange, SettingValue, SettingsSnapshot, SswEstimator,
    DESKTOP_RESOLUTION_OPTIONS,
};
pub use settings_json::settings_json;

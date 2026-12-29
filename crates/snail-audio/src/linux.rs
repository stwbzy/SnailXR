//! Linux PipeWire / PulseAudio virtual audio drivers (`snailXR (Audio)` and
//! `snailXR (Microphone)`), automatic default sink/source switching, and
//! runtime `libpulse.so.0` 5 ms PCM streaming pinned with `PA_STREAM_DONT_MOVE`
//! (ADR-0012, RFC-0008 §5).

use std::collections::VecDeque;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use snail_protocol::{
    AudioPacket, AUDIO_VOLUME_DEFAULT_PERCENT, DEFAULT_AUDIO_FRAME_SAMPLES,
    DEFAULT_AUDIO_SAMPLE_RATE_HZ, MIC_GAIN_DEFAULT_PERCENT,
};

use crate::dsp::{
    apply_gain_le_bytes_in_place, decode_pcm16_le, peak_and_rms_dbfs, SineGenerator,
    DOWNLINK_CHANNELS, DOWNLINK_FRAME_BYTES, UPLINK_MIC_CHANNELS, UPLINK_MIC_FRAME_BYTES,
};
use crate::jitter::{AudioBufferStats, AudioJitterBuffer, DEFAULT_TARGET_PREFILL_FRAMES};

/// Internal PulseAudio/PipeWire sink name for PC → Quest audio.
pub const SNAILXR_AUDIO_SINK_NAME: &str = "snailxr_audio";

static SHUTDOWN_SIGNALED: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_shutdown_signal(_sig: c_int) {
    SHUTDOWN_SIGNALED.store(true, Ordering::Release);
}

/// Installs async-signal-safe `SIGINT`/`SIGTERM` handlers so `snail-server`
/// can unwind cleanly and restore default audio routing on Ctrl-C / `SIGTERM`.
pub fn install_shutdown_signal_handlers() {
    SHUTDOWN_SIGNALED.store(false, Ordering::Release);
    // SAFETY: `handle_shutdown_signal` only performs an async-signal-safe atomic store.
    unsafe {
        libc::signal(
            libc::SIGINT,
            handle_shutdown_signal as *const () as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGTERM,
            handle_shutdown_signal as *const () as libc::sighandler_t,
        );
    }
}

/// Returns `true` once `SIGINT` or `SIGTERM` has been observed.
pub fn shutdown_signaled() -> bool {
    SHUTDOWN_SIGNALED.load(Ordering::Acquire)
}

/// User-facing description shown in desktop sound settings and SteamVR/OpenXR.
pub const SNAILXR_AUDIO_DESCRIPTION: &str = "snailXR (Audio)";

/// Monitor source of [`SNAILXR_AUDIO_SINK_NAME`] captured by `snail-server`.
pub const SNAILXR_AUDIO_MONITOR_SOURCE: &str = "snailxr_audio.monitor";

/// Internal null-sink bridge that `snail-server` writes Quest microphone PCM into.
pub const SNAILXR_MIC_BRIDGE_SINK_NAME: &str = "snailxr_mic_bridge";

/// Internal PulseAudio/PipeWire source name for Quest → PC microphone audio.
pub const SNAILXR_MIC_SOURCE_NAME: &str = "snailxr_microphone";

/// User-facing description shown in desktop sound settings, Proton/Wine, and VRChat.
pub const SNAILXR_MIC_DESCRIPTION: &str = "snailXR (Microphone)";

const SNAILXR_DOWNLINK_STREAM_NAME: &str = "snailXR Downlink Capture";
const SNAILXR_MIC_UPLINK_STREAM_NAME: &str = "snailXR Microphone Uplink";
const SNAILXR_SHUTDOWN_WAKE_STREAM_NAME: &str = "snailXR Shutdown Wake";

const MAX_DOWNLINK_QUEUE_FRAMES: usize = 16;

/// Summary returned by `snail-server audio-check` after verifying virtual device
/// creation, default routing switch/restore, and 48 kHz PCM loopback.
#[derive(Clone, Debug, PartialEq)]
pub struct LinuxAudioCheckReport {
    /// Virtual speaker sink name and description verified in `pactl`.
    pub audio_sink: String,
    /// Virtual microphone source name and description verified in `pactl`.
    pub mic_source: String,
    /// Host default sink before and after restoration.
    pub restored_default_sink: Option<String>,
    /// Host default source before and after restoration.
    pub restored_default_source: Option<String>,
    /// Peak dBFS measured on `snailXR (Audio)` 440 Hz loopback capture.
    pub audio_loopback_peak_dbfs: f32,
    /// RMS dBFS measured on `snailXR (Audio)` 440 Hz loopback capture.
    pub audio_loopback_rms_dbfs: f32,
    /// Peak dBFS measured on `snailXR (Microphone)` 440 Hz loopback capture.
    pub mic_loopback_peak_dbfs: f32,
    /// RMS dBFS measured on `snailXR (Microphone)` 440 Hz loopback capture.
    pub mic_loopback_rms_dbfs: f32,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct ExistingSnailModules {
    audio_sink: Vec<u32>,
    mic_bridge: Vec<u32>,
    mic_source: Vec<u32>,
}

fn parse_snailxr_modules(output: &str) -> ExistingSnailModules {
    let mut found = ExistingSnailModules::default();
    let audio_tok = format!("sink_name={SNAILXR_AUDIO_SINK_NAME}");
    let bridge_tok = format!("sink_name={SNAILXR_MIC_BRIDGE_SINK_NAME}");
    let mic_tok = format!("source_name={SNAILXR_MIC_SOURCE_NAME}");
    for line in output.lines() {
        let mut cols = line.split_whitespace();
        let Some(id_str) = cols.next() else {
            continue;
        };
        let Ok(id) = id_str.parse::<u32>() else {
            continue;
        };
        let mut rest = line.split_whitespace().skip(1);
        if rest.clone().any(|tok| tok == audio_tok) {
            found.audio_sink.push(id);
        } else if rest.clone().any(|tok| tok == bridge_tok) {
            found.mic_bridge.push(id);
        } else if rest.any(|tok| tok == mic_tok) {
            found.mic_source.push(id);
        }
    }
    found
}

fn parse_device_index<'a>(output: &'a str, exact_name: &str) -> Option<&'a str> {
    for line in output.lines() {
        let mut cols = line.split_whitespace();
        let (Some(idx), Some(name)) = (cols.next(), cols.next()) else {
            continue;
        };
        if name == exact_name {
            return Some(idx);
        }
    }
    None
}

fn parse_device_has_streams(output: &str, device_index: &str) -> bool {
    output.lines().any(|line| {
        let mut cols = line.split_whitespace();
        let _stream_id = cols.next();
        cols.next() == Some(device_index)
    })
}

#[derive(Debug, Default, PartialEq, Eq)]
struct SinkInputInfo {
    id: String,
    sink_idx: Option<String>,
    media_name: Option<String>,
    target_object: Option<String>,
}

impl SinkInputInfo {
    fn is_mic_uplink(&self, mic_bridge_idx: Option<&str>) -> bool {
        self.media_name.as_deref() == Some(SNAILXR_MIC_UPLINK_STREAM_NAME)
            || self.target_object.as_deref() == Some(SNAILXR_MIC_BRIDGE_SINK_NAME)
            || matches!(
                (self.sink_idx.as_deref(), mic_bridge_idx),
                (Some(cur), Some(bridge)) if cur == bridge
            )
    }

    fn is_internal_snail_stream(&self, mic_bridge_idx: Option<&str>) -> bool {
        self.is_mic_uplink(mic_bridge_idx)
            || self.media_name.as_deref() == Some(SNAILXR_SHUTDOWN_WAKE_STREAM_NAME)
    }
}

fn parse_quoted_prop_value(line: &str, key: &str) -> Option<String> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix(key)?;
    let rest = rest.trim_start().strip_prefix('=')?;
    let rest = rest.trim();
    let inner = rest.strip_prefix('"')?.strip_suffix('"')?;
    Some(inner.to_string())
}

fn parse_sink_inputs_info(output: &str) -> Vec<SinkInputInfo> {
    let mut entries = Vec::new();
    let mut current: Option<SinkInputInfo> = None;

    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(id_raw) = trimmed.strip_prefix("Sink Input #") {
            if let Some(prev) = current.take() {
                entries.push(prev);
            }
            let id = id_raw.trim();
            if !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) {
                current = Some(SinkInputInfo {
                    id: id.to_string(),
                    ..SinkInputInfo::default()
                });
            }
            continue;
        }
        let Some(entry) = current.as_mut() else {
            continue;
        };
        if let Some(sink_raw) = trimmed.strip_prefix("Sink:") {
            let sink = sink_raw.trim();
            if !sink.is_empty() {
                entry.sink_idx = Some(sink.to_string());
            }
        } else if let Some(val) = parse_quoted_prop_value(trimmed, "media.name") {
            entry.media_name = Some(val);
        } else if let Some(val) = parse_quoted_prop_value(trimmed, "target.object") {
            entry.target_object = Some(val);
        }
    }
    if let Some(prev) = current {
        entries.push(prev);
    }
    entries
}

/// Owns the PipeWire / PulseAudio virtual modules for `snailXR (Audio)` and
/// `snailXR (Microphone)` and restores the user's previous default sink/source
/// on disconnect or [`Drop`].
#[derive(Debug)]
pub struct LinuxVirtualAudioDevices {
    audio_sink_module_id: Option<u32>,
    mic_bridge_module_id: Option<u32>,
    mic_source_module_id: Option<u32>,
    previous_default_sink: Option<String>,
    previous_default_source: Option<String>,
    sink_switched: bool,
    source_switched: bool,
}

impl LinuxVirtualAudioDevices {
    /// Ensures the `snailXR (Audio)` and `snailXR (Microphone)` virtual drivers
    /// exist via `pactl`, adopting live SnailXR modules across server restarts
    /// so open game audio/microphone handles do not break or deadlock.
    ///
    /// When `switch_defaults_now` is `true`, immediately switches the OS default
    /// sink and source to `snailXR (Audio)` and `snailXR (Microphone)`.
    pub fn create(switch_defaults_now: bool) -> Result<Self, String> {
        let previous_default_sink = Self::query_default_device("get-default-sink")
            .filter(|name| !name.starts_with("snailxr_"));
        let previous_default_source = Self::query_default_device("get-default-source")
            .filter(|name| !name.starts_with("snailxr_"));

        let modules_out = Self::run_pactl(&["list", "short", "modules"]).unwrap_or_default();
        let sinks_out = Self::run_pactl(&["list", "short", "sinks"]).unwrap_or_default();
        let sources_out = Self::run_pactl(&["list", "short", "sources"]).unwrap_or_default();
        let existing = parse_snailxr_modules(&modules_out);

        let (audio_sink_module_id, created_audio) = if parse_device_index(
            &sinks_out,
            SNAILXR_AUDIO_SINK_NAME,
        )
        .is_some()
            && !existing.audio_sink.is_empty()
        {
            for &dup_id in &existing.audio_sink[1..] {
                let _ = Self::unload_module(dup_id);
            }
            (existing.audio_sink[0], false)
        } else {
            for &stale_id in &existing.audio_sink {
                let _ = Self::unload_module(stale_id);
            }
            let id = Self::load_module(&[
                "load-module",
                "module-null-sink",
                &format!("sink_name={SNAILXR_AUDIO_SINK_NAME}"),
                "rate=48000",
                "channels=2",
                "format=s16le",
                "channel_map=front-left,front-right",
                &format!(
                    "sink_properties=\"device.description='{SNAILXR_AUDIO_DESCRIPTION}' node.description='{SNAILXR_AUDIO_DESCRIPTION}' media.class='Audio/Sink' device.icon_name='audio-headset' priority.session='100'\""
                ),
            ])?;
            (id, true)
        };

        let bridge_live = parse_device_index(&sinks_out, SNAILXR_MIC_BRIDGE_SINK_NAME).is_some()
            && !existing.mic_bridge.is_empty();
        let mic_live = parse_device_index(&sources_out, SNAILXR_MIC_SOURCE_NAME).is_some()
            && !existing.mic_source.is_empty();

        let (mic_bridge_module_id, mic_source_module_id) = if bridge_live && mic_live {
            for &dup_id in &existing.mic_source[1..] {
                let _ = Self::unload_module(dup_id);
            }
            for &dup_id in &existing.mic_bridge[1..] {
                let _ = Self::unload_module(dup_id);
            }
            (existing.mic_bridge[0], existing.mic_source[0])
        } else if bridge_live {
            for &stale_id in &existing.mic_source {
                let _ = Self::unload_module(stale_id);
            }
            for &dup_id in &existing.mic_bridge[1..] {
                let _ = Self::unload_module(dup_id);
            }
            let bridge_id = existing.mic_bridge[0];
            let mic_id = match Self::load_module(&[
                "load-module",
                "module-remap-source",
                &format!("master={SNAILXR_MIC_BRIDGE_SINK_NAME}.monitor"),
                &format!("source_name={SNAILXR_MIC_SOURCE_NAME}"),
                "rate=48000",
                "channels=1",
                "channel_map=mono",
                "remix=no",
                &format!(
                    "source_properties=\"device.description='{SNAILXR_MIC_DESCRIPTION}' node.description='{SNAILXR_MIC_DESCRIPTION}' device.class='sound' media.class='Audio/Source' device.icon_name='audio-input-microphone'\""
                ),
            ]) {
                Ok(id) => id,
                Err(err) => {
                    if created_audio {
                        let _ = Self::unload_module(audio_sink_module_id);
                    }
                    return Err(err);
                }
            };
            (bridge_id, mic_id)
        } else {
            for &stale_id in &existing.mic_source {
                let _ = Self::unload_module(stale_id);
            }
            for &stale_id in &existing.mic_bridge {
                let _ = Self::unload_module(stale_id);
            }
            let bridge_id = match Self::load_module(&[
                "load-module",
                "module-null-sink",
                &format!("sink_name={SNAILXR_MIC_BRIDGE_SINK_NAME}"),
                "rate=48000",
                "channels=1",
                "format=s16le",
                "channel_map=mono",
                "sink_properties=\"device.description='snailXR Mic Bridge (Internal)' node.description='snailXR Mic Bridge (Internal)' priority.session='0'\"",
            ]) {
                Ok(id) => id,
                Err(err) => {
                    if created_audio {
                        let _ = Self::unload_module(audio_sink_module_id);
                    }
                    return Err(err);
                }
            };
            let mic_id = match Self::load_module(&[
                "load-module",
                "module-remap-source",
                &format!("master={SNAILXR_MIC_BRIDGE_SINK_NAME}.monitor"),
                &format!("source_name={SNAILXR_MIC_SOURCE_NAME}"),
                "rate=48000",
                "channels=1",
                "channel_map=mono",
                "remix=no",
                &format!(
                    "source_properties=\"device.description='{SNAILXR_MIC_DESCRIPTION}' node.description='{SNAILXR_MIC_DESCRIPTION}' device.class='sound' media.class='Audio/Source' device.icon_name='audio-input-microphone'\""
                ),
            ]) {
                Ok(id) => id,
                Err(err) => {
                    let _ = Self::unload_module(bridge_id);
                    if created_audio {
                        let _ = Self::unload_module(audio_sink_module_id);
                    }
                    return Err(err);
                }
            };
            (bridge_id, mic_id)
        };

        // Ensure virtual devices start unmuted at 100% (unity) volume.
        let _ = Self::run_pactl(&["set-sink-mute", SNAILXR_AUDIO_SINK_NAME, "0"]);
        let _ = Self::run_pactl(&["set-sink-volume", SNAILXR_AUDIO_SINK_NAME, "65536"]);
        let _ = Self::run_pactl(&["set-sink-mute", SNAILXR_MIC_BRIDGE_SINK_NAME, "0"]);
        let _ = Self::run_pactl(&["set-sink-volume", SNAILXR_MIC_BRIDGE_SINK_NAME, "65536"]);
        let _ = Self::run_pactl(&["set-source-mute", SNAILXR_MIC_SOURCE_NAME, "0"]);
        let _ = Self::run_pactl(&["set-source-volume", SNAILXR_MIC_SOURCE_NAME, "65536"]);

        let mut devices = Self {
            audio_sink_module_id: Some(audio_sink_module_id),
            mic_bridge_module_id: Some(mic_bridge_module_id),
            mic_source_module_id: Some(mic_source_module_id),
            previous_default_sink,
            previous_default_source,
            sink_switched: false,
            source_switched: false,
        };

        if switch_defaults_now {
            devices.activate_default_routing()?;
        }

        Ok(devices)
    }

    /// Switches the Linux default audio output to `snailXR (Audio)` and default
    /// microphone input to `snailXR (Microphone)`, and moves active playback
    /// streams to `snailXR (Audio)` (excluding internal SnailXR mic-bridge streams).
    pub fn activate_default_routing(&mut self) -> Result<(), String> {
        self.activate_default_routing_for(true, true, true)
    }

    /// Selectively switches default sink and/or default source, optionally moving
    /// existing playback sink-inputs to `snailXR (Audio)`.
    pub fn activate_default_routing_for(
        &mut self,
        switch_sink: bool,
        switch_source: bool,
        move_existing_streams: bool,
    ) -> Result<(), String> {
        if switch_sink {
            if !self.sink_switched {
                if let Some(current_sink) = Self::query_default_device("get-default-sink") {
                    if !current_sink.starts_with("snailxr_") {
                        self.previous_default_sink = Some(current_sink);
                    }
                }
            }
            Self::run_pactl(&["set-default-sink", SNAILXR_AUDIO_SINK_NAME])?;
            self.sink_switched = true;
            if move_existing_streams {
                Self::move_active_sink_inputs_to(SNAILXR_AUDIO_SINK_NAME);
            } else {
                Self::ensure_mic_bridge_streams_pinned();
            }
        }
        if switch_source {
            if !self.source_switched {
                if let Some(current_source) = Self::query_default_device("get-default-source") {
                    if !current_source.starts_with("snailxr_") {
                        self.previous_default_source = Some(current_source);
                    }
                }
            }
            Self::run_pactl(&["set-default-source", SNAILXR_MIC_SOURCE_NAME])?;
            self.source_switched = true;
            if !switch_sink {
                Self::ensure_mic_bridge_streams_pinned();
            }
        }
        Ok(())
    }

    /// Restores the user's previous default audio sink and microphone source.
    pub fn restore_default_routing(&mut self) {
        if self.sink_switched {
            if let Some(ref prev_sink) = self.previous_default_sink {
                let _ = Self::run_pactl(&["set-default-sink", prev_sink]);
                Self::move_active_sink_inputs_to(prev_sink);
            }
            self.sink_switched = false;
        }
        if self.source_switched {
            if let Some(ref prev_source) = self.previous_default_source {
                let _ = Self::run_pactl(&["set-default-source", prev_source]);
            }
            self.source_switched = false;
        }
    }

    /// Restores defaults and unloads all virtual modules early (used before
    /// joining blocking `pa_simple` threads so PipeWire unblocks `pa_simple_read`).
    pub fn teardown_modules(&mut self) {
        let _ = self.teardown_modules_if_unused(false);
    }

    /// Restores default routing and unloads our modules unless `force_keep` is
    /// `true` or an external client (such as Proton/VRChat) still has a stream
    /// open on `snailxr_microphone` or `snailxr_audio`.
    ///
    /// Returns `true` when the modules were kept alive intentionally so a
    /// waiting `pa_simple_read` monitor thread must be nudged to exit.
    pub fn teardown_modules_if_unused(&mut self, force_keep: bool) -> bool {
        self.restore_default_routing();
        if self.mic_source_module_id.is_none()
            && self.mic_bridge_module_id.is_none()
            && self.audio_sink_module_id.is_none()
        {
            return false;
        }
        if force_keep || self.has_external_clients() {
            self.mic_source_module_id = None;
            self.mic_bridge_module_id = None;
            self.audio_sink_module_id = None;
            return true;
        }
        if let Some(id) = self.mic_source_module_id.take() {
            let _ = Self::unload_module(id);
        }
        if let Some(id) = self.mic_bridge_module_id.take() {
            let _ = Self::unload_module(id);
        }
        if let Some(id) = self.audio_sink_module_id.take() {
            let _ = Self::unload_module(id);
        }
        false
    }

    fn has_external_clients(&self) -> bool {
        if let Some(mic_idx) = Self::find_source_index(SNAILXR_MIC_SOURCE_NAME) {
            if let Ok(outputs) = Self::run_pactl(&["list", "short", "source-outputs"]) {
                if parse_device_has_streams(&outputs, &mic_idx) {
                    return true;
                }
            }
        }
        if let Some(sink_idx) = Self::find_sink_index(SNAILXR_AUDIO_SINK_NAME) {
            if let Ok(inputs) = Self::run_pactl(&["list", "short", "sink-inputs"]) {
                if parse_device_has_streams(&inputs, &sink_idx) {
                    return true;
                }
            }
        }
        false
    }

    /// Verifies that `snailxr_audio` and `snailxr_microphone` are currently
    /// registered in the PulseAudio / PipeWire server.
    pub fn verify_devices_present(&self) -> Result<(String, String), String> {
        let sinks = Self::run_pactl(&["list", "short", "sinks"])?;
        let sources = Self::run_pactl(&["list", "short", "sources"])?;
        let sink_line = sinks
            .lines()
            .find(|line| line.contains(SNAILXR_AUDIO_SINK_NAME))
            .ok_or_else(|| format!("virtual sink {SNAILXR_AUDIO_SINK_NAME} not found in pactl"))?
            .to_string();
        let source_line = sources
            .lines()
            .find(|line| line.contains(SNAILXR_MIC_SOURCE_NAME))
            .ok_or_else(|| format!("virtual source {SNAILXR_MIC_SOURCE_NAME} not found in pactl"))?
            .to_string();
        Ok((sink_line, source_line))
    }

    /// Returns the saved pre-SnailXR default sink and source names.
    pub fn previous_defaults(&self) -> (Option<String>, Option<String>) {
        (
            self.previous_default_sink.clone(),
            self.previous_default_source.clone(),
        )
    }

    fn find_sink_index(sink_name: &str) -> Option<String> {
        let sinks = Self::run_pactl(&["list", "short", "sinks"]).ok()?;
        parse_device_index(&sinks, sink_name).map(str::to_string)
    }

    fn find_source_index(source_name: &str) -> Option<String> {
        let sources = Self::run_pactl(&["list", "short", "sources"]).ok()?;
        parse_device_index(&sources, source_name).map(str::to_string)
    }

    fn ensure_mic_bridge_streams_pinned() {
        let Some(mic_bridge_idx) = Self::find_sink_index(SNAILXR_MIC_BRIDGE_SINK_NAME) else {
            return;
        };
        let Ok(verbose) = Self::run_pactl(&["list", "sink-inputs"]) else {
            return;
        };
        for input in parse_sink_inputs_info(&verbose) {
            if input.is_mic_uplink(Some(&mic_bridge_idx))
                && input.sink_idx.as_deref() != Some(mic_bridge_idx.as_str())
            {
                let _ =
                    Self::run_pactl(&["move-sink-input", &input.id, SNAILXR_MIC_BRIDGE_SINK_NAME]);
            }
        }
    }

    fn move_active_sink_inputs_to(target_sink: &str) {
        let mic_bridge_idx = Self::find_sink_index(SNAILXR_MIC_BRIDGE_SINK_NAME);
        let target_idx = Self::find_sink_index(target_sink);
        if let Ok(verbose) = Self::run_pactl(&["list", "sink-inputs"]) {
            for input in parse_sink_inputs_info(&verbose) {
                // Never relocate internal SnailXR microphone bridge or shutdown-wake streams
                // onto `snailxr_audio` or the user's speakers (prevents mic silence & feedback loop).
                if input.is_mic_uplink(mic_bridge_idx.as_deref()) {
                    if let Some(ref bridge) = mic_bridge_idx {
                        if input.sink_idx.as_deref() != Some(bridge.as_str()) {
                            let _ = Self::run_pactl(&[
                                "move-sink-input",
                                &input.id,
                                SNAILXR_MIC_BRIDGE_SINK_NAME,
                            ]);
                        }
                    }
                    continue;
                }
                if input.is_internal_snail_stream(mic_bridge_idx.as_deref()) {
                    continue;
                }
                if let (Some(cur), Some(dst)) = (input.sink_idx.as_deref(), target_idx.as_deref()) {
                    if cur == dst {
                        continue;
                    }
                }
                let _ = Self::run_pactl(&["move-sink-input", &input.id, target_sink]);
            }
            return;
        }
        let Ok(list) = Self::run_pactl(&["list", "short", "sink-inputs"]) else {
            return;
        };
        for line in list.lines() {
            let mut cols = line.split_whitespace();
            let Some(id_str) = cols.next() else {
                continue;
            };
            let sink_idx = cols.next();
            if !id_str.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            if let (Some(cur), Some(bridge)) = (sink_idx, mic_bridge_idx.as_deref()) {
                if cur == bridge {
                    continue;
                }
            }
            if let (Some(cur), Some(dst)) = (sink_idx, target_idx.as_deref()) {
                if cur == dst {
                    continue;
                }
            }
            let _ = Self::run_pactl(&["move-sink-input", id_str, target_sink]);
        }
    }

    fn query_default_device(subcmd: &str) -> Option<String> {
        let out = Self::run_pactl(&[subcmd]).ok()?;
        let trimmed = out.trim();
        if trimmed.is_empty() || trimmed == "@DEFAULT_SINK@" || trimmed == "@DEFAULT_SOURCE@" {
            None
        } else {
            Some(trimmed.to_string())
        }
    }

    fn load_module(args: &[&str]) -> Result<u32, String> {
        let out = Self::run_pactl(args)?;
        out.trim().parse::<u32>().map_err(|err| {
            format!(
                "failed to parse pactl module ID from {:?}: {err}",
                out.trim()
            )
        })
    }

    fn unload_module(id: u32) -> Result<(), String> {
        let id_str = id.to_string();
        Self::run_pactl(&["unload-module", &id_str]).map(|_| ())
    }

    fn run_pactl(args: &[&str]) -> Result<String, String> {
        let output = Command::new("pactl")
            .args(args)
            .output()
            .map_err(|err| format!("failed to execute pactl {:?}: {err}", args))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!(
                "pactl {:?} exited with {}: {}",
                args,
                output.status,
                stderr.trim()
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

impl Drop for LinuxVirtualAudioDevices {
    fn drop(&mut self) {
        self.teardown_modules();
    }
}

// --- Runtime dynamic FFI for libpulse.so.0 (async API wrapped synchronously) ---
//
// Using `libpulse.so.0` directly (rather than `libpulse-simple.so.0`) lets us pass
// `PA_STREAM_DONT_MOVE`, PipeWire `node.dont-move` / `node.dont-reconnect` /
// `node.dont-fallback` / `state.restore-target=false` properties, and a moved-device
// watchdog so WirePlumber / PulseAudio can never silently reroute `snailXR Microphone
// Uplink` onto `snailxr_audio` (which causes mic silence + self-echo in the headset).

const PA_SAMPLE_S16LE: c_int = 3;
const PA_CONTEXT_READY: c_int = 4;
const PA_CONTEXT_FAILED: c_int = 5;
const PA_CONTEXT_TERMINATED: c_int = 6;
const PA_STREAM_READY: c_int = 2;
const PA_STREAM_FAILED: c_int = 3;
const PA_STREAM_TERMINATED: c_int = 4;
const PA_OPERATION_RUNNING: c_int = 0;
const PA_SEEK_RELATIVE: c_int = 0;

const PA_STREAM_INTERPOLATE_TIMING: u32 = 0x0002;
const PA_STREAM_AUTO_TIMING_UPDATE: u32 = 0x0008;
const PA_STREAM_DONT_MOVE: u32 = 0x0200;
const PA_STREAM_ADJUST_LATENCY: u32 = 0x2000;
const PA_STREAM_START_UNMUTED: u32 = 0x1_0000;

#[repr(C)]
struct PaSampleSpec {
    format: c_int,
    rate: u32,
    channels: u8,
}

#[repr(C)]
struct PaBufferAttr {
    maxlength: u32,
    tlength: u32,
    prebuf: u32,
    minreq: u32,
    fragsize: u32,
}

type PaContextNotifyCb = unsafe extern "C" fn(c: *mut c_void, userdata: *mut c_void);
type PaStreamNotifyCb = unsafe extern "C" fn(s: *mut c_void, userdata: *mut c_void);
type PaStreamRequestCb = unsafe extern "C" fn(s: *mut c_void, nbytes: usize, userdata: *mut c_void);
type PaStreamSuccessCb =
    unsafe extern "C" fn(s: *mut c_void, success: c_int, userdata: *mut c_void);

type PaThreadedMainloopNewFn = unsafe extern "C" fn() -> *mut c_void;
type PaThreadedMainloopFreeFn = unsafe extern "C" fn(m: *mut c_void);
type PaThreadedMainloopStartFn = unsafe extern "C" fn(m: *mut c_void) -> c_int;
type PaThreadedMainloopStopFn = unsafe extern "C" fn(m: *mut c_void);
type PaThreadedMainloopLockFn = unsafe extern "C" fn(m: *mut c_void);
type PaThreadedMainloopUnlockFn = unsafe extern "C" fn(m: *mut c_void);
type PaThreadedMainloopWaitFn = unsafe extern "C" fn(m: *mut c_void);
type PaThreadedMainloopSignalFn = unsafe extern "C" fn(m: *mut c_void, wait_for_accept: c_int);
type PaThreadedMainloopGetApiFn = unsafe extern "C" fn(m: *mut c_void) -> *mut c_void;

type PaProplistNewFn = unsafe extern "C" fn() -> *mut c_void;
type PaProplistFreeFn = unsafe extern "C" fn(p: *mut c_void);
type PaProplistSetsFn =
    unsafe extern "C" fn(p: *mut c_void, key: *const c_char, value: *const c_char) -> c_int;

type PaContextNewWithProplistFn = unsafe extern "C" fn(
    mainloop: *mut c_void,
    name: *const c_char,
    proplist: *const c_void,
) -> *mut c_void;
type PaContextUnrefFn = unsafe extern "C" fn(c: *mut c_void);
type PaContextConnectFn = unsafe extern "C" fn(
    c: *mut c_void,
    server: *const c_char,
    flags: u32,
    api: *const c_void,
) -> c_int;
type PaContextDisconnectFn = unsafe extern "C" fn(c: *mut c_void);
type PaContextGetStateFn = unsafe extern "C" fn(c: *const c_void) -> c_int;
type PaContextSetStateCallbackFn =
    unsafe extern "C" fn(c: *mut c_void, cb: Option<PaContextNotifyCb>, userdata: *mut c_void);
type PaContextErrnoFn = unsafe extern "C" fn(c: *const c_void) -> c_int;

type PaStreamNewWithProplistFn = unsafe extern "C" fn(
    c: *mut c_void,
    name: *const c_char,
    ss: *const PaSampleSpec,
    map: *const c_void,
    proplist: *mut c_void,
) -> *mut c_void;
type PaStreamUnrefFn = unsafe extern "C" fn(s: *mut c_void);
type PaStreamGetStateFn = unsafe extern "C" fn(s: *const c_void) -> c_int;
type PaStreamGetDeviceNameFn = unsafe extern "C" fn(s: *const c_void) -> *const c_char;
type PaStreamConnectPlaybackFn = unsafe extern "C" fn(
    s: *mut c_void,
    dev: *const c_char,
    attr: *const PaBufferAttr,
    flags: u32,
    volume: *const c_void,
    sync_stream: *mut c_void,
) -> c_int;
type PaStreamConnectRecordFn = unsafe extern "C" fn(
    s: *mut c_void,
    dev: *const c_char,
    attr: *const PaBufferAttr,
    flags: u32,
) -> c_int;
type PaStreamDisconnectFn = unsafe extern "C" fn(s: *mut c_void) -> c_int;
type PaStreamWriteFn = unsafe extern "C" fn(
    s: *mut c_void,
    data: *const c_void,
    nbytes: usize,
    free_cb: *const c_void,
    offset: i64,
    seek: c_int,
) -> c_int;
type PaStreamPeekFn =
    unsafe extern "C" fn(s: *mut c_void, data: *mut *const c_void, nbytes: *mut usize) -> c_int;
type PaStreamDropFn = unsafe extern "C" fn(s: *mut c_void) -> c_int;
type PaStreamWritableSizeFn = unsafe extern "C" fn(s: *const c_void) -> usize;
type PaStreamFlushFn = unsafe extern "C" fn(
    s: *mut c_void,
    cb: Option<PaStreamSuccessCb>,
    userdata: *mut c_void,
) -> *mut c_void;
type PaStreamSetStateCallbackFn =
    unsafe extern "C" fn(s: *mut c_void, cb: Option<PaStreamNotifyCb>, userdata: *mut c_void);
type PaStreamSetWriteCallbackFn =
    unsafe extern "C" fn(s: *mut c_void, cb: Option<PaStreamRequestCb>, userdata: *mut c_void);
type PaStreamSetReadCallbackFn =
    unsafe extern "C" fn(s: *mut c_void, cb: Option<PaStreamRequestCb>, userdata: *mut c_void);
type PaStreamSetMovedCallbackFn =
    unsafe extern "C" fn(s: *mut c_void, cb: Option<PaStreamNotifyCb>, userdata: *mut c_void);

type PaOperationGetStateFn = unsafe extern "C" fn(o: *const c_void) -> c_int;
type PaOperationUnrefFn = unsafe extern "C" fn(o: *mut c_void);
type PaStrerrorFn = unsafe extern "C" fn(error: c_int) -> *const c_char;

struct PulseApi {
    _handle: *mut c_void,
    pa_threaded_mainloop_new: PaThreadedMainloopNewFn,
    pa_threaded_mainloop_free: PaThreadedMainloopFreeFn,
    pa_threaded_mainloop_start: PaThreadedMainloopStartFn,
    pa_threaded_mainloop_stop: PaThreadedMainloopStopFn,
    pa_threaded_mainloop_lock: PaThreadedMainloopLockFn,
    pa_threaded_mainloop_unlock: PaThreadedMainloopUnlockFn,
    pa_threaded_mainloop_wait: PaThreadedMainloopWaitFn,
    pa_threaded_mainloop_signal: PaThreadedMainloopSignalFn,
    pa_threaded_mainloop_get_api: PaThreadedMainloopGetApiFn,
    pa_proplist_new: PaProplistNewFn,
    pa_proplist_free: PaProplistFreeFn,
    pa_proplist_sets: PaProplistSetsFn,
    pa_context_new_with_proplist: PaContextNewWithProplistFn,
    pa_context_unref: PaContextUnrefFn,
    pa_context_connect: PaContextConnectFn,
    pa_context_disconnect: PaContextDisconnectFn,
    pa_context_get_state: PaContextGetStateFn,
    pa_context_set_state_callback: PaContextSetStateCallbackFn,
    pa_context_errno: PaContextErrnoFn,
    pa_stream_new_with_proplist: PaStreamNewWithProplistFn,
    pa_stream_unref: PaStreamUnrefFn,
    pa_stream_get_state: PaStreamGetStateFn,
    pa_stream_get_device_name: PaStreamGetDeviceNameFn,
    pa_stream_connect_playback: PaStreamConnectPlaybackFn,
    pa_stream_connect_record: PaStreamConnectRecordFn,
    pa_stream_disconnect: PaStreamDisconnectFn,
    pa_stream_write: PaStreamWriteFn,
    pa_stream_peek: PaStreamPeekFn,
    pa_stream_drop: PaStreamDropFn,
    pa_stream_writable_size: PaStreamWritableSizeFn,
    pa_stream_flush: PaStreamFlushFn,
    pa_stream_set_state_callback: PaStreamSetStateCallbackFn,
    pa_stream_set_write_callback: PaStreamSetWriteCallbackFn,
    pa_stream_set_read_callback: PaStreamSetReadCallbackFn,
    pa_stream_set_moved_callback: PaStreamSetMovedCallbackFn,
    pa_operation_get_state: PaOperationGetStateFn,
    pa_operation_unref: PaOperationUnrefFn,
    pa_strerror: Option<PaStrerrorFn>,
}

// SAFETY: The dynamically loaded function pointers and dlopen handle are immutable
// after initialization; each `PulseStream` owns its own mainloop/context/stream.
unsafe impl Send for PulseApi {}
// SAFETY: Function pointers are read-only after `PulseApi::load`.
unsafe impl Sync for PulseApi {}

impl PulseApi {
    fn load() -> Result<Arc<Self>, String> {
        static CACHED: OnceLock<Result<Arc<PulseApi>, String>> = OnceLock::new();
        CACHED.get_or_init(Self::load_uncached).clone()
    }

    fn load_uncached() -> Result<Arc<Self>, String> {
        let lib_names = [c"libpulse.so.0", c"libpulse.so"];
        let mut handle = std::ptr::null_mut();
        for name in lib_names {
            // SAFETY: `name` is a valid NUL-terminated C string literal.
            let h = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW) };
            if !h.is_null() {
                handle = h;
                break;
            }
        }
        if handle.is_null() {
            return Err("could not dlopen libpulse.so.0".to_string());
        }

        unsafe fn load_sym<T>(handle: *mut c_void, sym: &CStr) -> Result<T, String> {
            // SAFETY: `handle` is a valid non-null dlopen handle and `sym` is NUL-terminated.
            let ptr = unsafe { libc::dlsym(handle, sym.as_ptr()) };
            if ptr.is_null() {
                return Err(format!("missing symbol {:?} in libpulse", sym));
            }
            // SAFETY: Caller specifies the exact C ABI function pointer type `T`.
            Ok(unsafe { std::mem::transmute_copy(&ptr) })
        }

        let load_all = || -> Result<Self, String> {
            // SAFETY: Loading documented `pa_*` C ABI entry points from `libpulse.so.0`.
            unsafe {
                Ok(Self {
                    _handle: handle,
                    pa_threaded_mainloop_new: load_sym(handle, c"pa_threaded_mainloop_new")?,
                    pa_threaded_mainloop_free: load_sym(handle, c"pa_threaded_mainloop_free")?,
                    pa_threaded_mainloop_start: load_sym(handle, c"pa_threaded_mainloop_start")?,
                    pa_threaded_mainloop_stop: load_sym(handle, c"pa_threaded_mainloop_stop")?,
                    pa_threaded_mainloop_lock: load_sym(handle, c"pa_threaded_mainloop_lock")?,
                    pa_threaded_mainloop_unlock: load_sym(handle, c"pa_threaded_mainloop_unlock")?,
                    pa_threaded_mainloop_wait: load_sym(handle, c"pa_threaded_mainloop_wait")?,
                    pa_threaded_mainloop_signal: load_sym(handle, c"pa_threaded_mainloop_signal")?,
                    pa_threaded_mainloop_get_api: load_sym(
                        handle,
                        c"pa_threaded_mainloop_get_api",
                    )?,
                    pa_proplist_new: load_sym(handle, c"pa_proplist_new")?,
                    pa_proplist_free: load_sym(handle, c"pa_proplist_free")?,
                    pa_proplist_sets: load_sym(handle, c"pa_proplist_sets")?,
                    pa_context_new_with_proplist: load_sym(
                        handle,
                        c"pa_context_new_with_proplist",
                    )?,
                    pa_context_unref: load_sym(handle, c"pa_context_unref")?,
                    pa_context_connect: load_sym(handle, c"pa_context_connect")?,
                    pa_context_disconnect: load_sym(handle, c"pa_context_disconnect")?,
                    pa_context_get_state: load_sym(handle, c"pa_context_get_state")?,
                    pa_context_set_state_callback: load_sym(
                        handle,
                        c"pa_context_set_state_callback",
                    )?,
                    pa_context_errno: load_sym(handle, c"pa_context_errno")?,
                    pa_stream_new_with_proplist: load_sym(handle, c"pa_stream_new_with_proplist")?,
                    pa_stream_unref: load_sym(handle, c"pa_stream_unref")?,
                    pa_stream_get_state: load_sym(handle, c"pa_stream_get_state")?,
                    pa_stream_get_device_name: load_sym(handle, c"pa_stream_get_device_name")?,
                    pa_stream_connect_playback: load_sym(handle, c"pa_stream_connect_playback")?,
                    pa_stream_connect_record: load_sym(handle, c"pa_stream_connect_record")?,
                    pa_stream_disconnect: load_sym(handle, c"pa_stream_disconnect")?,
                    pa_stream_write: load_sym(handle, c"pa_stream_write")?,
                    pa_stream_peek: load_sym(handle, c"pa_stream_peek")?,
                    pa_stream_drop: load_sym(handle, c"pa_stream_drop")?,
                    pa_stream_writable_size: load_sym(handle, c"pa_stream_writable_size")?,
                    pa_stream_flush: load_sym(handle, c"pa_stream_flush")?,
                    pa_stream_set_state_callback: load_sym(
                        handle,
                        c"pa_stream_set_state_callback",
                    )?,
                    pa_stream_set_write_callback: load_sym(
                        handle,
                        c"pa_stream_set_write_callback",
                    )?,
                    pa_stream_set_read_callback: load_sym(handle, c"pa_stream_set_read_callback")?,
                    pa_stream_set_moved_callback: load_sym(
                        handle,
                        c"pa_stream_set_moved_callback",
                    )?,
                    pa_operation_get_state: load_sym(handle, c"pa_operation_get_state")?,
                    pa_operation_unref: load_sym(handle, c"pa_operation_unref")?,
                    pa_strerror: load_sym(handle, c"pa_strerror").ok(),
                })
            }
        };

        match load_all() {
            Ok(api) => Ok(Arc::new(api)),
            Err(err) => {
                // SAFETY: Clean up dlopen handle on symbol-resolution failure.
                unsafe {
                    libc::dlclose(handle);
                }
                Err(err)
            }
        }
    }

    fn strerror(&self, err: c_int) -> String {
        if let Some(f) = self.pa_strerror {
            // SAFETY: `pa_strerror` returns a static NUL-terminated string for any int code.
            let ptr = unsafe { f(err) };
            if !ptr.is_null() {
                // SAFETY: `ptr` is non-null and NUL-terminated.
                return unsafe { CStr::from_ptr(ptr) }
                    .to_string_lossy()
                    .into_owned();
            }
        }
        format!("pa_error({err})")
    }
}

fn device_name_matches(expected: &str, actual: &str) -> bool {
    actual == expected
}

struct StreamCallbackState {
    api: Arc<PulseApi>,
    mainloop: *mut c_void,
    expected_device: String,
    moved_away: AtomicBool,
}

unsafe extern "C" fn context_state_cb(_c: *mut c_void, userdata: *mut c_void) {
    if userdata.is_null() {
        return;
    }
    // SAFETY: `userdata` stays valid until `pa_threaded_mainloop_stop` joins the loop thread.
    let state = unsafe { &*userdata.cast::<StreamCallbackState>() };
    // SAFETY: Called from the mainloop thread with the mainloop lock held.
    unsafe { (state.api.pa_threaded_mainloop_signal)(state.mainloop, 0) };
}

unsafe extern "C" fn stream_state_cb(_s: *mut c_void, userdata: *mut c_void) {
    // SAFETY: Identical signaling contract to `context_state_cb`.
    unsafe { context_state_cb(_s, userdata) };
}

unsafe extern "C" fn stream_request_cb(_s: *mut c_void, _nbytes: usize, userdata: *mut c_void) {
    // SAFETY: Identical signaling contract to `context_state_cb`.
    unsafe { context_state_cb(_s, userdata) };
}

unsafe extern "C" fn stream_success_cb(_s: *mut c_void, _success: c_int, userdata: *mut c_void) {
    // SAFETY: Identical signaling contract to `context_state_cb`.
    unsafe { context_state_cb(_s, userdata) };
}

unsafe extern "C" fn stream_moved_cb(s: *mut c_void, userdata: *mut c_void) {
    if s.is_null() || userdata.is_null() {
        return;
    }
    // SAFETY: `userdata` stays valid until `pa_threaded_mainloop_stop` joins the loop thread.
    let state = unsafe { &*userdata.cast::<StreamCallbackState>() };
    // SAFETY: `s` is the live `pa_stream` passed into the callback under the mainloop lock.
    let dev_ptr = unsafe { (state.api.pa_stream_get_device_name)(s) };
    let matches = if dev_ptr.is_null() {
        false
    } else {
        // SAFETY: PulseAudio returns a NUL-terminated C string valid during the locked callback.
        let actual = unsafe { CStr::from_ptr(dev_ptr) }.to_string_lossy();
        device_name_matches(&state.expected_device, &actual)
    };
    if !matches {
        state.moved_away.store(true, Ordering::Release);
    }
    // SAFETY: Wake any blocked read/write immediately if the stream moved away.
    unsafe { (state.api.pa_threaded_mainloop_signal)(state.mainloop, 0) };
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StreamDirection {
    Record,
    Playback,
}

struct PulseStream {
    api: Arc<PulseApi>,
    mainloop: *mut c_void,
    mainloop_started: bool,
    context: *mut c_void,
    context_connected: bool,
    stream: *mut c_void,
    stream_connected: bool,
    cb_state: *mut StreamCallbackState,
    sample_frame_bytes: usize,
    read_stash: Vec<u8>,
    read_stash_pos: usize,
}

// SAFETY: A `PulseStream` is owned and accessed by a single worker thread at a time;
// PulseAudio's internal threaded mainloop synchronizes via `pa_threaded_mainloop_lock`.
unsafe impl Send for PulseStream {}

impl PulseStream {
    fn open_record(
        api: Arc<PulseApi>,
        app_name: &str,
        stream_name: &str,
        source_device: &str,
        channels: u8,
        frame_bytes: u32,
    ) -> Result<Self, String> {
        let attr = PaBufferAttr {
            maxlength: frame_bytes * 4,
            tlength: u32::MAX,
            prebuf: u32::MAX,
            minreq: u32::MAX,
            fragsize: frame_bytes,
        };
        Self::open(
            api,
            StreamDirection::Record,
            app_name,
            stream_name,
            source_device,
            channels,
            &attr,
        )
    }

    fn open_playback(
        api: Arc<PulseApi>,
        app_name: &str,
        stream_name: &str,
        sink_device: &str,
        channels: u8,
        frame_bytes: u32,
    ) -> Result<Self, String> {
        let attr = PaBufferAttr {
            maxlength: frame_bytes * 6,
            tlength: frame_bytes * 2,
            prebuf: frame_bytes,
            minreq: frame_bytes,
            fragsize: u32::MAX,
        };
        Self::open(
            api,
            StreamDirection::Playback,
            app_name,
            stream_name,
            sink_device,
            channels,
            &attr,
        )
    }

    fn open(
        api: Arc<PulseApi>,
        direction: StreamDirection,
        app_name: &str,
        stream_name: &str,
        target_device: &str,
        channels: u8,
        attr: &PaBufferAttr,
    ) -> Result<Self, String> {
        let app_c = CString::new(app_name).map_err(|e| e.to_string())?;
        let stream_c = CString::new(stream_name).map_err(|e| e.to_string())?;
        let dev_c = CString::new(target_device).map_err(|e| e.to_string())?;

        // SAFETY: `pa_threaded_mainloop_new` takes no arguments and returns NULL on OOM.
        let mainloop = unsafe { (api.pa_threaded_mainloop_new)() };
        if mainloop.is_null() {
            return Err("pa_threaded_mainloop_new failed".to_string());
        }

        let cb_state = Box::into_raw(Box::new(StreamCallbackState {
            api: Arc::clone(&api),
            mainloop,
            expected_device: target_device.to_string(),
            moved_away: AtomicBool::new(false),
        }));

        let mut this = Self {
            api: Arc::clone(&api),
            mainloop,
            mainloop_started: false,
            context: std::ptr::null_mut(),
            context_connected: false,
            stream: std::ptr::null_mut(),
            stream_connected: false,
            cb_state,
            sample_frame_bytes: usize::from(channels).max(1) * 2,
            read_stash: Vec::new(),
            read_stash_pos: 0,
        };

        // SAFETY: `mainloop` is non-null.
        let ml_api = unsafe { (api.pa_threaded_mainloop_get_api)(mainloop) };
        if ml_api.is_null() {
            return Err("pa_threaded_mainloop_get_api returned null".to_string());
        }

        // SAFETY: Creating a client context with our NUL-terminated application name.
        let context =
            unsafe { (api.pa_context_new_with_proplist)(ml_api, app_c.as_ptr(), std::ptr::null()) };
        if context.is_null() {
            return Err("pa_context_new_with_proplist failed".to_string());
        }
        this.context = context;

        // SAFETY: Registering context state callback before connecting.
        unsafe {
            (api.pa_context_set_state_callback)(
                context,
                Some(context_state_cb),
                cb_state.cast::<c_void>(),
            );
        }

        // SAFETY: Starting the threaded mainloop before locking and connecting.
        if unsafe { (api.pa_threaded_mainloop_start)(mainloop) } < 0 {
            return Err("pa_threaded_mainloop_start failed".to_string());
        }
        this.mainloop_started = true;

        // SAFETY: Holding the mainloop lock for all context/stream setup calls.
        unsafe { (api.pa_threaded_mainloop_lock)(mainloop) };
        let setup_res = (|| -> Result<(), String> {
            // SAFETY: Connecting to the default PulseAudio / PipeWire server.
            let rc =
                unsafe { (api.pa_context_connect)(context, std::ptr::null(), 0, std::ptr::null()) };
            if rc < 0 {
                return Err(this.context_error_locked("pa_context_connect failed"));
            }
            this.context_connected = true;

            loop {
                // SAFETY: Reading context state under the mainloop lock.
                let st = unsafe { (api.pa_context_get_state)(context) };
                match st {
                    PA_CONTEXT_READY => break,
                    PA_CONTEXT_FAILED | PA_CONTEXT_TERMINATED => {
                        return Err(this.context_error_locked("PulseAudio context failed"));
                    }
                    _ => {
                        // SAFETY: Wait releases and re-acquires the mainloop lock.
                        unsafe { (api.pa_threaded_mainloop_wait)(mainloop) };
                    }
                }
            }

            let spec = PaSampleSpec {
                format: PA_SAMPLE_S16LE,
                rate: u32::from(DEFAULT_AUDIO_SAMPLE_RATE_HZ),
                channels,
            };

            // SAFETY: Creating a temporary stream property list freed right after stream creation.
            let proplist = unsafe { (api.pa_proplist_new)() };
            if proplist.is_null() {
                return Err("pa_proplist_new failed".to_string());
            }
            // Pin internal SnailXR streams strictly to their requested virtual devices:
            // prevents WirePlumber `checkFollowDefault` and stream-restore from moving
            // `snailXR Microphone Uplink` onto `snailxr_audio` (speakers).
            for (k, v) in [
                (c"node.dont-move", c"true"),
                (c"node.dont-reconnect", c"true"),
                (c"node.dont-fallback", c"true"),
                (c"state.restore-target", c"false"),
            ] {
                // SAFETY: `proplist` is valid and both `k` and `v` are NUL-terminated literals.
                unsafe {
                    let _ = (api.pa_proplist_sets)(proplist, k.as_ptr(), v.as_ptr());
                }
            }

            // SAFETY: `pa_stream_new_with_proplist` copies `proplist`.
            let stream = unsafe {
                (api.pa_stream_new_with_proplist)(
                    context,
                    stream_c.as_ptr(),
                    &spec,
                    std::ptr::null(),
                    proplist,
                )
            };
            // SAFETY: Free our temporary proplist after `pa_stream_new_with_proplist`.
            unsafe { (api.pa_proplist_free)(proplist) };
            if stream.is_null() {
                return Err(this.context_error_locked("pa_stream_new_with_proplist failed"));
            }
            this.stream = stream;

            // SAFETY: Installing stream callbacks under the mainloop lock.
            unsafe {
                (api.pa_stream_set_state_callback)(
                    stream,
                    Some(stream_state_cb),
                    cb_state.cast::<c_void>(),
                );
                (api.pa_stream_set_moved_callback)(
                    stream,
                    Some(stream_moved_cb),
                    cb_state.cast::<c_void>(),
                );
                match direction {
                    StreamDirection::Record => {
                        (api.pa_stream_set_read_callback)(
                            stream,
                            Some(stream_request_cb),
                            cb_state.cast::<c_void>(),
                        );
                    }
                    StreamDirection::Playback => {
                        (api.pa_stream_set_write_callback)(
                            stream,
                            Some(stream_request_cb),
                            cb_state.cast::<c_void>(),
                        );
                    }
                }
            }

            let base_flags = PA_STREAM_INTERPOLATE_TIMING
                | PA_STREAM_AUTO_TIMING_UPDATE
                | PA_STREAM_DONT_MOVE
                | PA_STREAM_ADJUST_LATENCY;

            let connect_rc = match direction {
                StreamDirection::Record => {
                    // SAFETY: Connecting record stream pinned to `dev_c` with `PA_STREAM_DONT_MOVE`.
                    unsafe {
                        (api.pa_stream_connect_record)(stream, dev_c.as_ptr(), attr, base_flags)
                    }
                }
                StreamDirection::Playback => {
                    // SAFETY: Connecting playback stream pinned to `dev_c` with `PA_STREAM_DONT_MOVE`.
                    unsafe {
                        (api.pa_stream_connect_playback)(
                            stream,
                            dev_c.as_ptr(),
                            attr,
                            base_flags | PA_STREAM_START_UNMUTED,
                            std::ptr::null(),
                            std::ptr::null_mut(),
                        )
                    }
                }
            };
            if connect_rc < 0 {
                return Err(this
                    .context_error_locked(&format!("pa_stream_connect({target_device}) failed")));
            }
            this.stream_connected = true;

            loop {
                // SAFETY: Polling context & stream state under the mainloop lock.
                let ctx_st = unsafe { (api.pa_context_get_state)(context) };
                if ctx_st != PA_CONTEXT_READY {
                    return Err(this.context_error_locked("PulseAudio context disconnected"));
                }
                let st = unsafe { (api.pa_stream_get_state)(stream) };
                match st {
                    PA_STREAM_READY => break,
                    PA_STREAM_FAILED | PA_STREAM_TERMINATED => {
                        return Err(this.context_error_locked(&format!(
                            "stream({target_device}) failed to connect"
                        )));
                    }
                    _ => {
                        // SAFETY: Wait releases and re-acquires the mainloop lock.
                        unsafe { (api.pa_threaded_mainloop_wait)(mainloop) };
                    }
                }
            }

            // Verify that the audio server actually attached us to the requested virtual device
            // rather than silently falling back to another sink/source.
            // SAFETY: Stream is `PA_STREAM_READY` and mainloop lock is held.
            let dev_ptr = unsafe { (api.pa_stream_get_device_name)(stream) };
            if !dev_ptr.is_null() {
                // SAFETY: Non-null NUL-terminated C string from PulseAudio.
                let actual = unsafe { CStr::from_ptr(dev_ptr) }.to_string_lossy();
                if !device_name_matches(target_device, &actual) {
                    return Err(format!(
                        "stream({stream_name}) attached to unexpected device {actual:?} instead of {target_device:?}"
                    ));
                }
            }
            Ok(())
        })();
        // SAFETY: Always unlock the mainloop before returning or dropping on error.
        unsafe { (api.pa_threaded_mainloop_unlock)(mainloop) };

        setup_res?;
        Ok(this)
    }

    fn context_error_locked(&self, prefix: &str) -> String {
        if self.context.is_null() {
            return prefix.to_string();
        }
        // SAFETY: Mainloop lock is held and `self.context` is valid.
        let err = unsafe { (self.api.pa_context_errno)(self.context) };
        format!("{prefix}: {}", self.api.strerror(err))
    }

    fn check_healthy_locked(&self) -> Result<(), String> {
        // SAFETY: `self.cb_state` is valid for the lifetime of `self`.
        let moved = unsafe { &*self.cb_state }
            .moved_away
            .load(Ordering::Acquire);
        if moved {
            return Err("stream was moved away from its pinned SnailXR device".to_string());
        }
        // SAFETY: Mainloop lock is held and pointers are valid.
        let ctx_st = unsafe { (self.api.pa_context_get_state)(self.context) };
        if ctx_st != PA_CONTEXT_READY {
            return Err(self.context_error_locked("PulseAudio context no longer ready"));
        }
        let st = unsafe { (self.api.pa_stream_get_state)(self.stream) };
        if st != PA_STREAM_READY {
            return Err(self.context_error_locked("PulseAudio stream no longer ready"));
        }
        Ok(())
    }

    fn read_exact(&mut self, buf: &mut [u8]) -> Result<(), String> {
        let mut offset = 0;
        if self.read_stash_pos < self.read_stash.len() {
            let avail = self.read_stash.len() - self.read_stash_pos;
            let to_copy = avail.min(buf.len());
            buf[..to_copy].copy_from_slice(
                &self.read_stash[self.read_stash_pos..self.read_stash_pos + to_copy],
            );
            self.read_stash_pos += to_copy;
            offset += to_copy;
            if self.read_stash_pos == self.read_stash.len() {
                self.read_stash.clear();
                self.read_stash_pos = 0;
            }
        }
        if offset == buf.len() {
            return Ok(());
        }

        // SAFETY: Locking the mainloop while reading from the PulseAudio stream.
        unsafe { (self.api.pa_threaded_mainloop_lock)(self.mainloop) };
        let res = (|| -> Result<(), String> {
            while offset < buf.len() {
                self.check_healthy_locked()?;
                let mut data: *const c_void = std::ptr::null();
                let mut nbytes: usize = 0;
                // SAFETY: Mainloop lock held, valid out-pointers.
                let rc = unsafe { (self.api.pa_stream_peek)(self.stream, &mut data, &mut nbytes) };
                if rc < 0 {
                    return Err(self.context_error_locked("pa_stream_peek failed"));
                }
                if data.is_null() && nbytes == 0 {
                    // SAFETY: Wait releases and re-acquires the mainloop lock.
                    unsafe { (self.api.pa_threaded_mainloop_wait)(self.mainloop) };
                    continue;
                }
                let needed = buf.len() - offset;
                let to_take = nbytes.min(needed);
                if data.is_null() {
                    // PulseAudio capture hole: fill with silence and drop the hole fragment.
                    buf[offset..offset + to_take].fill(0);
                    if nbytes > to_take {
                        self.read_stash.clear();
                        self.read_stash_pos = 0;
                        self.read_stash.resize(nbytes - to_take, 0);
                    }
                } else {
                    // SAFETY: `data` points to `nbytes` readable bytes until `pa_stream_drop`.
                    let chunk = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), nbytes) };
                    buf[offset..offset + to_take].copy_from_slice(&chunk[..to_take]);
                    if nbytes > to_take {
                        self.read_stash.clear();
                        self.read_stash_pos = 0;
                        self.read_stash.extend_from_slice(&chunk[to_take..]);
                    }
                }
                offset += to_take;
                // SAFETY: Drop the peeked fragment now that all its bytes were copied or stashed.
                let drop_rc = unsafe { (self.api.pa_stream_drop)(self.stream) };
                if drop_rc < 0 {
                    return Err(self.context_error_locked("pa_stream_drop failed"));
                }
            }
            Ok(())
        })();
        // SAFETY: Always release the mainloop lock before returning.
        unsafe { (self.api.pa_threaded_mainloop_unlock)(self.mainloop) };
        res
    }

    fn write_all(&mut self, mut buf: &[u8]) -> Result<(), String> {
        // SAFETY: Locking the mainloop while writing to the PulseAudio stream.
        unsafe { (self.api.pa_threaded_mainloop_lock)(self.mainloop) };
        let res = (|| -> Result<(), String> {
            while !buf.is_empty() {
                self.check_healthy_locked()?;
                // SAFETY: Mainloop lock is held and stream is ready.
                let writable = unsafe { (self.api.pa_stream_writable_size)(self.stream) };
                if writable == usize::MAX {
                    return Err(self.context_error_locked("pa_stream_writable_size failed"));
                }
                let raw_take = writable.min(buf.len());
                let to_write = raw_take - (raw_take % self.sample_frame_bytes);
                if to_write == 0 {
                    // SAFETY: Wait releases and re-acquires the mainloop lock.
                    unsafe { (self.api.pa_threaded_mainloop_wait)(self.mainloop) };
                    continue;
                }
                // SAFETY: `buf` has at least `to_write` readable bytes; NULL free_cb copies internally.
                let rc = unsafe {
                    (self.api.pa_stream_write)(
                        self.stream,
                        buf.as_ptr().cast::<c_void>(),
                        to_write,
                        std::ptr::null(),
                        0,
                        PA_SEEK_RELATIVE,
                    )
                };
                if rc < 0 {
                    return Err(self.context_error_locked("pa_stream_write failed"));
                }
                buf = &buf[to_write..];
            }
            Ok(())
        })();
        // SAFETY: Always release the mainloop lock before returning.
        unsafe { (self.api.pa_threaded_mainloop_unlock)(self.mainloop) };
        res
    }

    fn flush(&mut self) {
        self.read_stash.clear();
        self.read_stash_pos = 0;
        // SAFETY: Locking the mainloop to issue a synchronous flush operation.
        unsafe { (self.api.pa_threaded_mainloop_lock)(self.mainloop) };
        if self.check_healthy_locked().is_ok() {
            // SAFETY: Stream is ready and callback userdata remains valid until Drop stops mainloop.
            let op = unsafe {
                (self.api.pa_stream_flush)(
                    self.stream,
                    Some(stream_success_cb),
                    self.cb_state.cast::<c_void>(),
                )
            };
            if !op.is_null() {
                while unsafe { (self.api.pa_operation_get_state)(op) } == PA_OPERATION_RUNNING {
                    if self.check_healthy_locked().is_err() {
                        break;
                    }
                    // SAFETY: Wait releases and re-acquires the mainloop lock.
                    unsafe { (self.api.pa_threaded_mainloop_wait)(self.mainloop) };
                }
                // SAFETY: Unref the completed or cancelled flush operation.
                unsafe { (self.api.pa_operation_unref)(op) };
            }
        }
        // SAFETY: Always release the mainloop lock.
        unsafe { (self.api.pa_threaded_mainloop_unlock)(self.mainloop) };
    }
}

impl Drop for PulseStream {
    fn drop(&mut self) {
        if self.mainloop_started {
            // SAFETY: Lock before clearing callbacks and disconnecting stream/context.
            unsafe { (self.api.pa_threaded_mainloop_lock)(self.mainloop) };
        }
        if !self.stream.is_null() {
            // SAFETY: Clear all callbacks before disconnecting/unreffing so none can fire later.
            unsafe {
                (self.api.pa_stream_set_state_callback)(self.stream, None, std::ptr::null_mut());
                (self.api.pa_stream_set_read_callback)(self.stream, None, std::ptr::null_mut());
                (self.api.pa_stream_set_write_callback)(self.stream, None, std::ptr::null_mut());
                (self.api.pa_stream_set_moved_callback)(self.stream, None, std::ptr::null_mut());
                if self.stream_connected {
                    let _ = (self.api.pa_stream_disconnect)(self.stream);
                }
                (self.api.pa_stream_unref)(self.stream);
            }
            self.stream = std::ptr::null_mut();
        }
        if !self.context.is_null() {
            // SAFETY: Clear context callback before disconnecting/unreffing.
            unsafe {
                (self.api.pa_context_set_state_callback)(self.context, None, std::ptr::null_mut());
                if self.context_connected {
                    (self.api.pa_context_disconnect)(self.context);
                }
                (self.api.pa_context_unref)(self.context);
            }
            self.context = std::ptr::null_mut();
        }
        if self.mainloop_started {
            // SAFETY: Unlock before stopping the threaded mainloop (stop joins the loop thread).
            unsafe {
                (self.api.pa_threaded_mainloop_unlock)(self.mainloop);
                (self.api.pa_threaded_mainloop_stop)(self.mainloop);
            }
            self.mainloop_started = false;
        }
        if !self.mainloop.is_null() {
            // SAFETY: Loop thread is stopped and all context/stream refs have been dropped.
            unsafe { (self.api.pa_threaded_mainloop_free)(self.mainloop) };
            self.mainloop = std::ptr::null_mut();
        }
        if !self.cb_state.is_null() {
            // SAFETY: Loop thread has joined so no callback can ever access `cb_state` again.
            unsafe {
                drop(Box::from_raw(self.cb_state));
            }
            self.cb_state = std::ptr::null_mut();
        }
    }
}

/// Receives a copy of the PCM the runtime moves, stamped on `CLOCK_MONOTONIC`
/// (the clock of the video frames). Used by the Streamers clip buffer
/// (RFC-0010). Called on the audio threads: implementations must not block.
pub trait AudioTap: Send + Sync {
    /// 5 ms of game audio captured from `snailXR (Audio)` (stereo PCM16 LE);
    /// `pts_ns` is the capture time of its first sample.
    fn game_audio(&self, pts_ns: u64, pcm_le: &[u8]);
    /// Headset microphone audio about to reach `snailXR (Microphone)` (mono
    /// PCM16 LE, gain applied); `pts_ns` is when it is played.
    fn mic_audio(&self, pts_ns: u64, pcm_le: &[u8]);
}

/// `CLOCK_MONOTONIC` in nanoseconds (0 if the clock fails).
fn monotonic_ns() -> u64 {
    let mut value = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `value` is a valid out-pointer and the clock id is valid.
    let result = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut value) };
    if result != 0 || value.tv_sec < 0 || !(0..1_000_000_000).contains(&value.tv_nsec) {
        return 0;
    }
    (value.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(value.tv_nsec as u64)
}

/// Length of one downlink frame in nanoseconds (5 ms).
const DOWNLINK_FRAME_NS: u64 = 5_000_000;

struct SharedState {
    tap: Mutex<Option<Arc<dyn AudioTap>>>,
    audio_enabled: AtomicBool,
    audio_volume_percent: AtomicU32,
    mic_enabled: AtomicBool,
    mic_gain_percent: AtomicU32,
    session_connected: AtomicBool,
    stop: AtomicBool,
    capture_exited: AtomicBool,
    preserve_devices_on_drop: AtomicBool,
    captured_downlink_frames: AtomicU64,
    downlink_queue: Mutex<VecDeque<[u8; DOWNLINK_FRAME_BYTES]>>,
    uplink_jitter: Mutex<AudioJitterBuffer>,
}

struct ExitFlag<'a>(&'a AtomicBool);

impl Drop for ExitFlag<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// Real-time Linux audio runtime managing `snailXR (Audio)` capture,
/// `snailXR (Microphone)` injection, and automatic default device routing.
pub struct LinuxAudioRuntime {
    api: Arc<PulseApi>,
    devices: Mutex<LinuxVirtualAudioDevices>,
    auto_switch_on_session: bool,
    shared: Arc<SharedState>,
    capture_thread: Option<JoinHandle<()>>,
    mic_thread: Option<JoinHandle<()>>,
}

impl LinuxAudioRuntime {
    /// Creates the `snailXR (Audio)` and `snailXR (Microphone)` virtual drivers
    /// and starts the 5 ms capture and microphone injection threads.
    pub fn start(auto_switch_on_session: bool) -> Result<Self, String> {
        let devices = LinuxVirtualAudioDevices::create(false)?;
        let api = PulseApi::load()?;

        let record_stream = PulseStream::open_record(
            Arc::clone(&api),
            "SnailXR Server",
            SNAILXR_DOWNLINK_STREAM_NAME,
            SNAILXR_AUDIO_MONITOR_SOURCE,
            DOWNLINK_CHANNELS,
            DOWNLINK_FRAME_BYTES as u32,
        )?;

        let mic_playback_stream = PulseStream::open_playback(
            Arc::clone(&api),
            "SnailXR Server",
            SNAILXR_MIC_UPLINK_STREAM_NAME,
            SNAILXR_MIC_BRIDGE_SINK_NAME,
            UPLINK_MIC_CHANNELS,
            UPLINK_MIC_FRAME_BYTES as u32,
        )?;

        let shared = Arc::new(SharedState {
            tap: Mutex::new(None),
            audio_enabled: AtomicBool::new(true),
            audio_volume_percent: AtomicU32::new(AUDIO_VOLUME_DEFAULT_PERCENT),
            mic_enabled: AtomicBool::new(true),
            mic_gain_percent: AtomicU32::new(MIC_GAIN_DEFAULT_PERCENT),
            session_connected: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            capture_exited: AtomicBool::new(false),
            preserve_devices_on_drop: AtomicBool::new(false),
            captured_downlink_frames: AtomicU64::new(0),
            downlink_queue: Mutex::new(VecDeque::with_capacity(MAX_DOWNLINK_QUEUE_FRAMES)),
            uplink_jitter: Mutex::new(AudioJitterBuffer::new(
                UPLINK_MIC_CHANNELS,
                DEFAULT_TARGET_PREFILL_FRAMES,
            )),
        });

        let capture_api = Arc::clone(&api);
        let capture_shared = Arc::clone(&shared);
        let capture_thread = thread::Builder::new()
            .name("snail-audio-cap".to_string())
            .spawn(move || Self::capture_loop(capture_api, record_stream, capture_shared))
            .map_err(|err| format!("failed to spawn audio capture thread: {err}"))?;

        let mic_api = Arc::clone(&api);
        let mic_shared = Arc::clone(&shared);
        let mic_thread = match thread::Builder::new()
            .name("snail-mic-play".to_string())
            .spawn(move || Self::mic_playback_loop(mic_api, mic_playback_stream, mic_shared))
        {
            Ok(handle) => handle,
            Err(err) => {
                shared.stop.store(true, Ordering::Release);
                let mut devices = devices;
                devices.teardown_modules();
                let _ = capture_thread.join();
                return Err(format!("failed to spawn microphone playback thread: {err}"));
            }
        };

        Ok(Self {
            api,
            devices: Mutex::new(devices),
            auto_switch_on_session,
            shared,
            capture_thread: Some(capture_thread),
            mic_thread: Some(mic_thread),
        })
    }

    /// Marks whether dropping this runtime must keep virtual PipeWire/PulseAudio
    /// modules loaded (for example when a VR game is still running across a
    /// server restart).
    pub fn set_preserve_devices_on_drop(&self, preserve: bool) {
        self.shared
            .preserve_devices_on_drop
            .store(preserve, Ordering::Release);
    }

    fn wake_audio_monitor(api: &Arc<PulseApi>, shared: &SharedState) {
        if shared.capture_exited.load(Ordering::Acquire) {
            return;
        }
        let Ok(mut wake) = PulseStream::open_playback(
            Arc::clone(api),
            "SnailXR Server Wake",
            SNAILXR_SHUTDOWN_WAKE_STREAM_NAME,
            SNAILXR_AUDIO_SINK_NAME,
            DOWNLINK_CHANNELS,
            DOWNLINK_FRAME_BYTES as u32,
        ) else {
            return;
        };
        let silence = [0_u8; DOWNLINK_FRAME_BYTES];
        for _ in 0..60 {
            if shared.capture_exited.load(Ordering::Acquire) {
                break;
            }
            if wake.write_all(&silence).is_err() {
                break;
            }
        }
        wake.flush();
    }

    fn capture_loop(api: Arc<PulseApi>, stream: PulseStream, shared: Arc<SharedState>) {
        let _exited = ExitFlag(&shared.capture_exited);
        let mut stream = Some(stream);
        let mut frame = [0_u8; DOWNLINK_FRAME_BYTES];
        while !shared.stop.load(Ordering::Acquire) {
            let active_stream = match stream.as_mut() {
                Some(s) => s,
                None => match PulseStream::open_record(
                    Arc::clone(&api),
                    "SnailXR Server",
                    SNAILXR_DOWNLINK_STREAM_NAME,
                    SNAILXR_AUDIO_MONITOR_SOURCE,
                    DOWNLINK_CHANNELS,
                    DOWNLINK_FRAME_BYTES as u32,
                ) {
                    Ok(reopened) => stream.insert(reopened),
                    Err(_) => {
                        thread::sleep(Duration::from_millis(50));
                        continue;
                    }
                },
            };
            if active_stream.read_exact(&mut frame).is_err() {
                stream = None;
                if !shared.stop.load(Ordering::Acquire) {
                    thread::sleep(Duration::from_millis(50));
                }
                continue;
            }
            // The tap sees game audio whether or not the headset plays it.
            let tap = shared.tap.lock().ok().and_then(|tap| tap.clone());
            if let Some(tap) = tap {
                tap.game_audio(monotonic_ns().saturating_sub(DOWNLINK_FRAME_NS), &frame);
            }
            if !shared.session_connected.load(Ordering::Acquire)
                || !shared.audio_enabled.load(Ordering::Acquire)
            {
                continue;
            }
            // Downlink volume is applied once on the Quest playback endpoint so
            // full PCM16 headroom is preserved over UDP and volume sliders respond instantly.
            if let Ok(mut queue) = shared.downlink_queue.lock() {
                if queue.len() >= MAX_DOWNLINK_QUEUE_FRAMES {
                    queue.pop_front();
                }
                queue.push_back(frame);
            }
            shared
                .captured_downlink_frames
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    fn mic_playback_loop(api: Arc<PulseApi>, stream: PulseStream, shared: Arc<SharedState>) {
        let mut stream = Some(stream);
        // Room for ±1 sample drift compensation (241 mono i16 samples = 482 bytes).
        let mut pcm_bytes = [0_u8; UPLINK_MIC_FRAME_BYTES + 4];

        while !shared.stop.load(Ordering::Acquire) {
            if stream.is_none() {
                match PulseStream::open_playback(
                    Arc::clone(&api),
                    "SnailXR Server",
                    SNAILXR_MIC_UPLINK_STREAM_NAME,
                    SNAILXR_MIC_BRIDGE_SINK_NAME,
                    UPLINK_MIC_CHANNELS,
                    UPLINK_MIC_FRAME_BYTES as u32,
                ) {
                    Ok(reopened) => stream = Some(reopened),
                    Err(_) => {
                        thread::sleep(Duration::from_millis(50));
                        continue;
                    }
                }
            }
            let active = shared.session_connected.load(Ordering::Acquire)
                && shared.mic_enabled.load(Ordering::Acquire);
            let n_bytes = if active {
                let written = if let Ok(mut jb) = shared.uplink_jitter.lock() {
                    jb.pop_frame_le_bytes(&mut pcm_bytes)
                } else {
                    pcm_bytes[..UPLINK_MIC_FRAME_BYTES].fill(0);
                    UPLINK_MIC_FRAME_BYTES
                };
                let gain = shared.mic_gain_percent.load(Ordering::Relaxed);
                apply_gain_le_bytes_in_place(&mut pcm_bytes[..written], gain);
                let tap = shared.tap.lock().ok().and_then(|tap| tap.clone());
                if let Some(tap) = tap {
                    tap.mic_audio(monotonic_ns(), &pcm_bytes[..written]);
                }
                written
            } else {
                pcm_bytes[..UPLINK_MIC_FRAME_BYTES].fill(0);
                UPLINK_MIC_FRAME_BYTES
            };

            // Let PipeWire/PulseAudio `pa_simple_write` pace the loop on its 48 kHz
            // audio clock so variable 239/240/241-sample drift adjustments take effect.
            if stream
                .as_mut()
                .is_none_or(|s| s.write_all(&pcm_bytes[..n_bytes]).is_err())
            {
                stream = None;
                if !shared.stop.load(Ordering::Acquire) {
                    thread::sleep(Duration::from_millis(50));
                }
            }
        }
        if let Some(mut s) = stream {
            s.flush();
        }
    }

    /// Called when a Quest headset session connects. Automatically switches the
    /// Linux default sink to `snailXR (Audio)` and default source to
    /// `snailXR (Microphone)` when configured.
    pub fn on_session_connected(&self) {
        self.on_session_connected_with(true, true);
    }

    /// Called when a Quest headset session connects with explicit negotiated
    /// audio/microphone capabilities so non-audio sessions never hijack PC audio.
    pub fn on_session_connected_with(&self, audio_negotiated: bool, mic_negotiated: bool) {
        if let Ok(mut queue) = self.shared.downlink_queue.lock() {
            queue.clear();
        }
        if let Ok(mut jb) = self.shared.uplink_jitter.lock() {
            jb.reset();
        }
        let switch_sink = audio_negotiated && self.shared.audio_enabled.load(Ordering::Acquire);
        let switch_source = mic_negotiated && self.shared.mic_enabled.load(Ordering::Acquire);
        if self.auto_switch_on_session && (switch_sink || switch_source) {
            if let Ok(mut devices) = self.devices.lock() {
                if let Err(err) =
                    devices.activate_default_routing_for(switch_sink, switch_source, true)
                {
                    eprintln!("warning: could not switch default audio devices to snailXR: {err}");
                }
            }
        }
        self.shared.session_connected.store(true, Ordering::Release);
    }

    /// Called when a Quest headset session disconnects. Restores the user's
    /// previous default audio sink and microphone source.
    pub fn on_session_disconnected(&self) {
        self.shared
            .session_connected
            .store(false, Ordering::Release);
        if let Ok(mut queue) = self.shared.downlink_queue.lock() {
            queue.clear();
        }
        if let Ok(mut jb) = self.shared.uplink_jitter.lock() {
            jb.reset();
        }
        if self.auto_switch_on_session {
            if let Ok(mut devices) = self.devices.lock() {
                devices.restore_default_routing();
            }
        }
    }

    /// Applies live audio and microphone settings without interrupting the stream.
    pub fn set_audio_config(
        &self,
        audio_enabled: bool,
        audio_volume_percent: u32,
        mic_enabled: bool,
        mic_gain_percent: u32,
    ) {
        let prev_audio = self
            .shared
            .audio_enabled
            .swap(audio_enabled, Ordering::Relaxed);
        self.shared
            .audio_volume_percent
            .store(audio_volume_percent.min(150), Ordering::Relaxed);
        let prev_mic = self.shared.mic_enabled.swap(mic_enabled, Ordering::Relaxed);
        self.shared
            .mic_gain_percent
            .store(mic_gain_percent.min(200), Ordering::Relaxed);

        if prev_audio && !audio_enabled {
            if let Ok(mut queue) = self.shared.downlink_queue.lock() {
                queue.clear();
            }
        }
        if prev_mic && !mic_enabled {
            if let Ok(mut jb) = self.shared.uplink_jitter.lock() {
                jb.reset();
            }
        }
    }

    /// Installs (or removes) the PCM tap of the Streamers clip buffer.
    pub fn set_tap(&self, tap: Option<Arc<dyn AudioTap>>) {
        if let Ok(mut slot) = self.shared.tap.lock() {
            *slot = tap;
        }
    }

    /// Returns whether PC-to-headset audio streaming is currently enabled.
    pub fn audio_enabled(&self) -> bool {
        self.shared.audio_enabled.load(Ordering::Relaxed)
    }

    /// Pops the oldest captured 5 ms stereo `PCM16` frame (`960 B`) ready for
    /// UDP downlink transmission to the headset.
    pub fn try_pop_downlink_frame(&self) -> Option<[u8; DOWNLINK_FRAME_BYTES]> {
        if !self.shared.audio_enabled.load(Ordering::Relaxed) {
            return None;
        }
        self.shared.downlink_queue.lock().ok()?.pop_front()
    }

    /// Pushes an incoming `UplinkMic` [`AudioPacket`] from the headset into the
    /// bounded jitter buffer feeding `snailXR (Microphone)`.
    pub fn push_uplink_mic_packet(&self, packet: &AudioPacket<'_>) {
        if !self.shared.mic_enabled.load(Ordering::Relaxed) {
            return;
        }
        if let Ok(mut jb) = self.shared.uplink_jitter.lock() {
            jb.push_packet(packet);
        }
    }

    /// Returns `(captured_downlink_frames, uplink_mic_jitter_stats)`.
    pub fn stats(&self) -> (u64, AudioBufferStats) {
        let captured = self.shared.captured_downlink_frames.load(Ordering::Relaxed);
        let mic_stats = self
            .shared
            .uplink_jitter
            .lock()
            .map(|jb| jb.stats())
            .unwrap_or_default();
        (captured, mic_stats)
    }

    /// Runs an end-to-end self-test of the Linux virtual audio drivers:
    /// creates `snailXR (Audio)` and `snailXR (Microphone)`, switches default
    /// routing, injects a 440 Hz test tone into both paths, verifies non-silent
    /// capture from both virtual devices, and restores the user's previous
    /// default sink and source.
    pub fn run_self_check() -> Result<LinuxAudioCheckReport, String> {
        let mut devices = LinuxVirtualAudioDevices::create(false)?;
        // Verify default sink/source switch & restore without relocating active desktop streams.
        devices.activate_default_routing_for(true, true, false)?;
        let (audio_sink, mic_source) = devices.verify_devices_present()?;
        let api = PulseApi::load()?;

        // 1. Test `snailXR (Audio)`: play 440 Hz stereo into `snailxr_audio` and
        //    record from `snailxr_audio.monitor`.
        let mut audio_play = PulseStream::open_playback(
            Arc::clone(&api),
            "SnailXR Audio Check",
            "440Hz Speaker Test",
            SNAILXR_AUDIO_SINK_NAME,
            DOWNLINK_CHANNELS,
            DOWNLINK_FRAME_BYTES as u32,
        )?;
        let mut audio_rec = PulseStream::open_record(
            Arc::clone(&api),
            "SnailXR Audio Check",
            "Speaker Monitor Capture",
            SNAILXR_AUDIO_MONITOR_SOURCE,
            DOWNLINK_CHANNELS,
            DOWNLINK_FRAME_BYTES as u32,
        )?;

        let mut sine = SineGenerator::new(440.0, 0.5);
        let mut stereo_buf = [0_u8; DOWNLINK_FRAME_BYTES];
        let mut captured_stereo =
            Vec::with_capacity((DEFAULT_AUDIO_FRAME_SAMPLES as usize) * 2 * 8);
        for _ in 0..12 {
            sine.fill_le_bytes(&mut stereo_buf, DOWNLINK_CHANNELS);
            audio_play.write_all(&stereo_buf)?;
            let mut rec_bytes = [0_u8; DOWNLINK_FRAME_BYTES];
            audio_rec.read_exact(&mut rec_bytes)?;
            let mut rec_samples = [0_i16; (DEFAULT_AUDIO_FRAME_SAMPLES as usize) * 2];
            decode_pcm16_le(&rec_bytes, &mut rec_samples);
            captured_stereo.extend_from_slice(&rec_samples);
        }
        let (audio_loopback_peak_dbfs, audio_loopback_rms_dbfs) =
            peak_and_rms_dbfs(&captured_stereo);

        // 2. Test `snailXR (Microphone)`: play 440 Hz mono into `snailxr_mic_bridge`
        //    and record from `snailxr_microphone`.
        let mut mic_play = PulseStream::open_playback(
            Arc::clone(&api),
            "SnailXR Audio Check",
            "440Hz Mic Uplink Test",
            SNAILXR_MIC_BRIDGE_SINK_NAME,
            UPLINK_MIC_CHANNELS,
            UPLINK_MIC_FRAME_BYTES as u32,
        )?;
        let mut mic_rec = PulseStream::open_record(
            api,
            "SnailXR Audio Check",
            "Virtual Mic Capture",
            SNAILXR_MIC_SOURCE_NAME,
            UPLINK_MIC_CHANNELS,
            UPLINK_MIC_FRAME_BYTES as u32,
        )?;

        let mut mono_buf = [0_u8; UPLINK_MIC_FRAME_BYTES];
        let mut captured_mono = Vec::with_capacity((DEFAULT_AUDIO_FRAME_SAMPLES as usize) * 8);
        for _ in 0..12 {
            sine.fill_le_bytes(&mut mono_buf, UPLINK_MIC_CHANNELS);
            mic_play.write_all(&mono_buf)?;
            let mut rec_bytes = [0_u8; UPLINK_MIC_FRAME_BYTES];
            mic_rec.read_exact(&mut rec_bytes)?;
            let mut rec_samples = [0_i16; DEFAULT_AUDIO_FRAME_SAMPLES as usize];
            decode_pcm16_le(&rec_bytes, &mut rec_samples);
            captured_mono.extend_from_slice(&rec_samples);
        }
        let (mic_loopback_peak_dbfs, mic_loopback_rms_dbfs) = peak_and_rms_dbfs(&captured_mono);

        drop((audio_play, audio_rec, mic_play, mic_rec));

        devices.restore_default_routing();
        let (restored_default_sink, restored_default_source) = devices.previous_defaults();

        if audio_loopback_peak_dbfs <= -20.0 {
            return Err(format!(
                "snailXR (Audio) loopback appears silent (peak={audio_loopback_peak_dbfs:.2} dBFS)"
            ));
        }
        if mic_loopback_peak_dbfs <= -20.0 {
            return Err(format!(
                "snailXR (Microphone) loopback appears silent (peak={mic_loopback_peak_dbfs:.2} dBFS)"
            ));
        }

        Ok(LinuxAudioCheckReport {
            audio_sink,
            mic_source,
            restored_default_sink,
            restored_default_source,
            audio_loopback_peak_dbfs,
            audio_loopback_rms_dbfs,
            mic_loopback_peak_dbfs,
            mic_loopback_rms_dbfs,
        })
    }
}

impl Drop for LinuxAudioRuntime {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        self.shared
            .session_connected
            .store(false, Ordering::Release);
        let force_keep = self.shared.preserve_devices_on_drop.load(Ordering::Acquire);
        // Tear down unused virtual modules BEFORE joining worker threads so PipeWire/PulseAudio
        // unblocks any pending `pa_simple_read` on `snailxr_audio.monitor`; if kept alive for
        // an active client (e.g. VRChat across a server restart), push silence to wake it.
        let kept_alive = self
            .devices
            .lock()
            .map(|mut devices| devices.teardown_modules_if_unused(force_keep))
            .unwrap_or(false);
        if kept_alive {
            eprintln!("snail-audio: keeping virtual audio devices alive (active client attached)");
            Self::wake_audio_monitor(&self.api, &self.shared);
        }
        if let Some(handle) = self.capture_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.mic_thread.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_snailxr_modules_extracts_exact_module_ids_and_duplicates() {
        let pactl_out = "\
42\tmodule-alsa-card\tdevice_id=\"0\"\n\
536870916\tmodule-null-sink\tsink_name=snailxr_audio rate=48000 channels=2\n\
536870917\tmodule-null-sink\tsink_name=snailxr_mic_bridge rate=48000 channels=1\n\
536870918\tmodule-remap-source\tmaster=snailxr_mic_bridge.monitor source_name=snailxr_microphone rate=48000\n\
536870999\tmodule-remap-source\tmaster=snailxr_mic_bridge.monitor source_name=snailxr_microphone rate=48000\n\
900\tmodule-null-sink\tsink_name=snailxr_audio_extra\n";

        let parsed = parse_snailxr_modules(pactl_out);
        assert_eq!(
            parsed,
            ExistingSnailModules {
                audio_sink: vec![536870916],
                mic_bridge: vec![536870917],
                mic_source: vec![536870918, 536870999],
            }
        );
    }

    #[test]
    fn parse_device_index_matches_exact_name_not_monitor_prefix() {
        let sources_out = "\n\
62\talsa_output.pci.monitor\tPipeWire\ts32le 2ch 48000Hz\tSUSPENDED\n\
10298\tsnailxr_audio.monitor\tPipeWire\ts16le 2ch 48000Hz\tRUNNING\n\
10305\tsnailxr_mic_bridge.monitor\tPipeWire\ts16le 1ch 48000Hz\tRUNNING\n\
10308\tsnailxr_microphone\tPipeWire\tfloat32le 1ch 48000Hz\tRUNNING\n";

        assert_eq!(
            parse_device_index(sources_out, "snailxr_microphone"),
            Some("10308")
        );
        assert_eq!(parse_device_index(sources_out, "snailxr_audio"), None);
        assert_eq!(
            parse_device_index(sources_out, "snailxr_audio.monitor"),
            Some("10298")
        );
    }

    #[test]
    fn parse_device_has_streams_distinguishes_external_clients_from_internal() {
        let source_outputs_internal_only = "\
10309\t10305\t-\tPipeWire\tfloat32le 1ch 48000Hz\n\
10323\t10298\t10322\tPipeWire\ts16le 2ch 48000Hz\n";
        assert!(!parse_device_has_streams(
            source_outputs_internal_only,
            "10308"
        ));

        let source_outputs_with_vrchat = "\
10309\t10305\t-\tPipeWire\tfloat32le 1ch 48000Hz\n\
10323\t10298\t10322\tPipeWire\ts16le 2ch 48000Hz\n\
10363\t10308\t9587\tPipeWire\ts16le 1ch 48000Hz\n";
        assert!(parse_device_has_streams(
            source_outputs_with_vrchat,
            "10308"
        ));

        let sink_inputs = "\
10331\t10305\t10330\tPipeWire\ts16le 1ch 48000Hz\n\
10367\t10298\t9587\tPipeWire\ts16le 2ch 48000Hz\n";
        assert!(parse_device_has_streams(sink_inputs, "10298"));
        assert!(!parse_device_has_streams(sink_inputs, "62"));
    }

    #[test]
    fn parse_sink_inputs_info_identifies_misrouted_mic_uplink_and_internal_streams() {
        let pactl_out = "\
Sink Input #116\n\
\tDriver: PipeWire\n\
\tSink: 83\n\
\tProperties:\n\
\t\tapplication.name = \"SnailXR Server\"\n\
\t\tmedia.name = \"snailXR Microphone Uplink\"\n\
\t\ttarget.object = \"snailxr_mic_bridge\"\n\
Sink Input #311\n\
\tDriver: PipeWire\n\
\tSink: 83\n\
\tProperties:\n\
\t\tapplication.name = \"VRChat.exe\"\n\
\t\tmedia.name = \"audio stream #1\"\n\
Sink Input #500\n\
\tDriver: PipeWire\n\
\tSink: 83\n\
\tProperties:\n\
\t\tapplication.name = \"SnailXR Server Wake\"\n\
\t\tmedia.name = \"snailXR Shutdown Wake\"\n";

        let parsed = parse_sink_inputs_info(pactl_out);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].id, "116");
        assert_eq!(parsed[0].sink_idx.as_deref(), Some("83"));
        assert!(parsed[0].is_mic_uplink(Some("90")));
        assert!(parsed[0].is_internal_snail_stream(Some("90")));

        assert_eq!(parsed[1].id, "311");
        assert!(!parsed[1].is_mic_uplink(Some("90")));
        assert!(!parsed[1].is_internal_snail_stream(Some("90")));

        assert_eq!(parsed[2].id, "500");
        assert!(!parsed[2].is_mic_uplink(Some("90")));
        assert!(parsed[2].is_internal_snail_stream(Some("90")));
    }

    #[test]
    fn device_name_matches_rejects_cross_routed_devices() {
        assert!(device_name_matches(
            SNAILXR_MIC_BRIDGE_SINK_NAME,
            "snailxr_mic_bridge"
        ));
        assert!(!device_name_matches(
            SNAILXR_MIC_BRIDGE_SINK_NAME,
            "snailxr_audio"
        ));
        assert!(device_name_matches(
            SNAILXR_AUDIO_MONITOR_SOURCE,
            "snailxr_audio.monitor"
        ));
        assert!(!device_name_matches(
            SNAILXR_AUDIO_MONITOR_SOURCE,
            "snailxr_microphone"
        ));
    }

    #[test]
    #[ignore = "requires a live PipeWire/PulseAudio daemon; creates temporary isolated null sinks"]
    fn live_pulse_stream_loopback_and_dont_move_pinning() {
        struct ModuleGuard(Vec<u32>);
        impl Drop for ModuleGuard {
            fn drop(&mut self) {
                for id in self.0.drain(..).rev() {
                    let _ = LinuxVirtualAudioDevices::unload_module(id);
                }
            }
        }

        let sink_a = "snailxr_test_pin_a";
        let sink_b = "snailxr_test_pin_b";
        let mut guard = ModuleGuard(Vec::new());
        let mod_a = LinuxVirtualAudioDevices::load_module(&[
            "load-module",
            "module-null-sink",
            &format!("sink_name={sink_a}"),
            "rate=48000",
            "channels=1",
            "format=s16le",
            "channel_map=mono",
            "sink_properties=\"device.description='snailXR Pin Test A' priority.session='0'\"",
        ])
        .expect("load temp null sink A");
        guard.0.push(mod_a);
        let mod_b = LinuxVirtualAudioDevices::load_module(&[
            "load-module",
            "module-null-sink",
            &format!("sink_name={sink_b}"),
            "rate=48000",
            "channels=1",
            "format=s16le",
            "channel_map=mono",
            "sink_properties=\"device.description='snailXR Pin Test B' priority.session='0'\"",
        ])
        .expect("load temp null sink B");
        guard.0.push(mod_b);

        let api = PulseApi::load().expect("load libpulse.so.0");
        let mut play = PulseStream::open_playback(
            Arc::clone(&api),
            "SnailXR Pin Test",
            "snailXR Pin Test Play",
            sink_a,
            UPLINK_MIC_CHANNELS,
            UPLINK_MIC_FRAME_BYTES as u32,
        )
        .expect("open pinned playback stream");
        let mut rec = PulseStream::open_record(
            Arc::clone(&api),
            "SnailXR Pin Test",
            "snailXR Pin Test Rec",
            &format!("{sink_a}.monitor"),
            UPLINK_MIC_CHANNELS,
            UPLINK_MIC_FRAME_BYTES as u32,
        )
        .expect("open pinned record stream");

        let mut sine = SineGenerator::new(440.0, 0.5);
        let mut tx = [0_u8; UPLINK_MIC_FRAME_BYTES];
        let mut captured = Vec::new();
        for _ in 0..10 {
            sine.fill_le_bytes(&mut tx, UPLINK_MIC_CHANNELS);
            play.write_all(&tx).expect("write playback frame");
            let mut rx = [0_u8; UPLINK_MIC_FRAME_BYTES];
            rec.read_exact(&mut rx).expect("read monitor frame");
            let mut samples = [0_i16; DEFAULT_AUDIO_FRAME_SAMPLES as usize];
            decode_pcm16_le(&rx, &mut samples);
            captured.extend_from_slice(&samples);
        }
        let (peak, _rms) = peak_and_rms_dbfs(&captured);
        assert!(
            peak > -20.0,
            "expected audible loopback on temp sink A, got peak={peak:.2} dBFS"
        );

        let sink_a_idx =
            LinuxVirtualAudioDevices::find_sink_index(sink_a).expect("sink A index present");
        let verbose = LinuxVirtualAudioDevices::run_pactl(&["list", "sink-inputs"])
            .expect("list sink-inputs");
        let stream_info = parse_sink_inputs_info(&verbose)
            .into_iter()
            .find(|i| i.media_name.as_deref() == Some("snailXR Pin Test Play"))
            .expect("find test playback sink-input");
        assert_eq!(stream_info.sink_idx.as_deref(), Some(sink_a_idx.as_str()));

        // Attempt to forcibly move the pinned playback stream onto sink B.
        let _ = LinuxVirtualAudioDevices::run_pactl(&["move-sink-input", &stream_info.id, sink_b]);
        thread::sleep(Duration::from_millis(50));

        let verbose_after = LinuxVirtualAudioDevices::run_pactl(&["list", "sink-inputs"])
            .expect("list sink-inputs after move attempt");
        let after = parse_sink_inputs_info(&verbose_after)
            .into_iter()
            .find(|i| i.id == stream_info.id);
        let stayed_on_a = after
            .as_ref()
            .is_some_and(|i| i.sink_idx.as_deref() == Some(sink_a_idx.as_str()));
        if !stayed_on_a {
            // If the server forced a move despite `PA_STREAM_DONT_MOVE`, our moved watchdog
            // must immediately fail the next write so we never leak audio to the wrong sink.
            let write_res = play.write_all(&tx);
            assert!(
                write_res.is_err(),
                "stream moved off sink A without triggering moved_away error"
            );
        }

        play.flush();
        drop(rec);
        drop(play);
    }
}

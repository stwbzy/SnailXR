//! SnailXR PC composition root.

use std::io::{BufRead, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use snail_core::{ReferenceSpaceGeneration, SessionId};
use snail_local_ipc::default_capture_socket;
use snail_pairing::{format_id, PairedHeadsets};
use snail_protocol::{
    valid_server_name, CodecId, CodecSet, ColorDepth, DISCOVERY_PORT, MAX_SERVER_NAME_BYTES,
};
use snail_runtime::{CalibrationPolicy, MockRuntime};
use snail_server::control::{
    default_server_conf_path, load_server_conf, parse_command, parse_resample, parse_value,
    resolve_startup_settings, save_server_conf, save_setting, save_settings, settings_json,
    settings_link, BodyAction, BodyRecordAction, CodecPreference, ControlApplier, ControlCommand,
    SettingChange, SettingKey, SettingValue, SswEstimator, StreamControl, COMMAND_HELP,
};
use snail_server::{
    clear_stale_socket, default_admin_ipc_dir, default_ipc_dir, default_paired_headsets_path,
    default_server_id_path, default_server_name, format_bind_io_error, format_operator_error,
    format_server_id, lan_ipv4, load_or_create_server_id, luma_edge_contrast_score,
    prepare_private_dir, publish_pose_fixture, supports_zero_copy_codec,
    supports_zero_copy_codec_with_format, ten_bit_requested_from_env, AbrController, AbrDecision,
    Arrival, BeaconConfig, BeaconService, BodyControl, CalibrationIpcService, CalibrationObserver,
    CalibrationTrackingSink, DesktopHostConfig, DynamicStreamController, FrameHostConfig,
    FrameIpcHostService, FrameRates, HsaaRecordAction, HsaaRecordRequest, I420Frame, I420Geometry,
    I420Resampler, IpcTrackingSink, LiveVideoMailbox, M6Server, M7SyntheticServer, PairingGate,
    PoseInputIpcService, PoseInputTrackingSink, PoseIpcService, PoseSourceBinding, ReceiverConfig,
    ResampleQuality, ServerConfig, SswMode, SswRecordAction, SswRecordRequest, SswSendStats,
    SyntheticImpairment, SyntheticServerConfig, VaapiCodec, VideoSourceProfile,
    DEFAULT_HSAA_RECORD_SECONDS, DEFAULT_SSW_RECORD_SECONDS, SERVE_CONTROL_PORT,
    SERVE_REALTIME_PORT,
};
use snail_timing::{
    AutoDrsConfig, AutoDrsController, DrsBudgetSample, RenderScaleMille, SamplingRecommendation,
};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("snail-server error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let mut arguments = std::env::args();
    let executable = arguments
        .next()
        .unwrap_or_else(|| "snail-server".to_owned());
    let command = arguments.next().ok_or_else(|| usage(&executable))?;
    if matches!(command.as_str(), "help" | "-h" | "--help") {
        print!("{}", usage(&executable));
        return Ok(());
    }
    if command == "sampling-tool" {
        return run_sampling_tool(&mut arguments, &executable);
    }
    if command == "audio-check" {
        return run_audio_check(&mut arguments, &executable);
    }
    if command == "serve" {
        return run_serve(&mut arguments, &executable);
    }
    if command == "ctl" {
        return run_ctl(&mut arguments, &executable);
    }
    if command == "settings" {
        let arguments: Vec<String> = arguments.collect();
        let default = default_server_conf_path();
        return run_settings(&arguments, default, &mut std::io::stdout(), &executable);
    }
    if command == "pairings" {
        let path = default_paired_headsets_path()
            .ok_or("cannot locate ~/.config: set HOME or XDG_CONFIG_HOME")?;
        let arguments: Vec<String> = arguments.collect();
        return run_pairings(&arguments, &path, &mut std::io::stdout(), &executable);
    }
    if command == "pcvr-pose-fixture" {
        let socket = arguments.next().ok_or_else(|| usage(&executable))?;
        let seconds = arguments
            .next()
            .map_or(Ok(10), |value| value.parse::<u64>())
            .map_err(|error| format!("invalid fixture duration: {error}"))?;
        let interval_ms = arguments
            .next()
            .map_or(Ok(5), |value| value.parse::<u64>())
            .map_err(|error| format!("invalid fixture interval: {error}"))?;
        let space_id = arguments
            .next()
            .map_or(Ok(1), |value| value.parse::<u64>())
            .map_err(|error| format!("invalid source space id: {error}"))?;
        if arguments.next().is_some() {
            return Err(usage(&executable));
        }
        let service = PoseIpcService::bind(&socket).map_err(|error| error.to_string())?;
        println!(
            "READY synthetic-pose socket={socket} epoch={:?}",
            service.epoch()
        );
        std::io::stdout()
            .flush()
            .map_err(|error| error.to_string())?;
        let fixture = publish_pose_fixture(
            &service,
            Duration::from_secs(seconds),
            Duration::from_millis(interval_ms),
            space_id,
        )
        .map_err(|error| error.to_string())?;
        let ipc = service.shutdown().map_err(|error| error.to_string())?;
        println!("SnailXR synthetic PCVR pose fixture: {fixture:?} IPC={ipc:?}");
        return Ok(());
    }
    let control: SocketAddr = arguments
        .next()
        .ok_or_else(|| usage(&executable))?
        .parse()
        .map_err(|error| {
            format!(
                "invalid control bind address: {error}\n{}",
                bind_address_hint()
            )
        })?;
    let realtime: SocketAddr = arguments
        .next()
        .ok_or_else(|| usage(&executable))?
        .parse()
        .map_err(|error| {
            format!(
                "invalid realtime bind address: {error}\n{}",
                bind_address_hint()
            )
        })?;
    match command.as_str() {
        "pcvr-zero-copy" => run_pcvr_zero_copy(control, realtime, &mut arguments, &executable),
        "m9-calibration-ipc" => {
            let socket = arguments.next().ok_or_else(|| usage(&executable))?;
            let source_space_id = arguments
                .next()
                .ok_or_else(|| usage(&executable))?
                .parse::<u64>()
                .map_err(|e| e.to_string())?;
            let seconds = arguments
                .next()
                .map_or(Ok(60), |v| v.parse::<u64>())
                .map_err(|e| e.to_string())?;
            if seconds == 0 || arguments.next().is_some() {
                return Err(usage(&executable));
            }
            let service = CalibrationIpcService::bind(&socket).map_err(|e| e.to_string())?;
            let mut sink = CalibrationTrackingSink::new(service.mailbox(), source_space_id)
                .map_err(|e| e.to_string())?;
            let server = M6Server::bind(ServerConfig::m6(
                control,
                realtime,
                Duration::from_secs(seconds),
            ))
            .map_err(|e| e.to_string())?;
            println!(
                "READY calibration IPC: {:?} socket={socket}; no automatic correspondence/control",
                server.endpoints()
            );
            std::io::stdout().flush().map_err(|e| e.to_string())?;
            let report = server
                .run_with_runtime(&mut sink)
                .map_err(|e| e.to_string())?;
            let ipc = service.shutdown().map_err(|e| e.to_string())?;
            println!("CALIBRATION IPC receiver={report:#?} sink={:?} service={ipc:?}; physical alignment NOT approved", sink.report());
            Ok(())
        }
        "m9-ipc-tracking" => {
            let socket = arguments.next().ok_or_else(|| usage(&executable))?;
            let space_id = arguments
                .next()
                .ok_or_else(|| usage(&executable))?
                .parse::<u64>()
                .map_err(|error| format!("invalid source space id: {error}"))?;
            let generation = arguments
                .next()
                .ok_or_else(|| usage(&executable))?
                .parse::<u32>()
                .map_err(|error| format!("invalid source generation: {error}"))?;
            let spatial_revision = arguments
                .next()
                .ok_or_else(|| usage(&executable))?
                .parse::<u64>()
                .map_err(|error| format!("invalid spatial revision: {error}"))?;
            let seconds = arguments
                .next()
                .map_or(Ok(60), |value| value.parse::<u64>())
                .map_err(|error| format!("invalid duration: {error}"))?;
            if arguments.next().is_some() || seconds == 0 {
                return Err(usage(&executable));
            }
            let binding = PoseSourceBinding {
                source_space_id: space_id,
                generation: ReferenceSpaceGeneration::new(generation)
                    .ok_or("source generation must be nonzero")?,
                spatial_transform_revision: spatial_revision,
            };
            let service = PoseIpcService::bind(&socket).map_err(|error| error.to_string())?;
            let mut sink =
                IpcTrackingSink::new(service.slot(), binding).map_err(|error| error.to_string())?;
            let server = M6Server::bind(ServerConfig::m6(
                control,
                realtime,
                Duration::from_secs(seconds),
            ))
            .map_err(|error| error.to_string())?;
            println!("SnailXR M9 IPC source listening: {:?} socket={socket}; QuestM6 poses retain Quest LOCAL coordinates", server.endpoints());
            let report = server
                .run_with_runtime(&mut sink)
                .map_err(|error| error.to_string())?;
            let ipc = service.shutdown().map_err(|error| error.to_string())?;
            println!(
                "SnailXR M9 IPC receiver: {report:#?} sink={:?} IPC={ipc:?}",
                sink.report()
            );
            Ok(())
        }
        "m6-tracking" | "m9-mock-tracking" | "m9-calibration-observe" => {
            let duration_seconds = arguments
                .next()
                .map_or(Ok(60_u64), |value| value.parse::<u64>())
                .map_err(|error| format!("invalid run duration: {error}"))?;
            if duration_seconds == 0 || arguments.next().is_some() {
                return Err(usage(&executable));
            }
            let server = M6Server::bind(ServerConfig::m6(
                control,
                realtime,
                Duration::from_secs(duration_seconds),
            ))
            .map_err(|error| format_operator_error(&error))?;
            let endpoints = server.endpoints();
            if command == "m9-calibration-observe" {
                let mut observer = CalibrationObserver::new(CalibrationPolicy::default());
                println!("SnailXR calibration observation READY: control={} realtime={} duration_s={duration_seconds}; raw Quest-space candidates only, no transform installed", endpoints.control, endpoints.realtime);
                std::io::stdout()
                    .flush()
                    .map_err(|error| error.to_string())?;
                let report = server
                    .run_with_runtime(&mut observer)
                    .map_err(|error| format_operator_error(&error))?;
                println!("SnailXR calibration receiver report: {report:#?}");
                println!(
                    "SnailXR calibration observation (NOT physical alignment approval): {:#?}",
                    observer.report()
                );
            } else if command == "m9-mock-tracking" {
                println!(
                    "SnailXR M9 mock runtime listening: control={} realtime={} duration_s={duration_seconds}",
                    endpoints.control, endpoints.realtime
                );
                let mut runtime = MockRuntime::default();
                let report = server
                    .run_with_runtime(&mut runtime)
                    .map_err(|error| format_operator_error(&error))?;
                println!("SnailXR M9 mock server report: {report:#?}");
                println!("SnailXR M9 mock runtime report: {:#?}", runtime.report());
            } else {
                println!(
                    "SnailXR M6 receiver listening: control={} realtime={} duration_s={duration_seconds}",
                    endpoints.control, endpoints.realtime
                );
                warn_if_unspecified_bind(endpoints.control, endpoints.realtime);
                let report = server
                    .run()
                    .map_err(|error| format_operator_error(&error))?;
                println!("SnailXR M6 receiver report: {report:#?}");
            }
            Ok(())
        }
        "m7-synthetic" | "m8-avc-fixture" | "m8-avc-dependent" => {
            let frame_count = arguments
                .next()
                .map_or(
                    Ok(if command != "m7-synthetic" {
                        8_u32
                    } else {
                        300_u32
                    }),
                    |value| value.parse::<u32>(),
                )
                .map_err(|error| format!("invalid frame count: {error}"))?;
            let duration_seconds = arguments
                .next()
                .map_or(Ok(60_u64), |value| value.parse::<u64>())
                .map_err(|error| format!("invalid run duration: {error}"))?;
            let impairment = match arguments.next().as_deref() {
                None | Some("none") => SyntheticImpairment::None,
                Some("qualification") => SyntheticImpairment::Qualification,
                Some("recovery-retry") => SyntheticImpairment::RecoveryRetry,
                Some("avc-qualification") => SyntheticImpairment::AvcQualification,
                Some("avc-deferred-recovery") => SyntheticImpairment::AvcDeferredRecovery,
                Some("avc-whole-frame-loss") => SyntheticImpairment::AvcWholeFrameLoss,
                Some("avc-recovery-churn") => SyntheticImpairment::AvcRecoveryChurn,
                Some("avc-recovery-retry") => SyntheticImpairment::AvcRecoveryRetry,
                Some("avc-late-frame") => SyntheticImpairment::AvcLateFrame,
                Some(_) => return Err(usage(&executable)),
            };
            let min_avc_send_lead_ms = if command == "m7-synthetic" {
                None
            } else {
                arguments
                    .next()
                    .map(|value| value.parse::<u64>())
                    .transpose()
                    .map_err(|error| format!("invalid AVC minimum lead: {error}"))?
            };
            if frame_count == 0 || duration_seconds == 0 || arguments.next().is_some() {
                return Err(usage(&executable));
            }
            let mut config = SyntheticServerConfig::m7(
                control,
                realtime,
                Duration::from_secs(duration_seconds),
                frame_count,
            );
            config.impairment = impairment;
            if let Some(min_avc_send_lead_ms) = min_avc_send_lead_ms {
                config.min_avc_send_lead_ms = min_avc_send_lead_ms;
            }
            config.source = match command.as_str() {
                "m8-avc-fixture" => VideoSourceProfile::AvcFixture,
                "m8-avc-dependent" => VideoSourceProfile::AvcDependent,
                _ => VideoSourceProfile::Synthetic,
            };
            let server =
                M7SyntheticServer::bind(config).map_err(|error| format_operator_error(&error))?;
            let endpoints = server.endpoints();
            println!(
                "SnailXR finite video sender listening: control={} realtime={} profile={:?} frame_count={frame_count} duration_s={duration_seconds} impairment={impairment:?} min_avc_send_lead_ms={}",
                endpoints.control, endpoints.realtime, config.source, config.min_avc_send_lead_ms,
            );
            warn_if_unspecified_bind(endpoints.control, endpoints.realtime);
            let report = server
                .run()
                .map_err(|error| format_operator_error(&error))?;
            println!("SnailXR finite video sender report: {report:#?}");
            Ok(())
        }
        _ => Err(usage(&executable)),
    }
}

fn codec_label(codec: CodecId) -> &'static str {
    if codec == CodecId::HEVC {
        "hevc"
    } else if codec == CodecId::AVC {
        "avc"
    } else if codec == CodecId::AV1 {
        "av1"
    } else {
        "other"
    }
}

const fn color_bits(depth: ColorDepth) -> u8 {
    match depth {
        ColorDepth::Bit8 => 8,
        ColorDepth::Bit10 => 10,
    }
}

fn parse_resample_quality(arg: &str, executable: &str) -> Result<ResampleQuality, String> {
    parse_resample(arg).ok_or_else(|| usage(executable))
}

/// `pcvr-zero-copy` stream pipeline driven by the [`ControlApplier`]: the
/// frame host plus the ABR controller owned by the main loop.
struct ZeroCopyStream<'a> {
    frame_host: &'a FrameIpcHostService,
    abr: &'a mut AbrController,
    mailbox: &'a LiveVideoMailbox,
    desktop: Option<&'a snail_server::DesktopLink>,
    body: &'a BodyControl,
    /// Setting 38: which source may write the body block.
    body_gate: &'a snail_server::body_source::BodySourceGate,
    pose_slot: &'a snail_local_ipc::LatestPoseInputSlot,
    #[cfg(target_os = "linux")]
    audio: Option<&'a snail_audio::LinuxAudioRuntime>,
    streamers: Option<&'a snail_server::streamers::StreamersLink>,
    /// Shared with the pose sink (MB-4): setting 37.
    controller_safeguards: &'a AtomicBool,
    /// Shared with the pose sink: setting 43 (optical hand tracking).
    hand_tracking: &'a AtomicBool,
}

impl ZeroCopyStream<'_> {
    fn print_drs(&self, label: &str, feedback: &snail_local_ipc::ServerFrameFeedbackMsg) {
        println!(
            "DRS {label} eye={}x{} sharp={}‰",
            feedback.recommended_eye_width,
            feedback.recommended_eye_height,
            feedback.sharpness_mille
        );
    }
}

impl StreamControl for ZeroCopyStream<'_> {
    fn set_body_source(
        &mut self,
        source: snail_server::body_source::BodySource,
    ) -> Result<(), String> {
        if self.body_gate.set(source, self.pose_slot) {
            println!("TRACKING body source: {}", source.name());
        }
        Ok(())
    }

    fn set_meta_body(
        &mut self,
        config: Option<snail_server::meta_body::MetaBodyConfig>,
    ) -> Result<(), String> {
        self.body.set_meta_config(config);
        Ok(())
    }

    fn set_body(&mut self, config: Option<snail_body::BodyConfig>) -> Result<(), String> {
        config
            .map(|c| c.validate())
            .transpose()
            .map_err(|e| e.to_string())?;
        self.body.set_config(config);
        Ok(())
    }

    fn set_desktop_video(&mut self, resolution: u8, bitrate_kbps: u32) -> Result<(), String> {
        if let Some(desktop) = self.desktop {
            desktop.set_video_settings(snail_server::DesktopVideoSettings {
                target_height: snail_server::control::desktop_resolution_height(resolution),
                bitrate_kbps,
            });
        }
        Ok(())
    }

    fn set_streamers(
        &mut self,
        settings: snail_server::streamers::StreamersSettings,
    ) -> Result<(), String> {
        match self.streamers {
            Some(link) => link.set_settings(settings),
            None => Err("clips and the OBS mirror are not available in this server".into()),
        }
    }

    fn set_controller_safeguards(&mut self, enabled: bool) -> Result<(), String> {
        self.controller_safeguards.store(enabled, Ordering::Relaxed);
        Ok(())
    }

    fn set_hand_tracking(&mut self, enabled: bool) -> Result<(), String> {
        self.hand_tracking.store(enabled, Ordering::Relaxed);
        Ok(())
    }

    fn set_foveation(&mut self, percent: u8) -> Result<(), String> {
        self.frame_host.set_foveation(percent);
        Ok(())
    }

    fn set_space_drag_speed(&mut self, percent: u16) -> Result<(), String> {
        self.pose_slot
            .set_space_drag_scale(f32::from(percent) / 100.0);
        Ok(())
    }

    fn set_ssw(&mut self, mode: SswMode, budget_kbps: u32) -> Result<(), String> {
        self.mailbox.set_ssw_mode(mode);
        self.mailbox.set_ssw_budget_kbps(budget_kbps);
        Ok(())
    }

    fn set_ten_bit_color(&mut self, on: bool) {
        self.frame_host.set_ten_bit_color(on);
    }

    fn set_phase_sync(&mut self, on: bool) {
        self.mailbox.set_phase_sync(on);
    }

    fn set_resting(&mut self, resting: bool) {
        if let Some(desktop) = self.desktop {
            desktop.set_resting(resting);
        }
    }

    fn set_vr_fps_cap(&mut self, fps: Option<u16>) -> Result<(), String> {
        self.frame_host.set_vr_fps_cap(fps);
        Ok(())
    }

    fn set_audio(
        &mut self,
        audio_enabled: bool,
        audio_volume_percent: u16,
        mic_enabled: bool,
        mic_gain_percent: u16,
    ) -> Result<(), String> {
        #[cfg(target_os = "linux")]
        if let Some(audio) = self.audio {
            audio.set_audio_config(
                audio_enabled,
                u32::from(audio_volume_percent),
                mic_enabled,
                u32::from(mic_gain_percent),
            );
        }
        #[cfg(not(target_os = "linux"))]
        let _ = (
            audio_enabled,
            audio_volume_percent,
            mic_enabled,
            mic_gain_percent,
        );
        Ok(())
    }

    fn note_headset_refresh_hz(&mut self, hz: u32) {
        self.frame_host
            .raise_headset_refresh_ceiling(hz.saturating_mul(1_000));
    }

    fn restart_stream(
        &mut self,
        eye_width: u32,
        eye_height: u32,
        refresh_millihz: u32,
        bitrate_bps: u32,
        codec: CodecPreference,
    ) -> Result<bool, String> {
        let Some(start) = self.frame_host.reconfigure_with_codec(
            eye_width,
            eye_height,
            refresh_millihz,
            bitrate_bps,
            codec,
        )?
        else {
            println!("CODEC PREFERENCE updated to {}", codec.name());
            return Ok(false);
        };
        self.abr.rebase(bitrate_bps);
        println!(
            "RECONFIGURED stream={} rev={} codec={} color={}bit eye={}x{}@{}mHz bitrate={}Mbps",
            start.stream_id.get(),
            start.config_revision,
            codec_label(start.configuration.codec),
            color_bits(start.color_depth),
            eye_width,
            eye_height,
            start.configuration.stream.refresh_rate_millihz(),
            bitrate_bps / 1_000_000,
        );
        Ok(true)
    }

    fn set_bitrate(&mut self, bitrate_bps: u32) -> Result<u32, String> {
        let applied = self.frame_host.set_bitrate_bps(bitrate_bps)?;
        // The new bitrate is the ceiling ABR steps down from and back up to.
        self.abr.rebase(applied);
        Ok(applied)
    }

    fn set_abr(&mut self, enabled: bool) -> Result<(), String> {
        self.abr.set_enabled(enabled);
        println!(
            "ABR enabled={enabled} bitrate={:.1}Mbps (bounds={:.1}..{:.1}Mbps)",
            f64::from(self.abr.current_bitrate_bps()) / 1_000_000.0,
            f64::from(self.abr.config().min_bitrate_bps) / 1_000_000.0,
            f64::from(self.abr.config().max_bitrate_bps) / 1_000_000.0,
        );
        Ok(())
    }

    fn set_resample(&mut self, quality: ResampleQuality) -> Result<(), String> {
        self.frame_host.set_resample_quality(quality).map(|_| ())
    }

    fn set_sharpness(&mut self, percent: u8) -> Result<(), String> {
        self.frame_host.set_sharpness_percent(percent)
    }

    fn set_drs_bounds(&mut self, min_mille: u16, max_mille: u16) -> Result<(), String> {
        let feedback = self.frame_host.set_drs_bounds(min_mille, max_mille)?;
        self.print_drs(&format!("bounds={min_mille}..{max_mille}‰"), &feedback);
        Ok(())
    }

    fn set_manual_scale(&mut self, scale_mille: u16) -> Result<(), String> {
        let feedback = self.frame_host.set_drs_control(None, Some(scale_mille))?;
        self.print_drs(&format!("manual scale={scale_mille}‰"), &feedback);
        Ok(())
    }

    fn set_auto_drs(&mut self, enabled: bool) -> Result<(), String> {
        let feedback = self.frame_host.set_drs_control(Some(enabled), None)?;
        self.print_drs(&format!("auto={enabled}"), &feedback);
        Ok(())
    }
}

/// Everything `pcvr-zero-copy` and `serve` share once arguments are parsed.
struct ZeroCopyOptions {
    control: SocketAddr,
    realtime: SocketAddr,
    pose_socket: String,
    frame_socket: String,
    /// `serve` only: `control.sock` for `snail-server ctl`.
    control_socket: Option<PathBuf>,
    /// `serve` only: `spectator.sock` for the OBS mirror (RFC-0010).
    mirror_socket: Option<PathBuf>,
    /// Explicit `--render-node` / positional override; `None` auto-discovers the
    /// DRM render node matching the selected Vulkan GPU.
    render_node: Option<String>,
    /// `None` runs until `quit` (`serve`).
    duration: Option<Duration>,
    min_send_lead_ms: u64,
    /// Read at startup when set; `save` writes here or to the default path.
    config_path: Option<PathBuf>,
    /// Applied before server.conf: the starting point of `serve`.
    base: Vec<SettingChange>,
    /// Flags and positional stream values, applied over server.conf.
    cli: Vec<SettingChange>,
    /// LAN beacon (`serve`).
    beacon: Option<BeaconOptions>,
    /// Who may start a session (`serve`; the lab commands do not pair).
    pairing: Option<PairingGate>,
    /// Desktop capture helper socket (`serve`, UX-11).
    capture_socket: Option<PathBuf>,
    /// `--ssw-record DIR` with its length and delay (SSW plan PR-4).
    ssw_record_dir: Option<PathBuf>,
    ssw_record_seconds: u32,
    ssw_record_delay: u32,
    /// `--hsaa-record DIR` with its length and delay (HSAA plan HSAA-0).
    hsaa_record_dir: Option<PathBuf>,
    hsaa_record_seconds: u32,
    hsaa_record_delay: u32,
    /// Machine-readable events (F2); readers attach in `serve` only when asked.
    events: snail_server::Events,
}

struct BeaconOptions {
    name: String,
    server_id: [u8; 16],
    port: u16,
}

impl ZeroCopyOptions {
    fn new(control: SocketAddr, realtime: SocketAddr) -> Self {
        Self {
            control,
            realtime,
            pose_socket: String::new(),
            frame_socket: String::new(),
            control_socket: None,
            mirror_socket: None,
            render_node: None,
            duration: Some(Duration::from_secs(300)),
            min_send_lead_ms: 4,
            config_path: None,
            base: Vec::new(),
            cli: Vec::new(),
            beacon: None,
            pairing: None,
            capture_socket: None,
            ssw_record_dir: None,
            ssw_record_seconds: DEFAULT_SSW_RECORD_SECONDS,
            ssw_record_delay: 0,
            hsaa_record_dir: None,
            hsaa_record_seconds: DEFAULT_HSAA_RECORD_SECONDS,
            hsaa_record_delay: 0,
            events: snail_server::Events::new(),
        }
    }

    /// Takes `arg` (and its value) when it is a flag both commands accept.
    fn parse_stream_flag(
        &mut self,
        arg: &str,
        arguments: &mut impl Iterator<Item = String>,
        executable: &str,
    ) -> Result<bool, String> {
        let toggle = |key, on| SettingChange::new(key, SettingValue::Bool(on));
        match arg {
            "--auto-drs" => self.cli.push(toggle(SettingKey::AutoDrs, true)),
            "--no-auto-drs" => self.cli.push(toggle(SettingKey::AutoDrs, false)),
            "--abr" => self.cli.push(toggle(SettingKey::Abr, true)),
            "--no-abr" => self.cli.push(toggle(SettingKey::Abr, false)),
            "--audio" => self.cli.push(toggle(SettingKey::AudioEnabled, true)),
            "--no-audio" => self.cli.push(toggle(SettingKey::AudioEnabled, false)),
            "--mic" => self.cli.push(toggle(SettingKey::MicEnabled, true)),
            "--no-mic" => self.cli.push(toggle(SettingKey::MicEnabled, false)),
            "--hand-tracking" => self.cli.push(toggle(SettingKey::HandTracking, true)),
            "--no-hand-tracking" => self.cli.push(toggle(SettingKey::HandTracking, false)),
            "--codec" | "--resample" | "--sharpness" | "--bitrate-mbps" | "--min-scale"
            | "--max-scale" | "--ssw" | "--ssw-budget-kbps" | "--audio-volume" | "--mic-gain"
            | "--fbt" | "--body-height-cm" => {
                let key = match arg {
                    "--fbt" => SettingKey::BodyTracking,
                    "--body-height-cm" => SettingKey::BodyHeightCm,
                    "--codec" => SettingKey::Codec,
                    "--resample" => SettingKey::Resample,
                    "--sharpness" => SettingKey::SharpnessPercent,
                    "--bitrate-mbps" => SettingKey::BitrateKbps,
                    "--min-scale" => SettingKey::DrsMinPercent,
                    "--ssw" => SettingKey::SswMode,
                    "--ssw-budget-kbps" => SettingKey::SswMotionBudgetKbps,
                    "--audio-volume" => SettingKey::AudioVolumePercent,
                    "--mic-gain" => SettingKey::MicGainPercent,
                    _ => SettingKey::DrsMaxPercent,
                };
                let text = arguments.next().ok_or_else(|| usage(executable))?;
                let value = parse_value(key, &text)
                    .ok_or_else(|| format!("invalid {arg} '{text}'\n{}", usage(executable)))?;
                self.cli.push(SettingChange::new(key, value));
            }
            "--min-send-lead-ms" => {
                let lead: u64 = arguments
                    .next()
                    .ok_or_else(|| usage(executable))?
                    .parse()
                    .map_err(|e| format!("invalid min-send-lead-ms: {e}"))?;
                if !(2..=16).contains(&lead) {
                    return Err("min-send-lead-ms must be in 2..=16".into());
                }
                self.min_send_lead_ms = lead;
            }
            "--config" => {
                self.config_path = Some(PathBuf::from(
                    arguments.next().ok_or_else(|| usage(executable))?,
                ));
            }
            "--ssw-record" => {
                self.ssw_record_dir = Some(PathBuf::from(
                    arguments.next().ok_or_else(|| usage(executable))?,
                ));
            }
            "--ssw-record-seconds" | "--ssw-record-delay" => {
                let value: u32 = arguments
                    .next()
                    .ok_or_else(|| usage(executable))?
                    .parse()
                    .map_err(|e| format!("invalid {arg}: {e}"))?;
                if arg == "--ssw-record-seconds" {
                    self.ssw_record_seconds = value;
                } else {
                    self.ssw_record_delay = value;
                }
            }
            "--hsaa-record" => {
                self.hsaa_record_dir = Some(PathBuf::from(
                    arguments.next().ok_or_else(|| usage(executable))?,
                ));
            }
            "--hsaa-record-seconds" | "--hsaa-record-delay" => {
                let value: u32 = arguments
                    .next()
                    .ok_or_else(|| usage(executable))?
                    .parse()
                    .map_err(|e| format!("invalid {arg}: {e}"))?;
                if arg == "--hsaa-record-seconds" {
                    self.hsaa_record_seconds = value;
                } else {
                    self.hsaa_record_delay = value;
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

fn run_pcvr_zero_copy(
    control: SocketAddr,
    realtime: SocketAddr,
    arguments: &mut impl Iterator<Item = String>,
    executable: &str,
) -> Result<(), String> {
    let mut options = ZeroCopyOptions::new(control, realtime);
    options.pose_socket = arguments.next().ok_or_else(|| usage(executable))?;
    options.frame_socket = arguments.next().ok_or_else(|| usage(executable))?;
    let mut pos_idx = 0_usize;
    while let Some(arg) = arguments.next() {
        if options.parse_stream_flag(&arg, arguments, executable)? {
            continue;
        }
        let number = |what: &str| {
            arg.parse::<u32>()
                .map_err(|e| format!("invalid {what}: {e}"))
        };
        match pos_idx {
            0 => options.render_node = Some(arg.clone()),
            1 => options
                .cli
                .push(u32_setting(SettingKey::EyeWidth, number("eye width")?)),
            2 => options
                .cli
                .push(u32_setting(SettingKey::EyeHeight, number("eye height")?)),
            3 => options
                .cli
                .push(u32_setting(SettingKey::RefreshHz, number("refresh Hz")?)),
            4 => {
                let seconds: u64 = arg
                    .parse()
                    .map_err(|e| format!("invalid run duration: {e}"))?;
                if seconds == 0 {
                    return Err(usage(executable));
                }
                options.duration = Some(Duration::from_secs(seconds));
            }
            _ => return Err(usage(executable)),
        }
        pos_idx += 1;
    }
    run_zero_copy(options, executable)
}

/// `serve`: the long-running product server. With a v0.7 headset and the
/// `snail-capture` helper running it shows the desktop while no VR
/// application is connected, and switches to the application when one
/// connects (UX-11; `--no-desktop` keeps it immersive only).
///
/// Headsets must pair before anything of a session starts;
/// `--allow-unpaired` also admits, with restricted capabilities, those too old
/// to pair.
///
/// Fixed defaults instead of positional arguments: listens on `0.0.0.0`
/// 39451/39452, keeps the IPC sockets in the private directory `vrclient`
/// finds by itself, loads and saves `~/.config/snailxr/server.conf`, runs
/// until `quit`, and announces itself on the LAN.
struct ServeCli {
    discovery_port: Option<u16>,
    name: Option<String>,
    ipc_dir: Option<PathBuf>,
    desktop: bool,
    allow_unpaired: bool,
    capture_socket: Option<PathBuf>,
    events_fd: Option<i32>,
    events_socket: Option<PathBuf>,
    options: ZeroCopyOptions,
}

fn parse_serve_cli(
    arguments: &mut impl Iterator<Item = String>,
    executable: &str,
) -> Result<ServeCli, String> {
    let mut bind_ip = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
    let mut control_port = SERVE_CONTROL_PORT;
    let mut realtime_port = SERVE_REALTIME_PORT;
    let mut discovery_port = Some(DISCOVERY_PORT);
    let mut name = None;
    let mut ipc_dir = None;
    let mut desktop = true;
    let mut allow_unpaired = false;
    let mut capture_socket = None;
    let mut events_fd: Option<i32> = None;
    let mut events_socket: Option<PathBuf> = None;
    let mut options = ZeroCopyOptions::new(
        SocketAddr::new(bind_ip, control_port),
        SocketAddr::new(bind_ip, realtime_port),
    );
    options.duration = None;
    options.base = serve_defaults();
    while let Some(arg) = arguments.next() {
        if options.parse_stream_flag(&arg, arguments, executable)? {
            continue;
        }
        let mut value = |what: &str| {
            arguments
                .next()
                .ok_or_else(|| format!("{arg}: missing {what}\n{}", usage(executable)))
        };
        let port = |text: String| {
            text.parse::<u16>()
                .ok()
                .filter(|port| *port != 0)
                .ok_or_else(|| format!("{arg}: invalid port '{text}'"))
        };
        match arg.as_str() {
            "--name" => {
                let text = value("name")?;
                if !valid_server_name(&text) {
                    return Err(format!(
                        "--name: 1-{MAX_SERVER_NAME_BYTES} UTF-8 bytes without control characters"
                    ));
                }
                name = Some(text);
            }
            "--bind" => {
                let text = value("IP address")?;
                bind_ip = text
                    .parse()
                    .map_err(|_| format!("--bind: invalid IP address '{text}'"))?;
            }
            "--control-port" => control_port = port(value("port")?)?,
            "--realtime-port" => realtime_port = port(value("port")?)?,
            "--discovery-port" => discovery_port = Some(port(value("port")?)?),
            "--no-discovery" => discovery_port = None,
            "--render-node" => options.render_node = Some(value("path")?),
            "--ipc-dir" => ipc_dir = Some(PathBuf::from(value("directory")?)),
            "--capture-socket" => capture_socket = Some(PathBuf::from(value("path")?)),
            "--no-desktop" => desktop = false,
            "--allow-unpaired" => allow_unpaired = true,
            "--events-fd" => {
                let text = value("descriptor number")?;
                events_fd = Some(
                    text.parse::<i32>()
                        .ok()
                        .filter(|fd| *fd >= 3)
                        .ok_or_else(|| format!("--events-fd: '{text}' is not a descriptor >= 3"))?,
                );
            }
            "--events-socket" => events_socket = Some(PathBuf::from(value("path")?)),
            _ => return Err(usage(executable)),
        }
    }
    options.control = SocketAddr::new(bind_ip, control_port);
    options.realtime = SocketAddr::new(bind_ip, realtime_port);
    Ok(ServeCli {
        discovery_port,
        name,
        ipc_dir,
        desktop,
        allow_unpaired,
        capture_socket,
        events_fd,
        events_socket,
        options,
    })
}

fn run_serve(arguments: &mut impl Iterator<Item = String>, executable: &str) -> Result<(), String> {
    let ServeCli {
        discovery_port,
        name,
        ipc_dir,
        desktop,
        allow_unpaired,
        capture_socket,
        events_fd,
        events_socket,
        mut options,
    } = parse_serve_cli(arguments, executable)?;
    if options.config_path.is_none() {
        options.config_path = default_server_conf_path();
    }

    let explicit_ipc_dir = ipc_dir.is_some();
    let ipc_dir = match ipc_dir {
        Some(directory) => directory,
        None => default_ipc_dir()
            .ok_or("cannot find a private IPC directory: set HOME or XDG_RUNTIME_DIR")?,
    };
    prepare_private_dir(&ipc_dir)
        .map_err(|e| format!("IPC directory {}: {e}", ipc_dir.display()))?;
    for (field, file) in [
        (&mut options.pose_socket, "pose.sock"),
        (&mut options.frame_socket, "frame.sock"),
    ] {
        let path = ipc_dir.join(file);
        clear_stale_socket(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        *field = path.to_string_lossy().into_owned();
    }
    let admin_ipc_dir = if explicit_ipc_dir {
        ipc_dir.clone()
    } else {
        let dir = default_admin_ipc_dir().unwrap_or_else(|| ipc_dir.clone());
        prepare_private_dir(&dir)
            .map_err(|e| format!("admin IPC directory {}: {e}", dir.display()))?;
        dir
    };
    let control_socket = admin_ipc_dir.join(snail_server::control::CONTROL_SOCKET_NAME);
    clear_stale_socket(&control_socket)
        .map_err(|e| format!("{}: {e}", control_socket.display()))?;
    options.control_socket = Some(control_socket);
    options.mirror_socket = Some(ipc_dir.join(snail_local_ipc::mirror::MIRROR_SOCKET_NAME));

    if desktop {
        options.capture_socket = Some(
            capture_socket
                .or_else(default_capture_socket)
                .ok_or("cannot find the capture helper socket: set XDG_RUNTIME_DIR or HOME, or pass --capture-socket")?,
        );
    }

    // Pairing binds secrets to this identity, with or without the beacon.
    let id_path = default_server_id_path()
        .ok_or("cannot locate ~/.config for server_id: set HOME or XDG_CONFIG_HOME")?;
    let server_id = load_or_create_server_id(&id_path)
        .map_err(|e| format!("server identity {}: {e}", id_path.display()))?;
    let secrets_path = default_paired_headsets_path()
        .ok_or("cannot locate ~/.config for paired headsets: set HOME or XDG_CONFIG_HOME")?;
    // Readers attach before anything starts, so a bad flag fails fast and none misses `ready`.
    if let Some(fd) = events_fd {
        options
            .events
            .attach_fd(fd)
            .map_err(|e| format!("--events-fd: {e}"))?;
    }
    let _events_socket = match &events_socket {
        Some(path) => {
            snail_server::socket_guard::validate_private_socket_parent(path, "events socket")
                .map_err(|e| format!("--events-socket {}: {e}", path.display()))?;
            clear_stale_socket(path).map_err(|e| format!("{}: {e}", path.display()))?;
            Some(
                options
                    .events
                    .listen(path.clone())
                    .map_err(|e| format!("--events-socket {}: {e}", path.display()))?,
            )
        }
        None => None,
    };
    options.pairing = Some(
        PairingGate::new(server_id, secrets_path)
            .allow_unpaired(allow_unpaired)
            .with_events(options.events.clone()),
    );
    if let Some(port) = discovery_port {
        options.beacon = Some(BeaconOptions {
            name: name.unwrap_or_else(default_server_name),
            server_id,
            port,
        });
    }
    run_zero_copy(options, executable)
}

/// `serve` starts from the values of `tools/run_pcvr_server.sh` (Quest 3S
/// panel, 70 Mbps, Auto-DRS off) instead of the lab's 640x360.
/// `server.conf` and flags still override them.
/// One line of SSW state: settings, the frame thread's counters and the
/// headset's latest `SswTelemetry`.
fn ssw_status_line(mailbox: &LiveVideoMailbox, stats: &SswSendStats) -> String {
    let (published, replaced) = mailbox.ssw_mailbox_counts();
    let ms = |ns: u64| ns as f64 / 1e6;
    let mean_bytes = stats
        .payload_bytes_total
        .checked_div(stats.fields)
        .unwrap_or(0);
    let headset = mailbox.ssw_telemetry().map_or_else(
        || "headset=none".to_owned(),
        |t| {
            format!(
                "headset=(synth={} real={} skip no_field={} cut={} rev={} ratio={} prev={} late={} rejected={} warp_p50={}us lead_p50={}us)",
                t.synth_frames,
                t.real_frames,
                t.skip_no_field,
                t.skip_scene_cut,
                t.skip_revision,
                t.skip_ratio,
                t.skip_prev_mismatch,
                t.late_field,
                t.chunks_rejected,
                t.warp_gpu_us_p50,
                t.field_lead_us_p50
            )
        },
    );
    format!(
        "SSW mode={} budget={}kbps active={} depth={} hands={} est={} fields={} (with_depth={} with_hands={} published={published} replaced={replaced}) coarse={} over_budget={} skip_interval={} skip_key={} cuts={} resets={} unpublished={} errors={} bytes last={} mean={mean_bytes} max={} me_gpu={:.2}ms (max {:.2}, depth {:.2}) me_wall={:.2}ms hands_ms={:.2} (max {:.2}, busy {}) {headset}",
        mailbox.ssw_mode().name(),
        mailbox.ssw_budget_kbps(),
        mailbox.ssw_active(),
        mailbox.ssw_depth_active(),
        mailbox.ssw_hands_active(),
        stats.estimates,
        stats.fields,
        stats.with_depth,
        stats.with_hands,
        stats.coarsened,
        stats.over_budget,
        stats.skipped_interval,
        stats.skipped_keyframe,
        stats.scene_cuts,
        stats.resets,
        stats.unpublished,
        stats.errors,
        stats.last_payload_bytes,
        stats.max_payload_bytes,
        ms(stats.me_gpu_ns_last),
        ms(stats.me_gpu_ns_max),
        ms(stats.depth_gpu_ns_last),
        ms(stats.me_wall_ns_last),
        ms(stats.hands_ns_last),
        ms(stats.hands_ns_max),
        stats.hands_busy,
    )
}

fn serve_defaults() -> Vec<SettingChange> {
    vec![
        u32_setting(SettingKey::EyeWidth, 1_600),
        u32_setting(SettingKey::EyeHeight, 1_792),
        u32_setting(SettingKey::RefreshHz, 90),
        u32_setting(SettingKey::BitrateKbps, 70_000),
        SettingChange::new(SettingKey::AutoDrs, SettingValue::Bool(false)),
    ]
}

/// `snail-server ctl [--ipc-dir DIR] <command…>`: one stdin command to a running `serve`.
fn run_ctl(arguments: &mut impl Iterator<Item = String>, executable: &str) -> Result<(), String> {
    let mut ipc_dir: Option<PathBuf> = None;
    let mut rest = Vec::new();
    while let Some(arg) = arguments.next() {
        if rest.is_empty() && arg == "--ipc-dir" {
            let dir = arguments
                .next()
                .ok_or_else(|| format!("usage: {executable} ctl [--ipc-dir DIR] <command>"))?;
            ipc_dir = Some(PathBuf::from(dir));
        } else if rest.is_empty() {
            if let Some(dir) = arg.strip_prefix("--ipc-dir=") {
                ipc_dir = Some(PathBuf::from(dir));
            } else {
                rest.push(arg);
            }
        } else {
            rest.push(arg);
        }
    }
    let line = rest.join(" ");
    if line.trim().is_empty() {
        return Err(format!(
            "usage: {executable} ctl [--ipc-dir DIR] <command>   (e.g. '{executable} ctl clip save')"
        ));
    }
    let path = match ipc_dir {
        Some(dir) => dir.join(snail_server::control::CONTROL_SOCKET_NAME),
        None => {
            let admin = default_admin_ipc_dir()
                .map(|dir| dir.join(snail_server::control::CONTROL_SOCKET_NAME));
            let legacy =
                default_ipc_dir().map(|dir| dir.join(snail_server::control::CONTROL_SOCKET_NAME));
            match (admin, legacy) {
                (Some(a), _) if a.exists() => a,
                (_, Some(l)) if l.exists() => l,
                (Some(a), _) => a,
                (None, Some(l)) => l,
                (None, None) => {
                    return Err(
                        "cannot find the IPC directory: set HOME or XDG_RUNTIME_DIR".to_owned()
                    );
                }
            }
        }
    };
    let reply = snail_server::control::send_control_line(&path, &line)
        .map_err(|e| format!("{}: {e} (is 'snail-server serve' running?)", path.display()))?;
    if let Some(error) = reply.strip_prefix("ERROR ") {
        return Err(error.to_owned());
    }
    // `OK {...}` (status --json) is printed as the bare JSON line.
    let reply = match reply.strip_prefix("OK ") {
        Some(json) if json.starts_with('{') => json,
        _ => &reply,
    };
    println!("{reply}");
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RenderNodeSource {
    Explicit,
    AutoDiscovered,
    DefaultFallback,
}

impl RenderNodeSource {
    fn label(self) -> &'static str {
        match self {
            Self::Explicit => "override",
            Self::AutoDiscovered => "auto-discovered",
            Self::DefaultFallback => "fallback",
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
struct ResolvedRenderNode {
    path: String,
    source: RenderNodeSource,
    gpu_name: Option<String>,
}

fn resolve_render_node_with<F>(
    explicit: Option<String>,
    discover: F,
) -> (ResolvedRenderNode, Option<String>)
where
    F: FnOnce() -> Result<snail_gpu::DiscoveredRenderNode, snail_gpu::GpuError>,
{
    if let Some(path) = explicit {
        return (
            ResolvedRenderNode {
                path,
                source: RenderNodeSource::Explicit,
                gpu_name: None,
            },
            None,
        );
    }
    match discover() {
        Ok(info) => {
            if let Some(node) = info.render_node {
                (
                    ResolvedRenderNode {
                        path: node.to_string_lossy().into_owned(),
                        source: RenderNodeSource::AutoDiscovered,
                        gpu_name: Some(info.device_name),
                    },
                    None,
                )
            } else {
                let warning = format!(
                    "warning: could not match Vulkan GPU '{}' (vendor=0x{:04x}) to a /dev/dri/renderD* node; falling back to {}",
                    info.device_name,
                    info.vendor_id,
                    snail_gpu::DEFAULT_RENDER_NODE,
                );
                (
                    ResolvedRenderNode {
                        path: snail_gpu::DEFAULT_RENDER_NODE.to_owned(),
                        source: RenderNodeSource::DefaultFallback,
                        gpu_name: Some(info.device_name),
                    },
                    Some(warning),
                )
            }
        }
        Err(err) => {
            let warning = format!(
                "warning: Vulkan GPU render-node auto-discovery failed ({err}); falling back to {}",
                snail_gpu::DEFAULT_RENDER_NODE,
            );
            (
                ResolvedRenderNode {
                    path: snail_gpu::DEFAULT_RENDER_NODE.to_owned(),
                    source: RenderNodeSource::DefaultFallback,
                    gpu_name: None,
                },
                Some(warning),
            )
        }
    }
}

fn run_zero_copy(options: ZeroCopyOptions, executable: &str) -> Result<(), String> {
    let options_control_socket = options.control_socket.clone();
    let options_mirror_socket = options.mirror_socket.clone();
    let ZeroCopyOptions {
        control,
        realtime,
        pose_socket,
        frame_socket,
        render_node,
        duration,
        min_send_lead_ms,
        config_path,
        base,
        cli,
        beacon: beacon_options,
        pairing,
        capture_socket,
        ssw_record_dir,
        ssw_record_seconds,
        ssw_record_delay,
        hsaa_record_dir,
        hsaa_record_seconds,
        hsaa_record_delay,
        events,
        control_socket: _,
        mirror_socket: _,
    } = options;
    let desktop_link = capture_socket
        .as_ref()
        .map(|_| Arc::new(snail_server::DesktopLink::default()));
    let dashboard_hub = Arc::new(snail_server::DashboardOverlayHub::new());
    let dashboard_socket =
        PathBuf::from(&pose_socket).with_file_name(snail_local_ipc::DASHBOARD_SOCKET_NAME);
    let ssw_record = ssw_record_dir.map(|dir| SswRecordRequest {
        dir,
        seconds: ssw_record_seconds,
        delay_seconds: ssw_record_delay,
    });
    if let Some(request) = &ssw_record {
        request.validate()?;
    }
    let hsaa_record = hsaa_record_dir.map(|dir| HsaaRecordRequest {
        dir,
        seconds: hsaa_record_seconds,
        delay_seconds: hsaa_record_delay,
    });
    if let Some(request) = &hsaa_record {
        request.validate()?;
    }

    let mut hsaa_jitter = false;
    let file_changes = match &config_path {
        Some(path) => {
            match load_server_conf(path).map_err(|e| format!("{}: {e}", path.display()))? {
                Some(conf) => {
                    for warning in &conf.warnings {
                        eprintln!("warning: {warning}");
                    }
                    if !conf.unknown_keys.is_empty() {
                        eprintln!(
                            "note: {} has keys this server does not know (ignored): {}",
                            path.display(),
                            conf.unknown_keys.join(", ")
                        );
                    }
                    hsaa_jitter = conf.hsaa_jitter == Some(true);
                    conf.changes
                }
                None => {
                    eprintln!(
                        "note: {} does not exist yet; 'save' creates it",
                        path.display()
                    );
                    Vec::new()
                }
            }
        }
        None => Vec::new(),
    };
    // Tracking settings the headset changed last time (tracking plan §2).
    let tracking_path = config_path
        .clone()
        .or_else(default_server_conf_path)
        .map(|path| snail_server::control::tracking_conf_path(&path));
    let mut tracking_proportions = None;
    let tracking_changes = match &tracking_path {
        Some(path) => match load_server_conf(path) {
            Ok(Some(conf)) => {
                for warning in &conf.warnings {
                    eprintln!("warning: {}: {warning}", path.display());
                }
                if let Ok(text) = std::fs::read_to_string(path) {
                    let (found, warnings) = snail_server::control::tracking_proportions(&text);
                    for warning in warnings {
                        eprintln!("warning: {warning}");
                    }
                    tracking_proportions = found;
                }
                conf.changes
            }
            Ok(None) => Vec::new(),
            Err(error) => {
                eprintln!("warning: {}: {error}", path.display());
                Vec::new()
            }
        },
        None => Vec::new(),
    };
    let startup: Vec<SettingChange> = base
        .into_iter()
        .chain(file_changes)
        .chain(tracking_changes)
        .collect();
    let (settings, warnings) = resolve_startup_settings(&startup, &cli)
        .map_err(|e| format!("{e}\n{}", usage(executable)))?;
    let mut settings = settings;
    if let Some(proportions) = tracking_proportions {
        settings.body_proportions = proportions;
    }
    for warning in warnings {
        eprintln!("warning: {warning}");
    }
    // The variable is older than the setting and still turns it on.
    if ten_bit_requested_from_env() {
        settings.ten_bit_color = true;
    }
    let eye_width = settings.eye_width;
    let eye_height = settings.eye_height;
    let refresh_hz = settings.refresh_hz;
    let refresh_millihz = settings.refresh_millihz();
    let bitrate_bps = settings.bitrate_bps();
    let auto_drs = settings.auto_drs;
    let (resolved_gpu, render_node_warning) =
        resolve_render_node_with(render_node, snail_gpu::discover_render_node);
    if let Some(warning) = render_node_warning {
        eprintln!("{warning}");
    }
    let render_node = resolved_gpu.path;
    if let Some(gpu_name) = resolved_gpu.gpu_name.as_deref() {
        println!(
            "GPU selected: vulkan=\"{gpu_name}\" render_node={render_node} ({})",
            resolved_gpu.source.label(),
        );
    } else {
        println!(
            "GPU selected: render_node={render_node} ({})",
            resolved_gpu.source.label(),
        );
    }
    let hevc_hw = supports_zero_copy_codec(&render_node, VaapiCodec::Hevc);
    let av1_hw = supports_zero_copy_codec(&render_node, VaapiCodec::Av1);
    let hevc_10bit_hw = supports_zero_copy_codec_with_format(
        &render_node,
        VaapiCodec::Hevc,
        snail_server::PixelFormat::P010,
    );
    let av1_10bit_hw = supports_zero_copy_codec_with_format(
        &render_node,
        VaapiCodec::Av1,
        snail_server::PixelFormat::P010,
    );
    let mut hardware_10bit_codecs = CodecSet::EMPTY;
    if hevc_10bit_hw {
        hardware_10bit_codecs = hardware_10bit_codecs.with(CodecId::HEVC);
    }
    if av1_10bit_hw {
        hardware_10bit_codecs = hardware_10bit_codecs.with(CodecId::AV1);
    }
    let mut hardware_codecs = if hevc_hw {
        CodecSet::EMPTY.with(CodecId::HEVC).with(CodecId::AVC)
    } else {
        CodecSet::EMPTY.with(CodecId::AVC)
    };
    if av1_hw {
        hardware_codecs = hardware_codecs.with(CodecId::AV1);
    }
    let preferred_codec = match settings.codec {
        CodecPreference::Auto => {
            if hevc_hw {
                CodecId::HEVC
            } else {
                CodecId::AVC
            }
        }
        CodecPreference::Hevc => {
            if !hevc_hw {
                return Err(format!(
                    "Hardware HEVC Main (VA-API on {render_node} or NVENC) is not supported (use --codec auto or --codec avc)"
                ));
            }
            CodecId::HEVC
        }
        CodecPreference::Avc => CodecId::AVC,
        CodecPreference::Av1 => {
            if av1_hw {
                CodecId::AV1
            } else {
                eprintln!(
                    "warning: Hardware AV1 (VA-API on {render_node} or NVENC) is not supported; falling back to Auto"
                );
                settings.codec = CodecPreference::Auto;
                if hevc_hw {
                    CodecId::HEVC
                } else {
                    CodecId::AVC
                }
            }
        }
    };
    let pose_service = PoseInputIpcService::bind(&pose_socket)
        .map_err(|e| format!("pose v2 bind ({pose_socket}): {}", format_bind_io_error(&e)))?;
    let pose_slot = pose_service.slot();
    let mailbox = LiveVideoMailbox::default();
    mailbox.set_ssw_mode(settings.ssw_mode);
    mailbox.set_ssw_budget_kbps(settings.ssw_budget_kbps);
    mailbox.set_phase_sync(settings.phase_sync);
    if settings.ssw_estimator == SswEstimator::Headset {
        eprintln!(
            "warning: ssw_estimator=headset is not available yet (SSW plan PR-12); the PC estimates"
        );
    }
    if !mailbox.activate_spatial_revision(1) {
        return Err("failed to activate spatial revision 1".into());
    }
    let controller = DynamicStreamController::new_with_codec(
        SessionId::new(1),
        eye_width,
        eye_height,
        refresh_millihz,
        bitrate_bps,
        preferred_codec,
        hardware_codecs,
    )?;
    controller.set_hardware_10bit_codecs(hardware_10bit_codecs);
    controller.set_ten_bit_requested(settings.ten_bit_color);
    if settings.ten_bit_color {
        eprintln!(
            "snail-server: 10-bit color wanted (this GPU: hevc={hevc_10bit_hw}, av1={av1_10bit_hw})"
        );
    }
    controller.set_codec_preference(settings.codec);
    // Select once, outside the tracking thread. The other sources, including
    // Meta's internal fallback, keep their own behavior.
    let gait = std::env::var("SNAILXR_GAIT")
        .ok()
        .map_or(snail_body::GaitMode::Hybrid, |value| {
            value.trim().parse().unwrap_or_else(|error| {
                eprintln!("warning: unknown SNAILXR_GAIT '{value}' ({error}), using hybrid");
                snail_body::GaitMode::Hybrid
            })
        });
    let body_control = Arc::new(BodyControl::new(settings.body_config()).with_gait_mode(gait));
    body_control.set_meta_config(settings.meta_body_config());
    // Only the chosen source writes the body trackers (tracking plan §1).
    let body_gate = Arc::new(snail_server::body_source::BodySourceGate::new(
        settings.body_source,
    ));
    let controller_safeguards = Arc::new(AtomicBool::new(settings.controller_safeguards));
    let hand_tracking = Arc::new(AtomicBool::new(settings.hand_tracking));
    pose_slot.set_space_drag_scale(f32::from(settings.space_drag_speed_percent) / 100.0);
    let slimevr_bridge = snail_server::slimevr::slimevr_enabled().then(|| {
        snail_server::slimevr::SlimeVrBridge::start_gated(
            Arc::clone(&pose_slot),
            Arc::clone(&body_gate),
        )
    });
    let slimevr_trackers = slimevr_bridge
        .as_ref()
        .map(snail_server::slimevr::SlimeVrBridge::tracker_count);
    // The headset's «Tracking» bubble (protocol v0.17, tracking plan), and
    // SlimeVR's GUI port for resets, pause and proportions.
    let tracking_control = Arc::new(snail_server::tracking::TrackingControl::new());
    let slime_control = snail_server::slimevr_control::solarxr_enabled().then(|| {
        snail_server::slimevr_control::SlimeControl::start(
            snail_server::slimevr_control::solarxr_port(),
        )
    });
    let mut sink = PoseInputTrackingSink::new(
        Arc::clone(&pose_slot),
        PoseSourceBinding {
            source_space_id: 1,
            generation: ReferenceSpaceGeneration::INITIAL,
            spatial_transform_revision: 1,
        },
    )
    .with_udp_haptics()
    .with_dynamic_generation()
    .with_gated_body(Arc::clone(&body_control), Arc::clone(&body_gate))
    .with_controller_safeguards(Arc::clone(&controller_safeguards))
    .with_hand_tracking(Arc::clone(&hand_tracking));
    if let Some(horizon) = snail_server::hand_predict::horizon_from_env() {
        println!(
            "Hands: {} ms ahead for the game (SNAILXR_HAND_PREDICT_MS), except with SSW on",
            horizon.as_millis()
        );
        sink = sink.with_hand_prediction(horizon, mailbox.clone());
    }
    if let Some(bridge) = &slimevr_bridge {
        sink = sink.with_slimevr(bridge.input_handle());
    }
    // «Calibrate FBT» in VRChat: the estimated trackers strike the T-pose.
    // Its log is only read while they are the active source.
    let _vrchat_log = if snail_server::vrchat_log::auto_tpose_enabled() {
        let (control, gate) = (Arc::clone(&body_control), Arc::clone(&body_gate));
        let events = Arc::clone(&body_control);
        snail_server::vrchat_log::VrchatLogWatcher::start(
            move || {
                use snail_server::body_source::BodySource;
                matches!(gate.active(), BodySource::Estimated | BodySource::Meta) && control.is_on()
            },
            move |event| events.push_vrchat_event(event),
        )
        .map_err(|e| eprintln!("warning: VRChat auto T-pose unavailable: {e}"))
        .ok()
    } else {
        None
    };
    // Streamers (RFC-0010): clips and the OBS mirror, off until the user
    // turns them on. The link costs one idle writer thread.
    let streamers_link = match snail_server::streamers::default_clip_dir()
        .ok_or_else(|| std::io::Error::other("HOME is not set"))
        .and_then(snail_server::streamers::ClipService::start)
    {
        Ok(clips) => {
            let codecs =
                snail_server::streamers::supported_clip_codecs(std::path::Path::new(&render_node));
            let link = snail_server::streamers::StreamersLink::new(clips, codecs);
            if codecs != 0 && codecs & settings.streamers.codec.bit() == 0 {
                if let Some(fallback) = snail_protocol::ClipCodec::ALL
                    .into_iter()
                    .find(|c| codecs & c.bit() != 0)
                {
                    eprintln!(
                        "warning: clip_codec {:?} unsupported on this PC; falling back to {:?}",
                        settings.streamers.codec, fallback
                    );
                    settings.streamers.codec = fallback;
                }
            }
            if let Err(error) = link.set_settings(settings.streamers) {
                eprintln!("warning: streamers settings: {error}");
            }
            Some(link)
        }
        Err(error) => {
            eprintln!("warning: clips unavailable ({error})");
            None
        }
    };
    let frame_host = FrameIpcHostService::start(
        FrameHostConfig {
            frame_socket: PathBuf::from(&frame_socket),
            render_node: PathBuf::from(&render_node),
            initial_eye_width: eye_width,
            initial_eye_height: eye_height,
            refresh_millihz,
            bitrate_bps,
            codec: preferred_codec,
            min_send_lead_ms,
            standalone_preconfirmed: false,
            auto_drs,
            resample_quality: settings.resample,
            auto_drs_min_scale_mille: settings.drs_min_mille(),
            auto_drs_max_scale_mille: settings.drs_max_mille(),
            desktop: capture_socket
                .as_ref()
                .zip(desktop_link.as_ref())
                .map(|(socket, link)| DesktopHostConfig {
                    capture_socket: socket.clone(),
                    link: Arc::clone(link),
                    vr_disconnect_grace: snail_server::DEFAULT_VR_DISCONNECT_GRACE,
                    dashboard_socket: Some(dashboard_socket.clone()),
                    dashboard_hub: Some(Arc::clone(&dashboard_hub)),
                }),
            streamers: streamers_link.clone(),
        },
        Arc::clone(&pose_slot),
        mailbox.clone(),
        Arc::clone(&controller),
    )
    .map_err(|e| {
        format!(
            "frame IPC start ({frame_socket}, render_node={render_node}): {}",
            format_bind_io_error(&e)
        )
    })?;

    if hsaa_jitter {
        match frame_host.jitter(snail_server::JitterAction::Set(
            snail_local_ipc::JitterMode::Projection,
        )) {
            Ok(line) => eprintln!("hsaa_jitter=on (experimental): {line}"),
            Err(error) => eprintln!("warning: hsaa_jitter: {error}"),
        }
    }

    if let Some(request) = ssw_record {
        let armed = frame_host
            .ssw_record(SswRecordAction::Start(request))
            .map_err(|e| format!("--ssw-record: {e}"))?;
        println!("{armed}");
        if auto_drs {
            eprintln!(
                "warning: Auto-DRS is on; a stream resize ends the SSW recording (--no-auto-drs avoids it)"
            );
        }
    }
    if let Some(request) = hsaa_record {
        let armed = frame_host
            .hsaa_record(HsaaRecordAction::Start(request))
            .map_err(|e| format!("--hsaa-record: {e}"))?;
        println!("{armed}");
        if auto_drs {
            eprintln!(
                "warning: Auto-DRS is on; a render scale change ends the HSAA recording (--no-auto-drs avoids it)"
            );
        }
    }

    // Auto-DRS starts at 100 % (clamped); a saved manual scale is restored.
    let start_scale = 100.clamp(settings.drs_min_percent, settings.drs_max_percent);
    if !auto_drs && settings.render_scale_percent != start_scale {
        frame_host
            .set_drs_control(None, Some(settings.render_scale_mille()))
            .map_err(|e| format!("initial render scale: {e}"))?;
    }
    // Read when a headset connects (`foveated_encoding` in server.conf).
    frame_host.set_foveation(settings.foveation_percent);
    if settings.sharpness_percent > 0 {
        frame_host
            .set_sharpness_percent(settings.sharpness_percent)
            .map_err(|e| format!("initial sharpness: {e}"))?;
    }

    // `serve` has no deadline; ~136 years keeps every deadline sum finite.
    let run_duration = duration.unwrap_or(Duration::from_secs(u64::from(u32::MAX)));
    let frame_cap = duration.map_or(u32::MAX, |duration| {
        u32::try_from(duration.as_secs().saturating_mul(u64::from(refresh_hz)))
            .unwrap_or(u32::MAX)
            .max(1)
    });
    let mut srv_cfg = SyntheticServerConfig::m7(control, realtime, run_duration, frame_cap);
    srv_cfg.source = VideoSourceProfile::PcvrAvcSbs;
    srv_cfg.min_avc_send_lead_ms = min_send_lead_ms;
    srv_cfg.receiver = ReceiverConfig::pcvr();
    // The headset menu changes settings through the same applier as stdin.
    let (mut settings_host, session_settings) = settings_link();
    #[cfg(target_os = "linux")]
    let audio_runtime = if settings.audio_enabled || settings.mic_enabled {
        match snail_audio::LinuxAudioRuntime::start(true) {
            Ok(rt) => {
                rt.set_audio_config(
                    settings.audio_enabled,
                    u32::from(settings.audio_volume_percent),
                    settings.mic_enabled,
                    u32::from(settings.mic_gain_percent),
                );
                println!(
                    "AUDIO virtual drivers ready: sink=\"{}\" ({}) source=\"{}\" ({}) auto_switch=true pcm16=48kHz/5ms",
                    snail_audio::SNAILXR_AUDIO_DESCRIPTION,
                    snail_audio::SNAILXR_AUDIO_SINK_NAME,
                    snail_audio::SNAILXR_MIC_DESCRIPTION,
                    snail_audio::SNAILXR_MIC_SOURCE_NAME,
                );
                Some(Arc::new(rt))
            }
            Err(err) => {
                eprintln!(
                    "warning: virtual audio drivers unavailable ({err}); continuing without audio"
                );
                None
            }
        }
    } else {
        println!("AUDIO virtual drivers disabled (--no-audio --no-mic)");
        None
    };
    // Start Standable after the virtual audio runtime is up so PipeWire/PulseAudio
    // already exposes a sink before `driver_standable.so` initializes miniaudio
    // (otherwise `pa_channel_map_init_extend` aborts with 0 channels).
    let standable_bridge = snail_server::standable::standable_enabled().then(|| {
        snail_server::standable::StandableBridge::start_gated_with_ui(
            Arc::clone(&pose_slot),
            Arc::clone(&body_gate),
            desktop_link.clone(),
            Some(Arc::clone(&dashboard_hub)),
        )
    });
    if let Some(bridge) = &standable_bridge {
        sink = sink.with_standable(bridge.input_handle());
    }
    let mut server = M7SyntheticServer::bind(srv_cfg)
        .map_err(|e| format_operator_error(&e))?
        .with_settings(session_settings)
        .with_body(Arc::clone(&body_control))
        .with_tracking(Arc::clone(&tracking_control))
        .with_events(events.clone())
        .with_dashboard(Arc::clone(&dashboard_hub));
    if let Some(link) = &desktop_link {
        server = server.with_desktop(Arc::clone(link));
    }
    let mut games = snail_server::games::GamesService::start()
        .map_err(|e| eprintln!("warning: VR game launcher unavailable: {e}"))
        .ok();
    if let Some(games) = &games {
        server = server.with_games(games.link());
    }
    let text_input_socket =
        PathBuf::from(&pose_socket).with_file_name(snail_local_ipc::TEXT_INPUT_SOCKET_NAME);
    match snail_local_ipc::TextInputIpcServer::bind(&text_input_socket) {
        Ok(text_input) => {
            server = server.with_text_input(text_input);
        }
        Err(err) => {
            eprintln!(
                "warning: in-VR text input IPC unavailable ({}): {err}",
                text_input_socket.display()
            );
        }
    }
    let pairing_status = pairing.as_ref().map(PairingGate::describe);
    if let Some(gate) = pairing {
        server = server.with_pairing(gate);
    }
    #[cfg(target_os = "linux")]
    if let Some(ref audio) = audio_runtime {
        server = server.with_audio(Arc::clone(audio));
        if let Some(link) = &streamers_link {
            audio.set_tap(Some(Arc::new(link.clips().clone())));
        }
    }
    if let Some(link) = &streamers_link {
        server = server.with_streamers(link.clone());
    }
    let host_telemetry = snail_server::host_telemetry::HostTelemetryService::start(
        slimevr_bridge.as_ref().map(|b| b.tracker_count()),
    );
    let notifications = snail_server::notifications::NotificationService::start();
    let osc_chatbox = snail_server::osc_chatbox::OscChatboxSender::default_vrchat()
        .ok()
        .map(Arc::new);
    server = server
        .with_host_telemetry(host_telemetry)
        .with_notifications(notifications);
    if let Some(osc) = osc_chatbox {
        server = server.with_osc_chatbox(osc);
    }
    // The OBS mirror thread listens only while the mirror setting is on.
    let _mirror_host =
        streamers_link
            .as_ref()
            .zip(options_mirror_socket)
            .and_then(|(link, path)| {
                snail_server::streamers::MirrorHost::start(link.clone(), path)
                    .map_err(|e| eprintln!("warning: OBS mirror unavailable: {e}"))
                    .ok()
            });
    let endpoints = server.endpoints();
    let beacon = match &beacon_options {
        Some(options) => {
            let mut config = BeaconConfig::lan(
                options.name.clone(),
                options.server_id,
                endpoints.control.port(),
                endpoints.realtime.port(),
            );
            config.bind.set_port(options.port);
            for target in &mut config.broadcast {
                target.set_port(options.port);
            }
            let service = BeaconService::start(config).map_err(|e| {
                format!(
                    "LAN beacon on UDP {}: {} (is another 'serve' running? see --discovery-port and --no-discovery)",
                    options.port,
                    format_bind_io_error(&e)
                )
            })?;
            server = server.with_session_indicator(service.busy_flag());
            Some(service)
        }
        None => None,
    };
    println!(
        "READY zero-copy PCVR server: control={} realtime={} pose_socket={} frame_socket={} render_node={} codec={} eye={}x{}@{}Hz bitrate_mbps={} abr={} min_send_lead_ms={} auto_drs={auto_drs} ({}..{}‰) resample={} (stdin: 'help' lists the commands)",
        endpoints.control,
        endpoints.realtime,
        pose_socket,
        frame_socket,
        render_node,
        codec_label(preferred_codec),
        eye_width,
        eye_height,
        refresh_hz,
        bitrate_bps / 1_000_000,
        settings.abr,
        min_send_lead_ms,
        settings.drs_min_mille(),
        settings.drs_max_mille(),
        settings.resample.as_str(),
    );
    if let Some(tuning) = server.socket_tuning() {
        let requested = snail_transport::SocketTuning::pcvr_server();
        println!(
            "PCVR UDP tuning: so_sndbuf={:?} so_rcvbuf={:?} tos_af41={}",
            tuning.send_buffer_bytes, tuning.receive_buffer_bytes, tuning.tos_applied
        );
        // Linux reports twice the granted size; less than requested means
        // net.core.wmem_max clamped it and keyframe bursts may still block.
        if tuning
            .send_buffer_bytes
            .zip(requested.send_buffer_bytes)
            .is_some_and(|(effective, wanted)| effective < wanted)
        {
            eprintln!(
                "warning: SO_SNDBUF clamped by the kernel; for loss-free keyframe bursts run: sudo sysctl -w net.core.wmem_max=8388608"
            );
            events.emit(snail_server::Event::Warning {
                code: "sndbuf_clamped",
                text: "UDP send buffer clamped by the kernel; run: sudo sysctl -w net.core.wmem_max=8388608"
                    .to_owned(),
            });
        }
    }
    match (&beacon_options, &beacon) {
        (Some(options), Some(service)) => {
            println!(
                "ANNOUNCING name=\"{}\" id={} discovery=udp/{} (the headset finds this PC by itself)",
                options.name,
                format_server_id(&options.server_id),
                service.local_addr().port()
            );
            if let Some(ip) = lan_ipv4() {
                println!("The headset menu lists this PC (Manual IP: {ip})");
            }
        }
        _ => warn_if_unspecified_bind(endpoints.control, endpoints.realtime),
    }
    if let Some(status) = pairing_status {
        println!("{status}");
    }
    if let Some(config) = settings.body_config() {
        println!(
            "BODY {} estimated trackers on (calibrate: stand straight and hold both triggers + grips {:.0} s, or 'body calibrate')",
            config.trackers.count(),
            snail_server::GESTURE_HOLD_S
        );
    }
    if let Some(config) = settings.meta_body_config() {
        println!(
            "BODY {} Meta trackers on (the headset needs the body tracking permission)",
            config.trackers.count()
        );
    }
    if let Some(socket) = &capture_socket {
        println!(
            "DESKTOP shown while no VR app runs (v0.7 headsets), captured by snail-capture on {}",
            socket.display()
        );
    }
    std::io::stdout().flush().map_err(|e| e.to_string())?;
    events.emit(snail_server::Event::Ready {
        control: endpoints.control.to_string(),
        realtime: endpoints.realtime.to_string(),
        discovery: beacon.as_ref().map(|service| service.local_addr().port()),
        name: beacon_options.as_ref().map(|options| options.name.clone()),
        ip: lan_ipv4().map(|ip| ip.to_string()),
    });

    let (cmd_tx, cmd_rx) = mpsc::sync_channel::<snail_server::control::ControlRequest>(8);
    let _control_guard = options_control_socket.as_ref().and_then(|path| {
        match snail_server::control::spawn_control_socket(path.clone(), cmd_tx.clone()) {
            Ok(guard) => {
                println!(
                    "CONTROL socket {} ('snail-server ctl <command>')",
                    path.display()
                );
                Some(guard)
            }
            Err(error) => {
                eprintln!("warning: control socket {}: {error}", path.display());
                events.emit(snail_server::Event::Warning {
                    code: "control_socket",
                    text: format!("control socket {}: {error}", path.display()),
                });
                None
            }
        }
    });
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines().map_while(Result::ok) {
            match parse_command(&line) {
                Ok(Some(command)) => {
                    // Blocks while the main loop catches up; ends with it.
                    if cmd_tx
                        .send(snail_server::control::ControlRequest::local(command))
                        .is_err()
                    {
                        break;
                    }
                }
                Ok(None) => {}
                Err(error) => eprintln!("{error}"),
            }
        }
    });

    let srv_mailbox = mailbox.clone();
    let srv_controller = Arc::clone(&controller);
    let srv_latency = Some(frame_host.shared_latency());
    let srv_link_fb = Some(frame_host.shared_link_feedback());
    let server_handle = std::thread::spawn(move || {
        server
            .run_with_dynamic_pcvr_observed(
                &mut sink,
                srv_mailbox,
                srv_controller,
                srv_latency,
                srv_link_fb,
            )
            .map_err(|e| format_operator_error(&e))
    });

    let mut abr = AbrController::for_initial_bitrate(bitrate_bps, settings.abr);
    let save_path = config_path.clone().or_else(default_server_conf_path);
    if let Some(desktop) = &desktop_link {
        desktop.set_video_settings(snail_server::DesktopVideoSettings {
            target_height: snail_server::control::desktop_resolution_height(
                settings.desktop_resolution,
            ),
            bitrate_kbps: settings.desktop_bitrate_kbps,
        });
    }
    let mut applier = ControlApplier::new(settings);
    let mut real_fbt = snail_server::body_source::RealFbtDetector::default();
    let mut saved_tracking = snail_server::control::tracking_values(applier.settings());
    let mut tracking_dirty_since: Option<Instant> = None;
    let mut dirty_server_keys: Vec<SettingKey> = Vec::new();
    let mut server_dirty_since: Option<Instant> = None;
    let record_server_changes = |before: &snail_server::control::ServerSettings,
                                 after: &snail_server::control::ServerSettings,
                                 dirty: &mut Vec<SettingKey>,
                                 since: &mut Option<Instant>,
                                 at: Instant| {
        for key in SettingKey::ALL {
            if key.session_only() || snail_server::control::TRACKING_KEYS.contains(&key) {
                continue;
            }
            if after.value(key) != before.value(key) && !dirty.contains(&key) {
                dirty.push(key);
                since.get_or_insert(at);
            }
        }
    };
    let abr_link_fb = frame_host.shared_link_feedback();
    let mut next_telemetry_log = Instant::now() + Duration::from_secs(2);
    let mut frame_rates = FrameRates::default();
    let mut next_rate_sample = Instant::now();
    #[cfg(target_os = "linux")]
    snail_audio::install_shutdown_signal_handlers();
    let mut signal_stop_issued = false;
    // Monitors the capture helper offers; the first poll reports even an empty list.
    let mut desktop_revision = u64::MAX;
    while !server_handle.is_finished() {
        if let Some(link) = &desktop_link {
            if let Some(listing) = link.listing_since(desktop_revision) {
                desktop_revision = listing.revision;
                let name_of = |id: u32| {
                    listing
                        .sources
                        .iter()
                        .find(|source| source.id == id)
                        .map(|source| snail_server::printable_name(&source.name))
                };
                events.emit(snail_server::Event::Desktop {
                    active: listing.active.is_some(),
                    output: listing.active.and_then(name_of),
                    outputs: listing
                        .sources
                        .iter()
                        .map(|source| snail_server::printable_name(&source.name))
                        .collect(),
                    capture_method: link.capture_method().as_str(),
                });
            }
        }
        #[cfg(target_os = "linux")]
        if !signal_stop_issued && snail_audio::shutdown_signaled() {
            signal_stop_issued = true;
            println!("SIGNAL received (SIGINT/SIGTERM); stopping server and restoring audio...");
            events.emit(snail_server::Event::Stopping { reason: "signal" });
            mailbox.stop();
        }
        if Instant::now() >= next_rate_sample {
            let now = Instant::now();
            next_rate_sample = now + snail_server::frame_rates::SAMPLE_EVERY;
            let rep = frame_host.report();
            frame_rates.observe(
                now,
                rep.encoded_frames.saturating_sub(rep.desktop_frames),
                mailbox.ssw_telemetry().map(|t| t.synth_frames),
            );
            frame_rates.observe_bytes(now, rep.encoded_bytes);
            // Below 20 fps (desktop, loading, sleep) an interval says nothing
            // about the network.
            let game_fps = frame_rates.game_fps();
            if let Some(reassembly) = rep
                .e2e_latency
                .quest_reassembly
                .filter(|_| game_fps >= 20.0)
            {
                let arrival = Arrival {
                    reassembly,
                    frame_interval_ns: (1e9 / game_fps) as u64,
                    sent_bps: (frame_rates.effective_bitrate_mbps() * 1e6) as u32,
                };
                if let AbrDecision::Full {
                    from_bps,
                    to_bps,
                    occupancy_pct,
                } = abr.observe_arrival(arrival, now)
                {
                    match frame_host.set_bitrate_bps(to_bps) {
                        Ok(applied) => println!(
                            "ABR step-down: {:.1}Mbps -> {:.1}Mbps (network full: frames take {occupancy_pct}% of their interval)",
                            f64::from(from_bps) / 1_000_000.0,
                            f64::from(applied) / 1_000_000.0,
                        ),
                        Err(err) => eprintln!("ABR step-down failed: {err}"),
                    }
                }
            }
        }
        if let Some(games) = &mut games {
            games.set_client(frame_host.active_client_pid());
        }
        while let Ok(request) = cmd_rx.try_recv() {
            let command = request.command.clone();
            // Answered by the launcher's thread: it reads files and runs Steam.
            if let ControlCommand::Games | ControlCommand::LaunchGame(_) = command {
                let reply: snail_server::games::Reply = Box::new(move |outcome| {
                    match &outcome {
                        Ok(line) => println!("{line}"),
                        Err(error) => eprintln!("games: {error}"),
                    }
                    request.respond(outcome);
                });
                match (&games, command) {
                    (Some(games), ControlCommand::LaunchGame(app_id)) => {
                        games.launch(app_id, reply);
                    }
                    (Some(games), _) => games.list(reply),
                    (None, _) => reply(Err("the game launcher is not available".to_owned())),
                }
                continue;
            }
            let outcome: Result<String, String> = match command {
                ControlCommand::Set(changes) => {
                    let mut stream = ZeroCopyStream {
                        frame_host: &frame_host,
                        abr: &mut abr,
                        mailbox: &mailbox,
                        desktop: desktop_link.as_deref(),
                        body: &body_control,
                        body_gate: &body_gate,
                        pose_slot: &pose_slot,
                        #[cfg(target_os = "linux")]
                        audio: audio_runtime.as_deref(),
                        streamers: streamers_link.as_ref(),
                        controller_safeguards: &controller_safeguards,
                        hand_tracking: &hand_tracking,
                    };
                    let before_settings = *applier.settings();
                    let report = applier.apply(&changes, &mut stream);
                    record_server_changes(
                        &before_settings,
                        applier.settings(),
                        &mut dirty_server_keys,
                        &mut server_dirty_since,
                        Instant::now(),
                    );
                    let mut first_err: Option<String> = None;
                    for message in &report.messages {
                        if message.starts_with("SET") {
                            println!("{message}");
                        } else {
                            eprintln!("{message}");
                            if first_err.is_none() {
                                first_err = Some(message.clone());
                            }
                        }
                    }
                    match first_err {
                        Some(err) => Err(err),
                        None => Ok(String::new()),
                    }
                }
                ControlCommand::Settings => {
                    let table = applier.settings_table();
                    print!("{table}");
                    Ok(String::new())
                }
                ControlCommand::SettingsJson => {
                    Ok(settings_json(applier.settings(), applier.revision()))
                }
                ControlCommand::Save => match &save_path {
                    Some(path) => match save_server_conf(path, applier.settings()).and_then(|()| {
                        let tracking = snail_server::control::tracking_conf_path(path);
                        snail_server::control::save_tracking_conf(&tracking, applier.settings())
                    }) {
                        Ok(()) if config_path.is_some() => {
                            dirty_server_keys.clear();
                            server_dirty_since = None;
                            saved_tracking =
                                snail_server::control::tracking_values(applier.settings());
                            tracking_dirty_since = None;
                            println!("SAVED {}", path.display());
                            Ok(path.display().to_string())
                        }
                        Ok(()) => {
                            dirty_server_keys.clear();
                            server_dirty_since = None;
                            saved_tracking =
                                snail_server::control::tracking_values(applier.settings());
                            tracking_dirty_since = None;
                            println!(
                                "SAVED {} (start with --config {} to use it)",
                                path.display(),
                                path.display()
                            );
                            Ok(path.display().to_string())
                        }
                        Err(error) => {
                            let msg = format!("save failed ({}): {error}", path.display());
                            eprintln!("{msg}");
                            Err(msg)
                        }
                    },
                    None => {
                        let msg = "HOME is not set; start with --config <path>".to_owned();
                        eprintln!("save: {msg}");
                        Err(msg)
                    }
                },
                ControlCommand::Help => {
                    println!("{COMMAND_HELP}");
                    Ok(String::new())
                }
                ControlCommand::Games | ControlCommand::LaunchGame(_) => {
                    unreachable!("handed to the game launcher above")
                }
                ControlCommand::ClipSave => match &streamers_link {
                    Some(link) => match link.clips().request_save(0) {
                        snail_protocol::ClipResult::Accepted => {
                            println!(
                                "CLIP saving the last {} s…",
                                link.settings().clip_window_s()
                            );
                            Ok(String::new())
                        }
                        snail_protocol::ClipResult::Disabled => {
                            let msg = "clips are off ('clips on' to start recording)".to_owned();
                            eprintln!("clip: {msg}");
                            Err(msg)
                        }
                        snail_protocol::ClipResult::Empty => {
                            let msg = "nothing recorded yet (no game frames)".to_owned();
                            eprintln!("clip: {msg}");
                            Err(msg)
                        }
                        snail_protocol::ClipResult::Busy => {
                            let msg = "two clips are already being written".to_owned();
                            eprintln!("clip: {msg}");
                            Err(msg)
                        }
                        other => {
                            let msg = format!("{other:?}");
                            eprintln!("clip: {msg}");
                            Err(msg)
                        }
                    },
                    None => {
                        let msg = "clips are unavailable in this server".to_owned();
                        eprintln!("clip: {msg}");
                        Err(msg)
                    }
                },
                ControlCommand::Body(BodyAction::Status) => {
                    let line = body_control.status().line();
                    println!("{line}");
                    Ok(line)
                }
                ControlCommand::Body(action) => {
                    if body_control.status().meta.is_some() {
                        let msg =
                            "BODY meta: the headset calibrates this body on its own".to_owned();
                        eprintln!("{msg}");
                        Err(msg)
                    } else if !body_control.is_on() {
                        let msg = "BODY is off (fbt 3|6|8 turns it on)".to_owned();
                        eprintln!("{msg}");
                        Err(msg)
                    } else if !body_control.push_action(action) {
                        let msg = "BODY busy: too many pending actions".to_owned();
                        eprintln!("{msg}");
                        Err(msg)
                    } else {
                        Ok(String::new())
                    }
                }
                ControlCommand::BodyRecord(BodyRecordAction::Start(path)) => {
                    match body_control.start_recording(&path) {
                        Ok(()) => {
                            println!(
                                "BODY recording to {} ('body record stop' to finish)",
                                path.display()
                            );
                            Ok(path.display().to_string())
                        }
                        Err(error) => {
                            let msg = format!("body record: {}: {error}", path.display());
                            eprintln!("{msg}");
                            Err(msg)
                        }
                    }
                }
                ControlCommand::BodyRecord(BodyRecordAction::Stop) => {
                    if body_control.stop_recording() {
                        Ok(String::new())
                    } else {
                        let msg = "body record: not recording".to_owned();
                        eprintln!("{msg}");
                        Err(msg)
                    }
                }
                ControlCommand::SswRecord(action) => match frame_host.ssw_record(action) {
                    Ok(line) => {
                        println!("{line}");
                        Ok(line)
                    }
                    Err(error) => {
                        eprintln!("ssw-record: {error}");
                        Err(error)
                    }
                },
                ControlCommand::HsaaRecord(action) => match frame_host.hsaa_record(action) {
                    Ok(line) => {
                        println!("{line}");
                        Ok(line)
                    }
                    Err(error) => {
                        eprintln!("hsaa-record: {error}");
                        Err(error)
                    }
                },
                ControlCommand::FrameBudget(change) => {
                    match change.map_or(Ok(()), |on| frame_host.set_frame_budget(on)) {
                        Ok(()) => {
                            let line = match change {
                                Some(on) => format!("BUDGET {}", if on { "on" } else { "off" }),
                                None => frame_host.report().video.summary(),
                            };
                            println!("{line}");
                            Ok(line)
                        }
                        Err(error) => {
                            eprintln!("budget: {error}");
                            Err(error)
                        }
                    }
                }
                ControlCommand::SswDepth(on) => {
                    mailbox.set_ssw_depth(on);
                    let line = format!("SSW-DEPTH {}", if on { "on" } else { "off" });
                    println!("{line}");
                    Ok(line)
                }
                ControlCommand::SswHands(on) => {
                    mailbox.set_ssw_hands(on);
                    let line = format!("SSW-HANDS {}", if on { "on" } else { "off" });
                    println!("{line}");
                    Ok(line)
                }
                ControlCommand::LateFrames(on) => {
                    mailbox.set_late_frames(on);
                    let line = format!("LATE-FRAMES {}", if on { "on" } else { "off" });
                    println!("{line}");
                    Ok(line)
                }
                ControlCommand::FineChroma(on) => match frame_host.set_fine_chroma(on) {
                    Ok(()) => {
                        let line = format!("CHROMA {}", if on { "fine" } else { "off" });
                        println!("{line}");
                        Ok(line)
                    }
                    Err(error) => {
                        eprintln!("chroma: {error}");
                        Err(error)
                    }
                },
                ControlCommand::Jitter(action) => match frame_host.jitter(action) {
                    Ok(line) => {
                        println!("{line}");
                        Ok(line)
                    }
                    Err(error) => {
                        eprintln!("jitter: {error}");
                        Err(error)
                    }
                },
                ControlCommand::Quit => {
                    println!("QUIT ending the session and stopping the server");
                    events.emit(snail_server::Event::Stopping { reason: "quit" });
                    mailbox.stop();
                    Ok(String::new())
                }
                ControlCommand::StatusJson => {
                    let active = controller.active_config();
                    let rep = frame_host.report();
                    let stages = rep.e2e_latency.stage_latencies_ms();
                    let dropped_frames = rep
                        .dropped_admission_late
                        .saturating_add(rep.stale_eye_pairs_dropped)
                        .saturating_add(rep.link_feedback.map_or(0, |fb| fb.dropped_frames))
                        .saturating_add(rep.e2e_latency.presentation_late_drops.unwrap_or(0));
                    Ok(events.status_line(&snail_server::StreamStatus {
                        codec: codec_label(active.codec).to_owned(),
                        color_bits: color_bits(active.color_depth),
                        eye_width: active.eye_width,
                        eye_height: active.eye_height,
                        fps: active.fps_num(),
                        bitrate_mbps: f64::from(active.bitrate_bps) / 1_000_000.0,
                        effective_bitrate_mbps: frame_rates.effective_bitrate_mbps(),
                        abr: abr.is_enabled(),
                        settings_revision: u64::from(applier.revision()),
                        game: frame_host.has_active_client(),
                        game_fps: frame_rates.game_fps(),
                        ssw_fps: frame_rates.synth_fps(Instant::now()),
                        ssw_mode: mailbox.ssw_mode().name(),
                        ssw_active: mailbox.ssw_active(),
                        render_ms: stages.render_ms,
                        encode_ms: stages.encode_ms,
                        network_rtt_ms: stages.network_rtt_ms,
                        decode_ms: stages.decode_ms,
                        total_ms: stages.total_ms,
                        dropped_frames,
                        battery_pct: rep.e2e_latency.headset_battery_percent,
                        battery_charging: rep.e2e_latency.headset_battery_charging,
                        capture_method: desktop_link
                            .as_deref()
                            .map_or("none", |link| link.capture_method().as_str()),
                    }))
                }
                ControlCommand::Status => {
                    let rep = frame_host.report();
                    let active = controller.active_config();
                    println!(
                        "STREAM codec={} eye={}x{}@{}Hz bitrate={:.1}Mbps abr={} settings_rev={}",
                        codec_label(active.codec),
                        active.eye_width,
                        active.eye_height,
                        active.fps_num(),
                        f64::from(active.bitrate_bps) / 1_000_000.0,
                        abr.is_enabled(),
                        applier.revision(),
                    );
                    println!("STAGES {}", rep.e2e_latency.format_stage_summary());
                    println!("STATUS {rep:#?}");
                    println!("{}", ssw_status_line(&mailbox, &rep.ssw));
                    Ok(String::new())
                }
            };
            request.respond(outcome);
        }
        // Physical trackers appeared: switch to SlimeVR (setting 39). Never
        // turns the estimator on (tracking plan §1).
        let physical = slimevr_trackers
            .as_ref()
            .map_or(0, |count| count.load(Ordering::Relaxed));
        let now = Instant::now();
        let current = *applier.settings();
        if let Some(next) =
            real_fbt.tick(now, current.body_auto_real, physical, current.body_source)
        {
            println!("TRACKING {physical} physical trackers detected: switching to SlimeVR");
            let mut stream = ZeroCopyStream {
                frame_host: &frame_host,
                abr: &mut abr,
                mailbox: &mailbox,
                desktop: desktop_link.as_deref(),
                body: &body_control,
                body_gate: &body_gate,
                pose_slot: &pose_slot,
                #[cfg(target_os = "linux")]
                audio: audio_runtime.as_deref(),
                streamers: streamers_link.as_ref(),
                controller_safeguards: &controller_safeguards,
                hand_tracking: &hand_tracking,
            };
            let change = SettingChange {
                key: SettingKey::BodySource,
                value: SettingValue::Choice(next.index()),
            };
            for message in applier.apply(&[change], &mut stream).messages {
                println!("{message}");
            }
        }
        // A floor measured with a controller belongs to the settings.
        if let Some(floor) = body_control.take_measured_floor() {
            let mut stream = ZeroCopyStream {
                frame_host: &frame_host,
                abr: &mut abr,
                mailbox: &mailbox,
                desktop: desktop_link.as_deref(),
                body: &body_control,
                body_gate: &body_gate,
                pose_slot: &pose_slot,
                #[cfg(target_os = "linux")]
                audio: audio_runtime.as_deref(),
                streamers: streamers_link.as_ref(),
                controller_safeguards: &controller_safeguards,
                hand_tracking: &hand_tracking,
            };
            let change = SettingChange {
                key: if floor.seated {
                    SettingKey::BodyFloorSeated
                } else {
                    SettingKey::BodyFloorStanding
                },
                value: SettingValue::U32(snail_server::control::floor_to_wire(floor.mm)),
            };
            for message in applier.apply(&[change], &mut stream).messages {
                println!("{message}");
            }
        }
        // The «Tracking» bubble: shared state and the headset's requests.
        body_gate.flush_pending(&pose_slot);
        let slime = slime_control
            .as_ref()
            .map(|c| c.snapshot())
            .unwrap_or_default();
        tracking_control.update_state(|state| {
            use snail_protocol::SlimeLink;
            state.source = applier.settings().body_source;
            let driver = slimevr_bridge.as_ref().map(|bridge| bridge.is_connected());
            state.link = match (driver, slime.connected) {
                (_, true) => SlimeLink::Connected,
                (Some(true), false) => SlimeLink::DriverOnly,
                (Some(false), false) => SlimeLink::NoServer,
                (None, false) if slime_control.is_some() => SlimeLink::NoServer,
                (None, false) => SlimeLink::Disabled,
            };
            state.paused = slime.paused;
            state.resetting = slime.resetting;
            if state.source == snail_server::body_source::BodySource::Meta {
                let meta = body_control.status().meta.unwrap_or_default();
                state.set_trackers(&meta.entries());
            } else {
                state.set_trackers(&slime.trackers);
            }
        });
        for (sequence, request) in tracking_control.take_requests() {
            use snail_protocol::{ProportionSource, TrackingRequest};
            let estimated = match request {
                TrackingRequest::ProportionsGet(source)
                | TrackingRequest::ProportionsReset(source)
                | TrackingRequest::ProportionSet { source, .. } => {
                    source == ProportionSource::Estimated
                }
                _ => false,
            };
            if estimated {
                let mut stream = ZeroCopyStream {
                    frame_host: &frame_host,
                    abr: &mut abr,
                    mailbox: &mailbox,
                    desktop: desktop_link.as_deref(),
                    body: &body_control,
                    body_gate: &body_gate,
                    pose_slot: &pose_slot,
                    #[cfg(target_os = "linux")]
                    audio: audio_runtime.as_deref(),
                    streamers: streamers_link.as_ref(),
                    controller_safeguards: &controller_safeguards,
                    hand_tracking: &hand_tracking,
                };
                let answer = serve_estimated_proportions(
                    &mut applier,
                    &mut stream,
                    &body_control,
                    sequence,
                    request,
                );
                tracking_control.answer(answer);
            } else {
                serve_tracking_request(
                    &tracking_control,
                    slime_control.as_ref(),
                    sequence,
                    request,
                );
            }
        }
        if let Some(slime) = &slime_control {
            for answer in slime.take_answers() {
                use snail_server::slimevr_control::SlimeAnswer;
                use snail_server::tracking::TrackingAnswer;
                tracking_control.answer(match answer {
                    SlimeAnswer::Status { request, result } => TrackingAnswer::Status {
                        sequence: request,
                        result,
                    },
                    SlimeAnswer::Proportions(p) => TrackingAnswer::Proportions(p),
                });
            }
        }
        // Tracking settings save themselves once they settle (no --fbt needed).
        let values = snail_server::control::tracking_values(applier.settings());
        if values != saved_tracking {
            let since = *tracking_dirty_since.get_or_insert(now);
            if now.saturating_duration_since(since) >= TRACKING_AUTOSAVE_DELAY {
                tracking_dirty_since = None;
                saved_tracking = values;
                if let Some(path) = &tracking_path {
                    match snail_server::control::save_tracking_conf(path, applier.settings()) {
                        Ok(()) => println!("TRACKING saved {}", path.display()),
                        Err(error) => {
                            eprintln!("tracking save failed ({}): {error}", path.display())
                        }
                    }
                }
            }
        } else {
            tracking_dirty_since = None;
        }
        // Headset requests, and a fresh snapshot after any change above.
        let mut stream = ZeroCopyStream {
            frame_host: &frame_host,
            abr: &mut abr,
            mailbox: &mailbox,
            desktop: desktop_link.as_deref(),
            body: &body_control,
            body_gate: &body_gate,
            pose_slot: &pose_slot,
            #[cfg(target_os = "linux")]
            audio: audio_runtime.as_deref(),
            streamers: streamers_link.as_ref(),
            controller_safeguards: &controller_safeguards,
            hand_tracking: &hand_tracking,
        };
        let before_settings = *applier.settings();
        for message in settings_host.serve(&mut applier, &mut stream) {
            if message.contains("REJECTED") || message.contains("failed") {
                eprintln!("{message}");
            } else {
                println!("{message}");
            }
        }
        record_server_changes(
            &before_settings,
            applier.settings(),
            &mut dirty_server_keys,
            &mut server_dirty_since,
            now,
        );
        if let Some(since) = server_dirty_since {
            if now.saturating_duration_since(since) >= SETTINGS_AUTOSAVE_DELAY
                && !dirty_server_keys.is_empty()
            {
                let keys = std::mem::take(&mut dirty_server_keys);
                server_dirty_since = None;
                if let Some(path) = &config_path {
                    let changes: Vec<SettingChange> = keys
                        .into_iter()
                        .map(|key| SettingChange::new(key, applier.settings().value(key)))
                        .collect();
                    match save_settings(path, &changes) {
                        Ok(()) => println!("SETTINGS saved {}", path.display()),
                        Err(error) => {
                            eprintln!("settings save failed ({}): {error}", path.display())
                        }
                    }
                }
            }
        }
        let latest_fb = abr_link_fb.try_lock().ok().and_then(|g| *g);
        if let Some((fb, fast_nack)) = latest_fb {
            abr.set_fast_nack(fast_nack);
            match abr.observe(fb, Instant::now()) {
                AbrDecision::Hold | AbrDecision::Full { .. } => {}
                AbrDecision::StepDown {
                    from_bps,
                    to_bps,
                    window_loss_ppm,
                    dropped_delta,
                } => match frame_host.set_bitrate_bps(to_bps) {
                    Ok(applied) => println!(
                        "ABR step-down: {:.1}Mbps -> {:.1}Mbps (window_loss={}ppm drop_delta={})",
                        f64::from(from_bps) / 1_000_000.0,
                        f64::from(applied) / 1_000_000.0,
                        window_loss_ppm,
                        dropped_delta,
                    ),
                    Err(err) => eprintln!("ABR step-down failed: {err}"),
                },
                AbrDecision::StepUp {
                    from_bps,
                    to_bps,
                    window_loss_ppm,
                } => match frame_host.set_bitrate_bps(to_bps) {
                    Ok(applied) => println!(
                        "ABR step-up: {:.1}Mbps -> {:.1}Mbps (window_loss={}ppm)",
                        f64::from(from_bps) / 1_000_000.0,
                        f64::from(applied) / 1_000_000.0,
                        window_loss_ppm,
                    ),
                    Err(err) => eprintln!("ABR step-up failed: {err}"),
                },
            }
        }
        if Instant::now() >= next_telemetry_log {
            next_telemetry_log = Instant::now() + Duration::from_secs(2);
            let rep = frame_host.report();
            let active = controller.active_config();
            if rep.encoded_frames > 0 || rep.link_feedback.is_some() {
                let fb_str = rep.link_feedback.map_or_else(
                    || "link=None".to_owned(),
                    |fb| {
                        format!(
                            "link=(rx={}/{} loss={}ppm drop={} gap={})",
                            fb.received_packets,
                            fb.expected_packets,
                            fb.packet_shortfall_ppm(),
                            fb.dropped_frames,
                            fb.maximum_sequence_gap
                        )
                    },
                );
                println!(
                    "TELEM codec={} bps={:.1}M enc={} pub={} late_sent={} late_drop={} stale={} pose_fb={} {} {} phase_sync={} tail={:.1}ms real={:.1}M {} {}",
                    codec_label(active.codec),
                    f64::from(active.bitrate_bps) / 1_000_000.0,
                    rep.encoded_frames,
                    rep.published_frames,
                    rep.published_late,
                    rep.dropped_admission_late,
                    rep.stale_eye_pairs_dropped,
                    rep.pose_history_fallbacks,
                    fb_str,
                    rep.e2e_latency.format_stage_summary(),
                    if mailbox.phase_sync() { "on" } else { "off" },
                    rep.e2e_latency.pipeline_tail_ns() as f64 / 1e6,
                    frame_rates.effective_bitrate_mbps(),
                    rep.video.summary(),
                    mailbox.link_health().summary(),
                );
                if mailbox.ssw_active() {
                    println!("{}", ssw_status_line(&mailbox, &rep.ssw));
                }
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }

    // Flush any debounced settings/tracking edits before shutting down.
    if !dirty_server_keys.is_empty() {
        if let Some(path) = &config_path {
            let changes: Vec<SettingChange> = dirty_server_keys
                .drain(..)
                .map(|key| SettingChange::new(key, applier.settings().value(key)))
                .collect();
            match save_settings(path, &changes) {
                Ok(()) => println!("SETTINGS saved {}", path.display()),
                Err(error) => eprintln!("settings save failed ({}): {error}", path.display()),
            }
        }
    }
    if snail_server::control::tracking_values(applier.settings()) != saved_tracking {
        if let Some(path) = &tracking_path {
            match snail_server::control::save_tracking_conf(path, applier.settings()) {
                Ok(()) => println!("TRACKING saved {}", path.display()),
                Err(error) => eprintln!("tracking save failed ({}): {error}", path.display()),
            }
        }
    }

    let server_report = server_handle
        .join()
        .map_err(|_| "server thread panicked".to_string())??;
    #[cfg(target_os = "linux")]
    if let Some(audio) = &audio_runtime {
        audio.set_tap(None);
        if frame_host.has_active_client() {
            audio.set_preserve_devices_on_drop(true);
        }
    }
    if let Some(link) = &streamers_link {
        // Let clips being written finish.
        link.clips().shutdown();
    }
    let host_report = frame_host.shutdown().map_err(|e| e.to_string())?;
    if let Some(bridge) = slimevr_bridge {
        bridge.shutdown();
    }
    if let Some(slime) = slime_control {
        slime.shutdown();
    }
    let pose_report = pose_service.shutdown().map_err(|e| e.to_string())?;
    if let Some(beacon) = beacon {
        println!("SnailXR LAN beacon report: {:?}", beacon.shutdown());
    }
    println!("SnailXR zero-copy PCVR report: server={server_report:#?} frame_host={host_report:#?} pose_ipc={pose_report:?}");
    println!(
        "SnailXR PCVR stages (p50/p95/max): {}",
        host_report.e2e_latency.format_stage_summary()
    );
    println!(
        "SnailXR PCVR capture_encode latency: {:?} drs={:?} sampling={:?}",
        host_report.e2e_latency.capture_encode, host_report.drs, host_report.sampling
    );
    Ok(())
}

fn run_audio_check(
    arguments: &mut impl Iterator<Item = String>,
    executable: &str,
) -> Result<(), String> {
    if arguments.next().is_some() {
        return Err(usage(executable));
    }
    #[cfg(target_os = "linux")]
    {
        let report = snail_audio::LinuxAudioRuntime::run_self_check()?;
        println!(
            "SnailXR audio-check OK:\n  sink:   {} ({})\n  source: {} ({})\n  audio loopback (440 Hz): peak={:.2} dBFS rms={:.2} dBFS\n  mic   loopback (440 Hz): peak={:.2} dBFS rms={:.2} dBFS\n  restored default sink:   {:?}\n  restored default source: {:?}",
            snail_audio::SNAILXR_AUDIO_DESCRIPTION,
            report.audio_sink,
            snail_audio::SNAILXR_MIC_DESCRIPTION,
            report.mic_source,
            report.audio_loopback_peak_dbfs,
            report.audio_loopback_rms_dbfs,
            report.mic_loopback_peak_dbfs,
            report.mic_loopback_rms_dbfs,
            report.restored_default_sink,
            report.restored_default_source,
        );
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err("audio-check is only supported on Linux".to_string())
    }
}

fn run_sampling_tool(
    arguments: &mut impl Iterator<Item = String>,
    executable: &str,
) -> Result<(), String> {
    let base_width = arguments
        .next()
        .map_or(Ok(1_280_u32), |v| v.parse::<u32>())
        .map_err(|e| format!("invalid width: {e}"))?;
    let base_height = arguments
        .next()
        .map_or(Ok(720_u32), |v| v.parse::<u32>())
        .map_err(|e| format!("invalid height: {e}"))?;
    let scale_mille = arguments
        .next()
        .map_or(Ok(700_u16), |v| v.parse::<u16>())
        .map_err(|e| format!("invalid scale-mille: {e}"))?;
    let quality = arguments
        .next()
        .map_or(Ok(ResampleQuality::Lanczos2Cas), |q| {
            parse_resample_quality(&q, executable)
        })?;
    let frames = arguments
        .next()
        .map_or(Ok(10_u32), |v| v.parse::<u32>())
        .map_err(|e| format!("invalid frame count: {e}"))?;
    if frames == 0 || arguments.next().is_some() {
        return Err(usage(executable));
    }

    let scale = RenderScaleMille::new(scale_mille).map_err(|e| e.to_string())?;
    let rec = SamplingRecommendation::from_scale(scale);
    let (src_w, src_h) = scale.apply_to_dimensions(base_width, base_height, 8);

    let src_cfg = I420Geometry::new(src_w, src_h)
        .map_err(|e| format!("invalid source sampling geometry: {e}"))?;
    let dst_cfg = I420Geometry::new(base_width, base_height)
        .map_err(|e| format!("invalid destination sampling geometry: {e}"))?;

    let mut yuv = vec![128_u8; src_cfg.i420_bytes()];
    for row in 0..src_h as usize {
        for col in 0..src_w as usize {
            let checker = ((row / 12) ^ (col / 12)) & 1;
            yuv[row * src_w as usize + col] = if checker == 0 { 42 } else { 210 };
        }
    }
    let src_frame =
        I420Frame::new(src_w, src_h, yuv, None).map_err(|e| format!("invalid test frame: {e}"))?;

    let mut baseline_resampler = I420Resampler::new();
    let baseline = baseline_resampler
        .resample_and_sharpen(&src_frame, dst_cfg, ResampleQuality::Bilinear, 0)
        .map_err(|e| format!("baseline resample failed: {e}"))?;

    let mut resampler = I420Resampler::new();
    let started = Instant::now();
    let mut last_out = None;
    for _ in 0..frames {
        last_out = Some(
            resampler
                .resample_and_sharpen(&src_frame, dst_cfg, quality, rec.sharpness_mille)
                .map_err(|e| format!("sampling failed: {e}"))?,
        );
    }
    let elapsed_ms = started.elapsed().as_secs_f64() * 1_000.0;
    let per_frame_ms = elapsed_ms / f64::from(frames);
    let out_frame = last_out.expect("frames > 0 produces output");

    println!(
        "SnailXR sampling-tool: base={}x{} scale={}‰ src={}x{} filter={} quality={} sharpness={}‰ mip_lod_bias={}mLoD",
        base_width,
        base_height,
        scale.get(),
        src_w,
        src_h,
        rec.filter.as_str(),
        quality.as_str(),
        rec.sharpness_mille,
        rec.mip_lod_bias_mille,
    );
    println!(
        "  edge_contrast: bilinear={}  {}+CAS={}  avg_cpu_ms={:.2} ms/frame ({} frames)",
        luma_edge_contrast_score(&baseline),
        quality.as_str(),
        luma_edge_contrast_score(&out_frame),
        per_frame_ms,
        frames,
    );

    let drs_cfg = AutoDrsConfig::for_refresh_rate_millihz(90_000).map_err(|e| e.to_string())?;
    let mut ctrl = AutoDrsController::new(drs_cfg).map_err(|e| e.to_string())?;
    let win = ctrl.config().window_frames;
    println!("  auto-drs-90hz preview (window={win} frames):");
    for (label, work_ns, windows) in [
        ("overload", 10_200_000_u64, 2_usize),
        ("cooldown", 10_200_000_u64, 3_usize),
        ("recovery", 5_000_000_u64, 4_usize),
    ] {
        for _ in 0..windows {
            let mut ev = None;
            for _ in 0..win {
                ev = ctrl.observe(DrsBudgetSample::new(work_ns, false));
            }
            if let Some(e) = ev {
                println!("    [{label:<8}] {e}");
            }
        }
    }
    Ok(())
}

/// Height the estimator works with: calibrated, else configured, else 1.70 m.
fn estimated_height_m(body: &BodyControl, settings: &snail_server::control::ServerSettings) -> f32 {
    let status = body.status().height_m;
    if status.is_finite() && status > 0.5 {
        status
    } else if settings.body_height_cm != 0 {
        f32::from(settings.body_height_cm) / 100.0
    } else {
        1.70
    }
}

/// A proportions request about the estimator: read, set one part (0 mm
/// clears it back to the height) or reset all.
fn serve_estimated_proportions(
    applier: &mut ControlApplier,
    stream: &mut ZeroCopyStream<'_>,
    body: &BodyControl,
    sequence: u32,
    request: snail_protocol::TrackingRequest,
) -> snail_server::tracking::TrackingAnswer {
    use snail_protocol::{TrackingRequest, TrackingResult};
    use snail_server::body_proportions::{estimated_wire, BodyProportionsMm};
    let height = estimated_height_m(body, applier.settings());
    let current = applier.settings().body_proportions;
    let wanted = match request {
        TrackingRequest::ProportionSet { part, mm, .. } => {
            let mut next = current;
            let value = u16::try_from(mm).ok().filter(|v| *v != 0);
            if next.set(part, value) && next.fits(height) {
                Some(next)
            } else {
                None
            }
        }
        TrackingRequest::ProportionsReset(_) => Some(BodyProportionsMm::default()),
        _ => Some(current),
    };
    let result = match wanted {
        Some(next) if next == current => TrackingResult::Done,
        Some(next) => match applier.set_body_proportions(next, stream) {
            Ok(()) => {
                println!("TRACKING body proportions: {}", next.format());
                TrackingResult::Done
            }
            Err(error) => {
                eprintln!("TRACKING body proportions refused: {error}");
                TrackingResult::Failed
            }
        },
        None => TrackingResult::Failed,
    };
    snail_server::tracking::TrackingAnswer::Proportions(estimated_wire(
        sequence,
        result,
        height,
        &applier.settings().body_proportions,
    ))
}

/// Runs one request of the headset's «Tracking» bubble.
fn serve_tracking_request(
    control: &snail_server::tracking::TrackingControl,
    slime: Option<&snail_server::slimevr_control::SlimeControl>,
    sequence: u32,
    request: snail_protocol::TrackingRequest,
) {
    use snail_protocol::{BodyProportions, ProportionSource, TrackingRequest, TrackingResult};
    use snail_server::slimevr_control::SlimeCommand;
    use snail_server::tracking::{request_source, TrackingAnswer};
    if let Some(slime) = slime {
        let command = match request {
            TrackingRequest::SlimeReset { kind, delay_s } => Some(SlimeCommand::Reset {
                request: sequence,
                kind,
                delay_s,
            }),
            TrackingRequest::SlimePause(on) => Some(SlimeCommand::Pause {
                request: sequence,
                on,
            }),
            TrackingRequest::ProportionsGet(ProportionSource::SlimeVr) => {
                Some(SlimeCommand::ProportionsGet { request: sequence })
            }
            TrackingRequest::ProportionSet {
                source: ProportionSource::SlimeVr,
                part,
                mm,
            } => Some(SlimeCommand::ProportionSet {
                request: sequence,
                part,
                mm,
            }),
            TrackingRequest::ProportionsReset(ProportionSource::SlimeVr) => {
                Some(SlimeCommand::ProportionsReset { request: sequence })
            }
            _ => None,
        };
        if let Some(command) = command {
            slime.send(command);
            return;
        }
    }
    let result = match request_source(&request) {
        // SlimeVR control switched off on this PC.
        Some(ProportionSource::SlimeVr) => TrackingResult::Unavailable,
        _ => TrackingResult::Unsupported,
    };
    let answer = match request {
        TrackingRequest::ProportionsGet(source)
        | TrackingRequest::ProportionsReset(source)
        | TrackingRequest::ProportionSet { source, .. } => TrackingAnswer::Proportions(
            BodyProportions::empty(snail_protocol::Sequence::new(sequence), result, source),
        ),
        _ => TrackingAnswer::Status { sequence, result },
    };
    control.answer(answer);
}

/// Quiet time before tracking settings changed from the headset are saved.
const TRACKING_AUTOSAVE_DELAY: Duration = Duration::from_secs(2);
/// Quiet time before server settings changed from the headset or panel are saved.
const SETTINGS_AUTOSAVE_DELAY: Duration = Duration::from_secs(2);

fn u32_setting(key: SettingKey, value: u32) -> SettingChange {
    SettingChange::new(key, SettingValue::U32(value))
}

fn warn_if_unspecified_bind(control: SocketAddr, realtime: SocketAddr) {
    if control.ip().is_unspecified() || realtime.ip().is_unspecified() {
        eprintln!(
            "note: bound on 0.0.0.0 (or ::). Put the PC's reachable Wi-Fi IPv4:ports in \
Quest snailxr_m6_endpoints.conf — do not copy 0.0.0.0 as the Quest destination."
        );
    }
}

fn bind_address_hint() -> &'static str {
    "hint: use host:port such as 0.0.0.0:39451 (listen) or 192.168.1.10:39451; \
Quest conf must use the PC's Wi-Fi IP, not 0.0.0.0"
}

/// `snail-server pairings list|forget <id>|reset`: the headsets `serve`
/// accepts. A running server reads the file again on every connection.
fn run_pairings(
    arguments: &[String],
    path: &Path,
    out: &mut impl Write,
    executable: &str,
) -> Result<(), String> {
    let load = || {
        PairedHeadsets::load(path).map_err(|e| {
            format!(
                "{}: {e}\n'{executable} pairings reset' empties it (headsets must pair again)",
                path.display()
            )
        })
    };
    let save = |paired: &PairedHeadsets| {
        paired
            .save(path)
            .map_err(|e| format!("{}: {e}", path.display()))
    };
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let written = match arguments.as_slice() {
        ["--help"] | ["-h"] | ["help"] => writeln!(
            out,
            "usage: {executable} pairings list | forget <client-id or prefix> | reset"
        ),
        ["list"] => {
            let paired = load()?;
            if paired.entries().is_empty() {
                writeln!(out, "No paired headsets.")
            } else {
                paired.entries().iter().try_for_each(|headset| {
                    writeln!(out, "{}  {}", format_id(&headset.client_id), headset.name)
                })
            }
        }
        ["forget", prefix] => {
            let mut paired = load()?;
            let removed = paired
                .forget_prefix(prefix)
                .map_err(|e| format!("pairings forget {prefix}: {e}"))?;
            save(&paired)?;
            writeln!(
                out,
                "Forgot \"{}\" ({}). It cannot start new sessions; an open one is not closed.",
                removed.name,
                format_id(&removed.client_id)
            )
        }
        ["reset"] => {
            save(&PairedHeadsets::default())?;
            writeln!(
                out,
                "Removed every paired headset. Open sessions are not closed."
            )
        }
        _ => {
            return Err(format!(
                "usage: {executable} pairings list | forget <client-id or prefix> | reset"
            ))
        }
    };
    written.map_err(|e| e.to_string())
}

/// `snail-server settings [--json]` and `settings set <name> <value>`: the settings the next
/// `serve` starts with, for the desktop app while no server runs (a running one is asked through
/// `ctl`). Only the line of that setting changes in `server.conf`.
fn run_settings(
    arguments: &[String],
    default_path: Option<PathBuf>,
    out: &mut impl Write,
    executable: &str,
) -> Result<(), String> {
    let usage =
        || format!("usage: {executable} settings [--config FILE] [--json | set <name> <value>]");
    let mut arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let mut path = default_path;
    if let ["--config", file, ..] = arguments.as_slice() {
        path = Some(PathBuf::from(file));
        arguments.drain(..2);
    }
    let path = path.ok_or("cannot locate ~/.config: set HOME or XDG_CONFIG_HOME")?;
    let file = load_server_conf(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .unwrap_or_default();
    let tracking = load_server_conf(&snail_server::control::tracking_conf_path(&path))
        .ok()
        .flatten()
        .unwrap_or_default();
    let startup: Vec<SettingChange> = serve_defaults()
        .into_iter()
        .chain(file.changes)
        .chain(tracking.changes)
        .collect();
    let (settings, _) = resolve_startup_settings(&startup, &[])?;
    match arguments.as_slice() {
        [] => write!(out, "{}", ControlApplier::new(settings).settings_table()),
        ["--json"] => writeln!(out, "{}", settings_json(&settings, 0)),
        ["set", name, value] => {
            let key = SettingKey::from_name(name)
                .ok_or_else(|| format!("unknown setting '{name}' (see '{executable} settings')"))?;
            let change = parse_value(key, value)
                .map(|value| SettingChange::new(key, value))
                .ok_or_else(|| format!("{name}: invalid value '{value}'"))?;
            settings
                .check(change)
                .map_err(|reason| format!("{name}: {}", reason.as_str()))?;
            let mut proposed = settings;
            proposed.store(change);
            if proposed.drs_min_percent > proposed.drs_max_percent {
                return Err(format!("{name}: conflicts with another setting"));
            }
            if snail_server::control::TRACKING_KEYS.contains(&key) {
                let tracking_path = snail_server::control::tracking_conf_path(&path);
                if let Ok(text) = std::fs::read_to_string(&tracking_path) {
                    if let (Some(proportions), _) =
                        snail_server::control::tracking_proportions(&text)
                    {
                        proposed.body_proportions = proportions;
                    }
                }
                snail_server::control::save_tracking_conf(&tracking_path, &proposed)
                    .map_err(|e| format!("{}: {e}", tracking_path.display()))?;
                writeln!(out, "Saved {name}={value} in {}", tracking_path.display())
            } else {
                save_setting(&path, change).map_err(|e| format!("{}: {e}", path.display()))?;
                writeln!(out, "Saved {name}={value} in {}", path.display())
            }
        }
        _ => return Err(usage()),
    }
    .map_err(|e| e.to_string())
}

fn usage(executable: &str) -> String {
    format!(
        "usage:\n  {executable} help\n  {executable} serve [--name NAME] [--bind IP] [--control-port N] [--realtime-port N] [--discovery-port N] [--no-discovery] [--render-node PATH] [--ipc-dir DIR] [--capture-socket PATH] [--no-desktop] [--allow-unpaired] [--events-fd N] [--events-socket PATH] [--config server.conf] [--codec auto|hevc|avc|av1] [--abr|--no-abr] [--auto-drs|--no-auto-drs] [--audio|--no-audio] [--audio-volume PCT] [--mic|--no-mic] [--mic-gain PCT] [--hand-tracking|--no-hand-tracking] [--resample lanczos|bilinear-cas|bilinear|sgsr|hsaa] [--sharpness PCT] [--bitrate-mbps N] [--min-send-lead-ms MS] [--min-scale PCT] [--max-scale PCT] [--ssw off|auto|locked-half|adaptive] [--ssw-budget-kbps N] [--fbt off|3|6|8] [--body-height-cm CM] [--ssw-record DIR [--ssw-record-seconds N] [--ssw-record-delay S]] [--hsaa-record DIR [--hsaa-record-seconds N] [--hsaa-record-delay S]]\n  {executable} ctl <command>   (a stdin command to a running serve, e.g. ctl clip save; ctl status --json for apps)\n  {executable} settings [--config FILE] [--json | set <name> <value>]   (what the next serve starts with)\n  {executable} pairings list | forget <client-id or prefix> | reset   (headsets serve accepts)\n  {executable} audio-check\n  {executable} pcvr-zero-copy <control-bind> <realtime-bind> <private-dir/pose.sock> <private-dir/frame.sock> [VAAPI-render-node] [eye-width] [eye-height] [refresh-hz] [duration-seconds] [--codec auto|hevc|avc|av1] [--abr|--no-abr] [--auto-drs|--no-auto-drs] [--audio|--no-audio] [--audio-volume PCT] [--mic|--no-mic] [--mic-gain PCT] [--hand-tracking|--no-hand-tracking] [--resample lanczos|bilinear-cas|bilinear|sgsr|hsaa] [--sharpness PCT] [--bitrate-mbps N] [--min-send-lead-ms MS] [--min-scale PCT] [--max-scale PCT] [--config server.conf] [--ssw off|auto|locked-half|adaptive] [--ssw-budget-kbps N] [--fbt off|3|6|8] [--body-height-cm CM] [--ssw-record DIR [--ssw-record-seconds N] [--ssw-record-delay S]] [--hsaa-record DIR [--hsaa-record-seconds N] [--hsaa-record-delay S]]\n  {executable} sampling-tool [width] [height] [scale-mille] [lanczos|bilinear-cas|bilinear] [frames]\n  {executable} m9-calibration-ipc <control-bind> <realtime-bind> <private-dir/socket> <source-space-id> [duration-seconds]\n  {executable} pcvr-pose-fixture <private-dir/socket> [duration-seconds:1..600] [interval-ms:1..1000] [source-space-id]\n  {executable} m9-ipc-tracking <control-bind> <realtime-bind> <private-dir/socket> <source-space-id> <generation> <spatial-revision> [duration-seconds]\n  {executable} m6-tracking <control-bind> <realtime-bind> [duration-seconds]\n  {executable} m9-mock-tracking <control-bind> <realtime-bind> [duration-seconds]\n  {executable} m9-calibration-observe <control-bind> <realtime-bind> [duration-seconds]\n  {executable} m7-synthetic <control-bind> <realtime-bind> [frame-count] [duration-seconds] [none|qualification|recovery-retry]\n  {executable} m8-avc-fixture <control-bind> <realtime-bind> [frame-count:1..18000] [duration-seconds] [none|avc-qualification|avc-late-frame] [min-lead-ms:8..16]\n  {executable} m8-avc-dependent <control-bind> <realtime-bind> [frame-count:1..18000] [duration-seconds] [none|avc-qualification|avc-deferred-recovery|avc-whole-frame-loss|avc-recovery-churn|avc-recovery-retry|avc-late-frame] [min-lead-ms:8..16]\n  (--render-node defaults to auto-discovery matching the selected Vulkan GPU; falls back to /dev/dri/renderD128)\n  SNAILXR_GAIT=original|dynamic|dynamic-in-place|hybrid (Estimated FBT only, default hybrid)"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use snail_pairing::Secret;

    fn run(arguments: &[&str], path: &Path) -> Result<String, String> {
        let arguments: Vec<String> = arguments.iter().map(|&text| text.to_owned()).collect();
        let mut out = Vec::new();
        run_pairings(&arguments, path, &mut out, "snail-server")?;
        Ok(String::from_utf8(out).unwrap())
    }

    #[test]
    fn serve_cli_render_node_defaults_to_auto_and_accepts_override() {
        let mut default_args = Vec::<String>::new().into_iter();
        let parsed = parse_serve_cli(&mut default_args, "snail-server").unwrap();
        assert_eq!(parsed.options.render_node, None);

        let mut override_args = ["--render-node", "/dev/dri/renderD129"]
            .into_iter()
            .map(str::to_owned);
        let parsed = parse_serve_cli(&mut override_args, "snail-server").unwrap();
        assert_eq!(
            parsed.options.render_node.as_deref(),
            Some("/dev/dri/renderD129")
        );

        let mut missing_args = ["--render-node"].into_iter().map(str::to_owned);
        assert!(parse_serve_cli(&mut missing_args, "snail-server").is_err());
    }

    #[test]
    fn resolve_render_node_handles_override_discovery_and_fallback() {
        let discovered = |node: Option<&str>| {
            Ok(snail_gpu::DiscoveredRenderNode {
                device_name: "AMD Radeon RX 7800 XT".to_owned(),
                vendor_id: 0x1002,
                drm_render_major: node.map(|_| 226),
                drm_render_minor: node.map(|_| 129),
                pci_bus_info: None,
                render_node: node.map(PathBuf::from),
            })
        };

        let (resolved, warn) =
            resolve_render_node_with(None, || discovered(Some("/dev/dri/renderD129")));
        assert_eq!(resolved.path, "/dev/dri/renderD129");
        assert_eq!(resolved.source, RenderNodeSource::AutoDiscovered);
        assert_eq!(resolved.gpu_name.as_deref(), Some("AMD Radeon RX 7800 XT"));
        assert!(warn.is_none());

        let (resolved, warn) =
            resolve_render_node_with(Some("/dev/dri/renderD130".to_owned()), || {
                panic!("explicit --render-node must not probe Vulkan")
            });
        assert_eq!(resolved.path, "/dev/dri/renderD130");
        assert_eq!(resolved.source, RenderNodeSource::Explicit);
        assert_eq!(resolved.gpu_name, None);
        assert!(warn.is_none());

        let (resolved, warn) = resolve_render_node_with(None, || discovered(None));
        assert_eq!(resolved.path, snail_gpu::DEFAULT_RENDER_NODE);
        assert_eq!(resolved.source, RenderNodeSource::DefaultFallback);
        assert!(warn.is_some());

        let (resolved, warn) =
            resolve_render_node_with(None, || Err(snail_gpu::GpuError::Invalid("no vulkan")));
        assert_eq!(resolved.path, snail_gpu::DEFAULT_RENDER_NODE);
        assert_eq!(resolved.source, RenderNodeSource::DefaultFallback);
        assert_eq!(resolved.gpu_name, None);
        assert!(warn.is_some());
    }

    #[test]
    fn settings_command_changes_one_line_and_keeps_the_serve_defaults() {
        let dir = std::env::temp_dir().join(format!("snail-settings-cli-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("server.conf");
        let run = |arguments: &[&str]| -> Result<String, String> {
            let arguments: Vec<String> = arguments.iter().map(|&text| text.to_owned()).collect();
            let mut out = Vec::new();
            run_settings(&arguments, Some(path.clone()), &mut out, "snail-server")?;
            Ok(String::from_utf8(out).unwrap())
        };
        // No file yet: what `serve` would use, not the lab defaults.
        let json = run(&["--json"]).unwrap();
        assert!(
            json.contains(r#""name":"bitrate_mbps","value":"70""#),
            "{json}"
        );
        assert!(
            json.contains(r#""name":"ssw_mode","value":"off""#),
            "{json}"
        );
        assert!(
            json.contains(r#""name":"ssw_reflex2","value":"off""#),
            "{json}"
        );
        assert!(
            json.contains(r#""name":"hand_tracking","value":"off""#),
            "{json}"
        );
        assert!(!path.exists(), "reading writes nothing");

        run(&["set", "ssw_mode", "locked-half"]).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("ssw_mode=locked-half\n"), "{text}");
        assert!(!text.contains("bitrate"), "the rest is not frozen: {text}");
        assert!(run(&["--json"])
            .unwrap()
            .contains(r#""value":"locked-half""#));

        std::fs::write(&path, "# mine\nssw_mode=off # later\nfuture=1\nabr = off\n").unwrap();
        run(&["set", "ssw_mode", "auto"]).unwrap();
        run(&["set", "refresh_hz", "72"]).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "# mine\nssw_mode=auto\nfuture=1\nabr = off\nrefresh_hz=72\n"
        );
        for bad in [
            &["set", "ssw_mode", "fast"][..],
            &["set", "bitrate_mbps", "900"],
            &["set", "drs_min_scale", "130"],
            &["set", "nothing", "1"],
            &["set", "abr"],
            &["frob"],
        ] {
            assert!(run(bad).is_err(), "{bad:?}");
        }
        // Tracking keys persist to tracking.conf when it exists (and do not get
        // silently overridden on the next read) while keeping proportions.
        let tracking_path = snail_server::control::tracking_conf_path(&path);
        std::fs::write(
            &tracking_path,
            "version=1\nbody_source=off\nbody_proportions=upper_leg:470\n",
        )
        .unwrap();
        run(&["set", "body_source", "slimevr"]).unwrap();
        let after = run(&["--json"]).unwrap();
        assert!(
            after.contains(r#""name":"body_source","value":"slimevr""#),
            "{after}"
        );
        let tracking_text = std::fs::read_to_string(&tracking_path).unwrap();
        assert!(
            tracking_text.contains("body_proportions=upper_leg:470\n"),
            "{tracking_text}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pairings_command_lists_forgets_and_resets() {
        let directory =
            std::env::temp_dir().join(format!("snail-pairings-cli-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("paired_headsets");
        let _ = std::fs::remove_file(&path);
        assert_eq!(run(&["list"], &path).unwrap(), "No paired headsets.\n");

        let mut paired = PairedHeadsets::default();
        paired.insert([0xab; 16], Secret::from_bytes([1; 32]), "Quest A");
        paired.insert([0xac; 16], Secret::from_bytes([2; 32]), "Quest B");
        paired.save(&path).unwrap();
        let listed = run(&["list"], &path).unwrap();
        assert_eq!(
            listed,
            format!(
                "{}  Quest A\n{}  Quest B\n",
                "ab".repeat(16),
                "ac".repeat(16)
            )
        );
        // The secret never reaches the terminal.
        assert!(!listed.contains("0101"));

        assert!(run(&["forget", "a"], &path).is_err());
        assert!(run(&["forget", "ff"], &path).is_err());
        assert!(run(&["forget", "AB"], &path).unwrap().contains("Quest A"));
        assert!(!run(&["list"], &path).unwrap().contains("Quest A"));

        std::fs::write(&path, "garbage\n").unwrap();
        assert!(run(&["list"], &path)
            .unwrap_err()
            .contains("pairings reset"));
        assert!(run(&["forget", "ac"], &path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "garbage\n");
        run(&["reset"], &path).unwrap();
        assert_eq!(run(&["list"], &path).unwrap(), "No paired headsets.\n");

        assert!(run(&[], &path).is_err());
        assert!(run(&["remove", "x"], &path).is_err());
        std::fs::remove_dir_all(&directory).unwrap();
    }
}

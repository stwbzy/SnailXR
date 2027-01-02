//! Quest capability negotiation, endpoint profiles, and clock helpers.

use super::*;

pub(super) fn quest_capabilities() -> EndpointCapabilities {
    EndpointCapabilities {
        limits: Capabilities::new(64, 64, 120_000, 1_000_000)
            .expect("Quest debug capability constants are nonzero"),
        codecs: CodecSet::EMPTY.with(CodecId::SYNTHETIC_LAB),
        features: CapabilityFlags::HEAD_POSE.union(CapabilityFlags::PRIMARY_CONTROLLER_POSE),
    }
}

pub(super) fn capabilities_for(config: NetworkWorkerConfig) -> EndpointCapabilities {
    capabilities_for_refresh(config, 0)
}

pub(super) fn capabilities_for_refresh(
    config: NetworkWorkerConfig,
    headset_refresh_millihz: u32,
) -> EndpointCapabilities {
    capabilities_for_refresh_with_av1(config, headset_refresh_millihz, config.av1_decode_supported)
}

pub(super) fn capabilities_for_refresh_with_av1(
    config: NetworkWorkerConfig,
    headset_refresh_millihz: u32,
    av1_enabled: bool,
) -> EndpointCapabilities {
    if !config.avc_fixture_sink {
        return quest_capabilities();
    }
    let max_refresh_millihz = if (45_000..=144_000).contains(&headset_refresh_millihz) {
        headset_refresh_millihz
    } else {
        120_000
    };
    let limits = if config.pcvr_avc_sbs {
        Capabilities::new(
            crate::image_layout::MAX_NATIVE_EXTENT_WIDTH,
            crate::image_layout::MAX_NATIVE_EXTENT_HEIGHT,
            max_refresh_millihz,
            if config.control_address.ip().is_loopback() {
                MAX_WIRED_BITRATE_BPS
            } else {
                MAX_PCVR_BITRATE_BPS
            },
        )
    } else if config.avc_native_sink {
        Capabilities::new(1_280, 720, max_refresh_millihz, 10_000_000)
    } else {
        Capabilities::new(320, 180, 30_000, 1_000_000)
    }
    .expect("AVC capability constants are nonzero");
    let features = if config.pcvr_avc_sbs {
        let mut features = quest_capabilities()
            .features
            .union(CapabilityFlags::CONTROLLER_INPUT_SNAPSHOT)
            .union(CapabilityFlags::COMPACT_VIDEO_FEC)
            .union(CapabilityFlags::INTERLEAVED_VIDEO_FEC)
            .union(CapabilityFlags::SETTINGS_V1)
            .union(CapabilityFlags::DESKTOP_V1)
            .union(CapabilityFlags::POINTER_V1)
            .union(CapabilityFlags::AUDIO_V1)
            .union(CapabilityFlags::MIC_V1)
            .union(CapabilityFlags::DESKTOP_OVERLAY_V1)
            .union(CapabilityFlags::KEYBOARD_V1)
            .union(CapabilityFlags::SSW_V1)
            .union(CapabilityFlags::SSW_DEPTH_V1)
            .union(CapabilityFlags::SSW_HANDS_V1)
            .union(CapabilityFlags::SSW_PANELS_V1)
            .union(CapabilityFlags::STREAMERS_V1)
            .union(CapabilityFlags::SPACE_DRAG_V1)
            .union(CapabilityFlags::OPTICS_V1)
            .union(CapabilityFlags::OVERLAY_EX_V1)
            .union(CapabilityFlags::BODY_V1)
            .union(CapabilityFlags::TRACKING_V1)
            .union(CapabilityFlags::HAND_TRACKING_V1)
            .union(CapabilityFlags::USER_PRESENCE_V1)
            // The server offers both only with `SNAILXR_FAST_NACK=1`.
            .union(CapabilityFlags::FAST_NACK_V1)
            .union(CapabilityFlags::FAST_NACK_V2)
            .union(CapabilityFlags::REED_SOLOMON_VIDEO_FEC)
            .union(CapabilityFlags::FRAME_RECOVERY_V1)
            .union(CapabilityFlags::WORKSPACES_V1)
            .union(CapabilityFlags::GAMEPAD_V1)
            .union(CapabilityFlags::GAME_LAUNCHER_V1)
            .union(CapabilityFlags::TEXT_INPUT_V1);
        if config.desktop_layer_supported {
            features = features.union(CapabilityFlags::DESKTOP_LAYER_V1);
        }
        if config.meta_body_supported {
            features = features.union(CapabilityFlags::META_BODY_V1);
        }
        // Only the headset build has the present pass that undoes the warp.
        if cfg!(target_os = "android") {
            features = features.union(CapabilityFlags::FOVEATED_ENCODING_V1);
        }
        if config.hevc_10bit_decode_supported {
            features = features.union(CapabilityFlags::COLOR_DEPTH_10BIT_HEVC_V1);
        }
        if config.av1_10bit_decode_supported && config.av1_decode_supported {
            features = features.union(CapabilityFlags::COLOR_DEPTH_10BIT_AV1_V1);
        }
        features
    } else if config.avc_native_sink {
        quest_capabilities()
            .features
            .union(CapabilityFlags::COMPACT_VIDEO_FEC)
            .union(CapabilityFlags::INTERLEAVED_VIDEO_FEC)
    } else {
        quest_capabilities().features
    };
    let codecs = if config.pcvr_avc_sbs || config.avc_native_sink {
        let mut set = CodecSet::EMPTY.with(CodecId::HEVC).with(CodecId::AVC);
        if av1_enabled {
            set = set.with(CodecId::AV1);
        }
        set
    } else {
        CodecSet::EMPTY.with(CodecId::AVC)
    };
    EndpointCapabilities {
        limits,
        codecs,
        features,
    }
}

pub(super) fn read_clock<F>(clock: &F) -> Result<TimestampNs, NetworkWorkerError>
where
    F: Fn() -> Result<TimestampNs, String>,
{
    let value = clock().map_err(NetworkWorkerError::Clock)?;
    if value.domain() != ClockDomain::Headset {
        return Err(NetworkWorkerError::InvalidTrackingClock);
    }
    Ok(value)
}

pub(super) fn duration_ns(value: Duration) -> Result<DurationNs, NetworkWorkerError> {
    let nanos = u64::try_from(value.as_nanos())
        .map_err(|_| NetworkWorkerError::InvalidConfiguration("duration_overflow"))?;
    Ok(DurationNs::new(nanos))
}

pub(super) fn elapsed_ns(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// Parses a bounded explicit debug configuration with no compiled LAN default.
pub(crate) fn parse_debug_endpoints(
    input: &str,
) -> Result<NetworkWorkerConfig, NetworkWorkerError> {
    if input.len() > usize::try_from(MAX_DEBUG_CONFIG_BYTES).unwrap_or(usize::MAX) {
        return Err(NetworkWorkerError::DebugConfigurationTooLarge);
    }
    let mut control = None;
    let mut realtime = None;
    let mut video = None;
    let mut optics = None;
    for line in input.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if let Some(value) = line.strip_prefix("control=") {
            if control.replace(value.parse()?).is_some() {
                return Err(NetworkWorkerError::DuplicateDebugEndpoint("control"));
            }
        } else if let Some(value) = line.strip_prefix("realtime=") {
            if realtime.replace(value.parse()?).is_some() {
                return Err(NetworkWorkerError::DuplicateDebugEndpoint("realtime"));
            }
        } else if let Some(value) = line.strip_prefix("video=") {
            if !matches!(
                value,
                "avc-fixture-sink" | "avc-native-sink" | "pcvr-avc-sbs"
            ) || video.replace(value).is_some()
            {
                return Err(NetworkWorkerError::InvalidDebugConfigurationLine);
            }
        } else if let Some(value) = line.strip_prefix("optics=") {
            if !matches!(value, "nominal" | "headset") || optics.replace(value).is_some() {
                return Err(NetworkWorkerError::InvalidDebugConfigurationLine);
            }
        } else {
            return Err(NetworkWorkerError::InvalidDebugConfigurationLine);
        }
    }
    endpoint_profile(
        control.ok_or(NetworkWorkerError::MissingDebugEndpoint("control"))?,
        realtime.ok_or(NetworkWorkerError::MissingDebugEndpoint("realtime"))?,
        video,
        optics == Some("headset"),
    )
}

/// Builds the worker configuration for explicit endpoints and a named video
/// profile (`None`, `avc-fixture-sink`, `avc-native-sink` or `pcvr-avc-sbs`).
/// Shared by the legacy endpoints file and `snailxr_settings.conf`.
pub(crate) fn endpoint_profile(
    control: SocketAddr,
    realtime: SocketAddr,
    video: Option<&str>,
    headset_optics: bool,
) -> Result<NetworkWorkerConfig, NetworkWorkerError> {
    if !matches!(
        video,
        None | Some("avc-fixture-sink" | "avc-native-sink" | "pcvr-avc-sbs")
    ) {
        return Err(NetworkWorkerError::InvalidDebugConfigurationLine);
    }
    let config = video_profile(
        NetworkWorkerConfig::m6_debug(control, realtime),
        video,
        headset_optics,
    );
    config.validate()
}

/// Worker configuration of a video profile without endpoints, for a worker
/// that follows a [`ServerTargetHandle`] (the app since UX-9).
pub(crate) fn product_profile(
    video: Option<&str>,
    headset_optics: bool,
) -> Result<NetworkWorkerConfig, NetworkWorkerError> {
    if !matches!(
        video,
        None | Some("avc-fixture-sink" | "avc-native-sink" | "pcvr-avc-sbs")
    ) {
        return Err(NetworkWorkerError::InvalidDebugConfigurationLine);
    }
    let unspecified = SocketAddr::from(([0, 0, 0, 0], 0));
    video_profile(
        NetworkWorkerConfig::m6_debug(unspecified, unspecified),
        video,
        headset_optics,
    )
    .validate_profile()
}

pub(super) fn video_profile(
    mut config: NetworkWorkerConfig,
    video: Option<&str>,
    headset_optics: bool,
) -> NetworkWorkerConfig {
    config.avc_fixture_sink = video.is_some();
    config.avc_native_sink = matches!(video, Some("avc-native-sink" | "pcvr-avc-sbs"));
    config.pcvr_avc_sbs = video == Some("pcvr-avc-sbs");
    config.headset_optics = headset_optics;
    if config.pcvr_avc_sbs {
        // Controlled CAL-5 experiment: reduce intentional UDP response wait.
        // Keep the 4 Hz probe cadence, bounds, backoff and mono defaults intact.
        // This positive condition-variable timeout trades more CPU wakeups for
        // earlier T4 receipt; it does not rewrite any clock/deadline or spin.
        config.poll_interval = Duration::from_micros(250);
    }
    config
}

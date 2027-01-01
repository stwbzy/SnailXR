//! Made-up states, for the tests and the pictures of `--selftest`.

use snail_hub_core::daemon::{
    DaemonStatus, DesktopInfo, LogEntry, PairedHeadset, PairingInfo, ReadyInfo,
};
use snail_hub_core::preflight::{Check, Piece, Report, Status};
use snail_hub_core::scripts::{AdminScript, Prepared};
use snail_hub_core::server_link::{Apply, CaptureMethod, Setting, Settings, VideoInfo};

/// A daemon whose server is in `state`, and nothing else known.
pub fn status(state: &str) -> DaemonStatus {
    DaemonStatus {
        daemon_pid: 4242,
        version: "0.1.0".into(),
        state: state.into(),
        reason: None,
        wanted: state == "running",
        server_pid: None,
        capture_pid: None,
        foreign_server: false,
        events: false,
        ready: None,
        headset: None,
        pairing: None,
        outcome: None,
        desktop: None,
        video: None,
        usb: None,
        warnings: Vec::new(),
        log_end: 0,
    }
}

/// Running, no headset yet.
pub fn waiting() -> DaemonStatus {
    DaemonStatus {
        server_pid: Some(4300),
        capture_pid: Some(4301),
        events: true,
        ready: Some(ReadyInfo {
            control: "0.0.0.0:39451".into(),
            realtime: "0.0.0.0:39452".into(),
            discovery: Some(39450),
            name: Some("estudio-pc".into()),
            ip: Some("192.168.1.20".into()),
        }),
        desktop: Some(DesktopInfo {
            active: true,
            output: Some("DP-1".into()),
            outputs: vec!["DP-1".into(), "HDMI-A-1".into()],
            capture_method: Some(CaptureMethod::Kms),
        }),
        video: Some(video(false, 0.0, 0.0)),
        ..status("running")
    }
}

fn video(game: bool, game_fps: f64, ssw_fps: f64) -> VideoInfo {
    VideoInfo {
        codec: "hevc".into(),
        color_bits: 8,
        eye_width: 1600,
        eye_height: 1792,
        hz: 72,
        bitrate_mbps: 65.0,
        effective_bitrate_mbps: game.then_some(61.4),
        game,
        game_fps,
        ssw_fps,
        ssw_active: ssw_fps > 0.0,
        uptime_s: 42 * 60 + 8,
        render_ms: game.then_some(4.2),
        encode_ms: game.then_some(2.6),
        network_rtt_ms: game.then_some(3.1),
        decode_ms: game.then_some(3.6),
        total_ms: game.then_some(13.5),
        dropped_frames: 0,
        battery_pct: game.then_some(84),
        battery_charging: game.then_some(true),
        capture_method: Some(CaptureMethod::Kms),
    }
}

/// A game on a connected headset.
pub fn playing(game_fps: f64, ssw_fps: f64) -> DaemonStatus {
    DaemonStatus {
        headset: Some("Quest 3".into()),
        video: Some(video(true, game_fps, ssw_fps)),
        ..waiting()
    }
}

/// A headset is asking for its code.
pub fn pairing() -> DaemonStatus {
    DaemonStatus {
        pairing: Some(PairingInfo {
            code: "4821".into(),
            headset: "Quest 3".into(),
            expires_in_ms: 108_000,
        }),
        ..waiting()
    }
}

/// The capture helper has no permission.
pub fn degraded() -> DaemonStatus {
    DaemonStatus {
        state: "degraded".into(),
        reason: Some(
            "cannot start /usr/local/libexec/snailxr/snail-capture: No such file or directory (os error 2)"
                .into(),
        ),
        capture_pid: None,
        desktop: None,
        ..playing(70.0, 2.0)
    }
}

/// The server gave up.
pub fn failed() -> DaemonStatus {
    DaemonStatus {
        reason: Some("server failed 6 times in a row (last: exit 1)".into()),
        ..status("failed")
    }
}

/// Somebody else's server has the port.
pub fn foreign() -> DaemonStatus {
    DaemonStatus {
        foreign_server: true,
        ..status("stopped")
    }
}

/// The server's settings with this SSW mode.
pub fn settings(ssw: &str) -> Settings {
    let item = |name: &str, value: &str, apply| Setting {
        name: name.into(),
        value: value.into(),
        apply,
    };
    Settings {
        live: true,
        list: vec![
            item("bitrate_mbps", "65", Apply::Live),
            item("refresh_hz", "72", Apply::Stream),
            item("codec", "auto", Apply::Stream),
            item("ten_bit_color", "off", Apply::Stream),
            item("foveated_encoding", "0", Apply::Stream),
            item("abr", "on", Apply::Live),
            item("ssw_mode", ssw, Apply::Live),
            item("audio", "on", Apply::Live),
            item("mic", "off", Apply::Live),
            item("hand_tracking", "on", Apply::Live),
        ],
    }
}

/// Two headsets.
pub fn paired() -> Vec<PairedHeadset> {
    [
        ("0a1b2c3d4e5f6071", "Quest 3"),
        ("4e5f6a7b8c9d0e1f", "Quest 2 del salón"),
    ]
    .map(|(id, name)| PairedHeadset {
        id: id.into(),
        name: name.into(),
    })
    .to_vec()
}

/// A few log lines.
pub fn log() -> Vec<LogEntry> {
    [
        ("21:36:00", "hub", "hub", "start requested"),
        ("21:36:01", "capture", "out", "snail-capture: listening on /run/user/1000/snailxr/capture.sock"),
        ("21:36:02", "server", "out", "READY control=0.0.0.0:39451 realtime=0.0.0.0:39452 hevc 1600x1792@72"),
        ("21:36:02", "server", "err", "warning: SO_SNDBUF clamped by the kernel; for loss-free keyframe bursts run: sudo sysctl -w net.core.wmem_max=8388608"),
        ("21:36:02", "server", "out", "ANNOUNCING name=\"estudio-pc\" id=7f3a discovery=udp/39450 (the headset finds this PC by itself)"),
        ("21:36:19", "server", "out", "SESSION Quest 3 connected from 192.168.1.34"),
        ("21:36:20", "server", "out", "TELEM codec=hevc bps=65.0M enc=1440 pub=1440 late_drop=0 stale=0"),
        ("21:50:12", "server", "out", "SSW mode=auto budget=8000kbps active=true fields=58021 headset=(synth=112 real=60400)"),
        ("22:07:31", "server", "out", "ABR step-down 65.0 -> 52.0 Mbps (loss 1800 ppm)"),
        ("22:18:04", "server", "out", "TELEM codec=hevc bps=65.0M enc=181440 pub=181440 late_drop=3 stale=0"),
    ]
    .iter()
    .enumerate()
    .map(|(i, (time, source, stream, text))| LogEntry {
        seq: i as u64 + 1,
        time: (*time).into(),
        source: (*source).into(),
        stream: (*stream).into(),
        text: (*text).into(),
    })
    .collect()
}

/// A PC where something is missing.
pub fn report() -> Report {
    let check = |id, status, message: &str, piece| Check {
        id,
        status,
        message: message.into(),
        fix: None,
        piece,
    };
    Report {
        checks: vec![
            check("runtime", Status::Ok, "version 0.1.0-alpha.1 installed", None),
            check("openvr", Status::Ok, "Steam games use SnailXR", None),
            check("gpu", Status::Ok, "render node /dev/dri/renderD128 is accessible", None),
            check("encoder", Status::Ok, "VA-API can encode HEVC", None),
            check("vulkan", Status::Ok, "libvulkan.so.1 found", None),
            check("audio", Status::Ok, "the sound server answers", None),
            check("lan", Status::Note, "local network 192.168.1.0/24 on wlan0, this PC is 192.168.1.20", None),
            check("server_running", Status::Note, "nothing is listening on TCP 39451", None),
            check("firewall", Status::Warn, "ufw is active; its rules cannot be read without root, so the ports are unconfirmed", Some(Piece::Firewall)),
            check("uinput", Status::Ok, "/dev/uinput is writable", None),
            check("capture", Status::Warn, "the capture helper is not installed: the PC monitor will not appear in VR", Some(Piece::Capture)),
        ],
        lan: None,
    }
}

/// The administrator steps of [`report`].
pub fn script() -> Prepared {
    let text = "#!/usr/bin/env bash\n\
        # SnailXR Server: administrator steps. Generated by snailxr-hub: read it before you run it.\n\
        # Every privileged command goes through sudo, which asks for your password.\n\
        set -euo pipefail\n\n\
        # --- Firewall (ufw): ports 39450/udp, 39451/tcp, 39452/udp, only from 192.168.1.0/24 ---\n\
        sudo ufw allow proto udp from 192.168.1.0/24 to any port 39450 comment 'SnailXR discovery'\n\n\
        # --- Desktop capture helper ---\n\
        sudo install -d -o root -g root -m 0755 /usr/local/libexec/snailxr\n\
        sudo setcap cap_sys_admin+ep /usr/local/libexec/snailxr/snail-capture\n";
    let sha256 = "4c1e0f5a7d2b9c8e6a1f3b5d7c9e0a2b4d6f8091a3c5e7f9b1d3e5f7a9c1a07b";
    let path = "/home/ana/.local/share/snailxr/staging/admin.sh";
    Prepared {
        script: AdminScript {
            text: text.into(),
            sha256: sha256.into(),
        },
        path: path.into(),
        one_liner: format!(
            "printf '%s  %s\\n' {sha256} {path} | sha256sum -c - >/dev/null && bash {path}"
        ),
    }
}

/// The OBS source: native OBS found, `installed` or not yet.
pub fn obs(installed: bool) -> snail_hub_core::obs_plugin::Status {
    use snail_hub_core::obs_plugin::{Status, Target};
    let file = "/home/user/.config/obs-studio/plugins/snailxr-source/bin/64bit/snailxr-source.so";
    Status {
        source: Some("/home/user/.local/share/snailxr/current/obs/snailxr-source.so".into()),
        native: Target {
            found: true,
            installed,
            current: installed,
            file: file.into(),
        },
        flatpak: Target {
            found: false,
            installed: false,
            current: false,
            file: "/home/user/.var/app/com.obsproject.Studio/config/obs-studio/plugins/snailxr-source/bin/64bit/snailxr-source.so".into(),
        },
        flatpak_access: false,
        obs_running: false,
        camera: snail_hub_core::obs_plugin::Camera::default(),
    }
}

/// How the optional Roblox VR companion bridge stands, for the tests.
pub fn roblox(ready: bool) -> snail_hub_core::roblox_vr::Status {
    use snail_hub_core::roblox_vr::{ActivePayload, Bridge, Status};
    Status {
        bridge: ready.then(|| Bridge {
            root: "/home/user/.local/share/snailxr/roblox-vr".into(),
            launcher: "/home/user/.local/share/snailxr/roblox-vr/tools/roblox-vr.sh".into(),
            binary: "/home/user/.local/share/snailxr/roblox-vr/bin/mocktail".into(),
            state_dir: "/home/user/.local/state/snailxr/roblox-vr".into(),
            version: Some("0.5.0".into()),
        }),
        bwrap_found: true,
        python3_found: true,
        curl_found: true,
        tar_found: true,
        flatpak_found: true,
        openxr_ready: true,
        openxr_manifest: Some(
            "/home/user/.local/share/snailxr/current/openxr/snailxr_openxr.json".into(),
        ),
        sober_installed: true,
        sober_apks_found: true,
        sober_update_available: false,
        bridge_stale: false,
        removable: ready,
        active_payload: ready.then(|| ActivePayload {
            payload_id: "3222-a67a91ef96c700c0730acd36a250c2f93cfafbc1".into(),
            version_name: "2.742.1059".into(),
        }),
    }
}

/// How starting with the session stands, for the tests: installed, off, done by systemd.
pub fn autostart(enabled: bool) -> snail_hub_core::autostart::Status {
    use snail_hub_core::autostart::{Method, Status};
    Status {
        method: Method::Systemd,
        installed: true,
        enabled,
        stale: false,
        conflicts: Vec::new(),
        foreign: false,
        hub: "/home/user/.local/share/snailxr/current/bin/snailxr-hub".into(),
        manual: Vec::new(),
    }
}

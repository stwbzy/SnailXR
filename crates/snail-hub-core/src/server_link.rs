//! What the hub asks of `snail-server` beyond its events: the live video numbers and the
//! settings. A running server answers on its control socket (the `snail-server ctl` grammar);
//! without one, `snail-server settings` reads and writes the same `server.conf`. The file itself
//! stays the server's business, like the pairing secrets.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use crate::json::{quote, Value};

/// How long the server may take to answer. Its main loop turns every 25 ms.
const TIMEOUT: Duration = Duration::from_secs(2);
/// Longest reply taken.
const MAX_REPLY: u64 = 64 * 1024;

/// One command to a running server. The text after `OK`, or the server's error.
pub fn ask(control_socket: &Path, line: &str) -> Result<String, String> {
    let io = |e: std::io::Error| format!("{}: {e}", control_socket.display());
    let mut stream = UnixStream::connect(control_socket).map_err(io)?;
    stream.set_read_timeout(Some(TIMEOUT)).map_err(io)?;
    stream.set_write_timeout(Some(TIMEOUT)).map_err(io)?;
    stream
        .write_all(format!("{line}\n").as_bytes())
        .map_err(io)?;
    let mut reply = String::new();
    BufReader::new(stream.take(MAX_REPLY))
        .read_line(&mut reply)
        .map_err(io)?;
    let reply = reply.trim();
    match reply.split_once(' ') {
        _ if reply == "OK" => Ok(String::new()),
        Some(("OK", rest)) => Ok(rest.to_owned()),
        Some(("ERROR", rest)) => Err(rest.to_owned()),
        _ => Err("the server closed the connection without an answer".into()),
    }
}

/// Active desktop capture backend reported by `snail-server`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CaptureMethod {
    /// Desktop capture is inactive or unavailable.
    #[default]
    None,
    /// Zero-overhead DRM/KMS scanout via `snail-capture`.
    Kms,
    /// Rootless `xdg-desktop-portal` + PipeWire fallback.
    PortalPipeWire,
}

impl CaptureMethod {
    /// Parses the wire value emitted by `snail-server`.
    pub fn from_wire(value: &str) -> Option<Self> {
        match value {
            "kms" => Some(Self::Kms),
            "portal_pipewire" => Some(Self::PortalPipeWire),
            "none" => Some(Self::None),
            _ => None,
        }
    }

    /// Stable JSON wire name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Kms => "kms",
            Self::PortalPipeWire => "portal_pipewire",
        }
    }
}

/// What the server is sending right now (`ctl status --json`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VideoInfo {
    /// `hevc` or `avc`, as the server names it.
    pub codec: String,
    /// Bits per color of the video (`0` on servers that do not say it).
    pub color_bits: u32,
    /// Per-eye horizontal resolution in pixels (`0` when unknown).
    pub eye_width: u32,
    /// Per-eye vertical resolution in pixels (`0` when unknown).
    pub eye_height: u32,
    /// Refresh rate of the stream.
    pub hz: u32,
    /// Encoder target.
    pub bitrate_mbps: f64,
    /// Measured effective live video bitrate (`None` on older servers).
    pub effective_bitrate_mbps: Option<f64>,
    /// A VR application is connected; otherwise the desktop is sent.
    pub game: bool,
    /// Frames per second the application delivers.
    pub game_fps: f64,
    /// Frames per second the headset synthesizes (SSW).
    pub ssw_fps: f64,
    /// The headset can synthesize and is being sent motion.
    pub ssw_active: bool,
    /// Seconds since the server started.
    pub uptime_s: u64,
    /// Render/Vulkan stage p50 latency in milliseconds (`None` when unknown or older server).
    pub render_ms: Option<f64>,
    /// Hardware video encode stage p50 latency in milliseconds (`None` when unknown or older server).
    pub encode_ms: Option<f64>,
    /// Network round-trip time in milliseconds (`None` when unknown or older server).
    pub network_rtt_ms: Option<f64>,
    /// Headset decode + display conversion stage p50 latency in milliseconds (`None` when unknown).
    pub decode_ms: Option<f64>,
    /// Total end-to-end latency p50 in milliseconds (`None` when unknown or older server).
    pub total_ms: Option<f64>,
    /// Cumulative dropped frames (`0` on older servers).
    pub dropped_frames: u64,
    /// Headset battery percentage (`0..=100`, `None` when unknown or older server).
    pub battery_pct: Option<u8>,
    /// Whether the headset battery is currently charging (`None` when unknown).
    pub battery_charging: Option<bool>,
    /// Active desktop capture backend (`None` on older servers that omit it).
    pub capture_method: Option<CaptureMethod>,
}

/// The frames of one second, split by origin: they always add up to the refresh rate.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Frames {
    /// Delivered by the game.
    pub game: u32,
    /// Synthesized by the headset.
    pub ssw: u32,
    /// Refreshes that repeated the last frame.
    pub repeated: u32,
}

impl VideoInfo {
    /// Reads the server's line. `None` without the stream part.
    pub fn from_status(value: &Value) -> Option<Self> {
        let stream = value.get("stream")?;
        let number = |key: &str| stream.get(key).and_then(Value::as_f64).unwrap_or(0.0);
        let opt_number = |key: &str| {
            stream
                .get(key)
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && *v >= 0.0)
        };
        let flag = |key: &str| stream.get(key).and_then(Value::as_bool).unwrap_or(false);
        let u32_of = |key: &str| {
            stream
                .get(key)
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
        };
        let eye_width = u32_of("eye_width").or_else(|| u32_of("width")).unwrap_or(0);
        let eye_height = u32_of("eye_height")
            .or_else(|| u32_of("height"))
            .unwrap_or(0);
        let battery_pct = stream
            .get("battery_pct")
            .and_then(Value::as_u64)
            .and_then(|v| u8::try_from(v).ok())
            .filter(|&v| v <= 100);
        let battery_charging =
            battery_pct.and_then(|_| stream.get("battery_charging").and_then(Value::as_bool));
        let capture_method = stream
            .str_at("capture_method")
            .or_else(|| {
                value
                    .get("desktop")
                    .and_then(|desktop| desktop.str_at("capture_method"))
            })
            .and_then(CaptureMethod::from_wire);
        Some(Self {
            codec: stream.str_at("codec").unwrap_or_default().to_owned(),
            color_bits: whole(number("color_bits")),
            eye_width,
            eye_height,
            hz: whole(number("fps")),
            bitrate_mbps: number("bitrate_mbps"),
            effective_bitrate_mbps: opt_number("effective_bitrate_mbps"),
            game: flag("game"),
            game_fps: number("game_fps"),
            ssw_fps: number("ssw_fps"),
            ssw_active: flag("ssw_active"),
            uptime_s: value.get("uptime_s").and_then(Value::as_u64).unwrap_or(0),
            render_ms: opt_number("render_ms"),
            encode_ms: opt_number("encode_ms"),
            network_rtt_ms: opt_number("network_rtt_ms"),
            decode_ms: opt_number("decode_ms"),
            total_ms: opt_number("total_ms"),
            dropped_frames: stream
                .get("dropped_frames")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            battery_pct,
            battery_charging,
            capture_method,
        })
    }

    /// The JSON object the daemon passes on.
    pub fn to_json(&self) -> String {
        let finite = |value: f64| if value.is_finite() { value } else { 0.0 };
        let opt_f64 = |value: Option<f64>| match value {
            Some(v) if v.is_finite() && v >= 0.0 => format!("{v:.1}"),
            _ => "null".to_owned(),
        };
        let opt_u8 =
            |value: Option<u8>| value.map_or_else(|| "null".to_owned(), |v| v.min(100).to_string());
        let opt_bool =
            |value: Option<bool>| value.map_or_else(|| "null".to_owned(), |b| b.to_string());
        let opt_capture = self
            .capture_method
            .map_or_else(|| "null".to_owned(), |m| quote(m.as_str()));
        format!(
            "{{\"uptime_s\":{},\"stream\":{{\"codec\":{},\"color_bits\":{},\"eye_width\":{},\"eye_height\":{},\"fps\":{},\"bitrate_mbps\":{:.1},\"effective_bitrate_mbps\":{},\"game\":{},\"game_fps\":{:.1},\"ssw_fps\":{:.1},\"ssw_active\":{},\"render_ms\":{},\"encode_ms\":{},\"network_rtt_ms\":{},\"decode_ms\":{},\"total_ms\":{},\"dropped_frames\":{},\"battery_pct\":{},\"battery_charging\":{},\"capture_method\":{}}}}}",
            self.uptime_s,
            quote(&self.codec),
            self.color_bits,
            self.eye_width,
            self.eye_height,
            self.hz,
            finite(self.bitrate_mbps),
            opt_f64(self.effective_bitrate_mbps),
            self.game,
            finite(self.game_fps),
            finite(self.ssw_fps),
            self.ssw_active,
            opt_f64(self.render_ms),
            opt_f64(self.encode_ms),
            opt_f64(self.network_rtt_ms),
            opt_f64(self.decode_ms),
            opt_f64(self.total_ms),
            self.dropped_frames,
            opt_u8(self.battery_pct),
            opt_bool(self.battery_charging),
            opt_capture,
        )
    }

    /// Active per-eye resolution, if reported.
    pub const fn resolution(&self) -> Option<(u32, u32)> {
        if self.eye_width > 0 && self.eye_height > 0 {
            Some((self.eye_width, self.eye_height))
        } else {
            None
        }
    }

    /// Frame budget in milliseconds (`1000 / hz`), or `0.0` if `hz == 0`.
    pub fn frame_budget_ms(&self) -> f64 {
        if self.hz > 0 {
            1_000.0 / f64::from(self.hz)
        } else {
            0.0
        }
    }

    /// Best-effort total latency in ms (explicit `total_ms`, or sum of reported stages).
    pub fn stage_total_ms(&self) -> Option<f64> {
        if let Some(total) = self.total_ms {
            return Some(total);
        }
        let any = self.render_ms.is_some()
            || self.encode_ms.is_some()
            || self.network_rtt_ms.is_some()
            || self.decode_ms.is_some();
        any.then(|| {
            self.render_ms.unwrap_or(0.0)
                + self.encode_ms.unwrap_or(0.0)
                + self.network_rtt_ms.unwrap_or(0.0)
                + self.decode_ms.unwrap_or(0.0)
        })
    }

    /// Who delivers each of the `hz` refreshes of a second. The two counters are measured apart
    /// (one on each device), so the game's is trusted first and the rest must fit.
    pub fn frames(&self) -> Frames {
        let game = whole(self.game_fps).min(self.hz);
        let ssw = whole(self.ssw_fps).min(self.hz - game);
        Frames {
            game,
            ssw,
            repeated: self.hz - game - ssw,
        }
    }
}

fn whole(value: f64) -> u32 {
    value.round().clamp(0.0, 1_000.0) as u32
}

/// How a change to a setting takes effect.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Apply {
    /// At once.
    Live,
    /// At once, and the video restarts for a moment.
    Stream,
    /// The next time the server starts.
    Launch,
}

/// One server setting, as text in `server.conf` syntax.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Setting {
    /// Name in `server.conf`.
    pub name: String,
    /// Current value.
    pub value: String,
    /// When a change takes effect.
    pub apply: Apply,
}

/// The server's settings.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Settings {
    /// They come from a running server, so a change is applied at once.
    pub live: bool,
    /// Every setting the server knows.
    pub list: Vec<Setting>,
}

impl Settings {
    /// Reads the server's line (or the daemon's, which carries the same list).
    pub fn from_json(value: &Value, live: bool) -> Option<Self> {
        let list = value
            .get("settings")?
            .as_array()?
            .iter()
            .filter_map(|item| {
                Some(Setting {
                    name: item.str_at("name")?.to_owned(),
                    value: item.str_at("value")?.to_owned(),
                    apply: match item.str_at("apply") {
                        Some("live") => Apply::Live,
                        Some("stream") => Apply::Stream,
                        _ => Apply::Launch,
                    },
                })
            })
            .collect();
        Some(Self { live, list })
    }

    /// The list as JSON, without the ranges the window does not use.
    pub fn list_json(&self) -> String {
        let items: Vec<String> = self
            .list
            .iter()
            .map(|s| {
                let apply = match s.apply {
                    Apply::Live => "live",
                    Apply::Stream => "stream",
                    Apply::Launch => "launch",
                };
                format!(
                    "{{\"name\":{},\"value\":{},\"apply\":\"{apply}\"}}",
                    quote(&s.name),
                    quote(&s.value)
                )
            })
            .collect();
        format!("[{}]", items.join(","))
    }

    /// The value of `name`.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.list
            .iter()
            .find(|s| s.name == name)
            .map(|s| s.value.as_str())
    }

    /// Changes the copy the window keeps, so a control answers at once.
    pub fn set(&mut self, name: &str, value: &str) {
        if let Some(setting) = self.list.iter_mut().find(|s| s.name == name) {
            value.clone_into(&mut setting.value);
        }
    }
}

/// Whether `name` and `value` can go on a command line of the server as they are.
pub fn plain_setting(name: &str, value: &str) -> bool {
    let name_ok = !name.is_empty()
        && name.len() <= 40
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    let value_ok = !value.is_empty()
        && value.len() <= 40
        && !value.starts_with('-')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':'));
    name_ok && value_ok
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A line as `snail-server ctl status --json` prints it.
    const STATUS: &str = r#"{"event":"status","protocol":1,"pid":9,"uptime_s":2520,"ready":null,"headset":{"name":"Quest 3"},"desktop":null,"stream":{"codec":"hevc","eye_width":1600,"eye_height":1792,"fps":72,"bitrate_mbps":65.0,"abr":true,"settings_revision":3,"game":true,"game_fps":70.2,"ssw_fps":1.9,"ssw_mode":"auto","ssw_active":true}}"#;

    #[test]
    fn the_video_numbers_survive_both_hops() {
        let video = VideoInfo::from_status(&Value::parse(STATUS).unwrap()).unwrap();
        assert_eq!((video.codec.as_str(), video.hz), ("hevc", 72));
        assert_eq!(video.resolution(), Some((1600, 1792)));
        assert_eq!(video.uptime_s, 2520);
        assert!(video.game && video.ssw_active);
        // Older servers omit per-stage latency, live bitrate, drops, and battery.
        assert_eq!(video.effective_bitrate_mbps, None);
        assert_eq!(video.render_ms, None);
        assert_eq!(video.encode_ms, None);
        assert_eq!(video.network_rtt_ms, None);
        assert_eq!(video.decode_ms, None);
        assert_eq!(video.total_ms, None);
        assert_eq!(video.dropped_frames, 0);
        assert_eq!(video.battery_pct, None);
        assert_eq!(video.battery_charging, None);
        assert_eq!(video.capture_method, None);
        let again = VideoInfo::from_status(&Value::parse(&video.to_json()).unwrap()).unwrap();
        assert_eq!(again, video);
        assert!(VideoInfo::from_status(&Value::parse("{}").unwrap()).is_none());
    }

    #[test]
    fn per_stage_perf_telemetry_survives_both_hops() {
        let full = r#"{"event":"status","protocol":1,"pid":9,"uptime_s":900,"stream":{"codec":"hevc","eye_width":1600,"eye_height":1792,"fps":90,"bitrate_mbps":70.0,"effective_bitrate_mbps":62.4,"game":true,"game_fps":89.5,"ssw_fps":0.5,"ssw_active":true,"render_ms":4.2,"encode_ms":2.6,"network_rtt_ms":3.1,"decode_ms":3.8,"total_ms":13.7,"dropped_frames":3,"battery_pct":84,"battery_charging":true,"capture_method":"portal_pipewire"}}"#;
        let video = VideoInfo::from_status(&Value::parse(full).unwrap()).unwrap();
        assert_eq!(video.resolution(), Some((1600, 1792)));
        assert_eq!(video.effective_bitrate_mbps, Some(62.4));
        assert_eq!(video.render_ms, Some(4.2));
        assert_eq!(video.encode_ms, Some(2.6));
        assert_eq!(video.network_rtt_ms, Some(3.1));
        assert_eq!(video.decode_ms, Some(3.8));
        assert_eq!(video.total_ms, Some(13.7));
        assert_eq!(video.dropped_frames, 3);
        assert_eq!(video.battery_pct, Some(84));
        assert_eq!(video.battery_charging, Some(true));
        assert_eq!(video.capture_method, Some(CaptureMethod::PortalPipeWire));
        assert!((video.frame_budget_ms() - 11.111).abs() < 0.01);
        let again = VideoInfo::from_status(&Value::parse(&video.to_json()).unwrap()).unwrap();
        assert_eq!(again, video);
    }

    #[test]
    fn capture_method_parses_stream_desktop_and_legacy_json() {
        for (raw, expected) in [
            ("kms", Some(CaptureMethod::Kms)),
            ("portal_pipewire", Some(CaptureMethod::PortalPipeWire)),
            ("none", Some(CaptureMethod::None)),
            ("future_backend", None),
        ] {
            let line = format!(
                r#"{{"uptime_s":10,"stream":{{"codec":"hevc","fps":72,"bitrate_mbps":50.0,"capture_method":"{raw}"}}}}"#
            );
            let parsed = VideoInfo::from_status(&Value::parse(&line).unwrap()).unwrap();
            assert_eq!(parsed.capture_method, expected, "{raw}");
            let round = VideoInfo::from_status(&Value::parse(&parsed.to_json()).unwrap()).unwrap();
            assert_eq!(round.capture_method, expected, "{raw}");
        }
        // Fallback to desktop.capture_method when stream omits it.
        let desktop_only = r#"{"uptime_s":10,"desktop":{"active":true,"output":"DP-1","outputs":["DP-1"],"capture_method":"kms"},"stream":{"codec":"hevc","fps":72,"bitrate_mbps":50.0}}"#;
        let parsed = VideoInfo::from_status(&Value::parse(desktop_only).unwrap()).unwrap();
        assert_eq!(parsed.capture_method, Some(CaptureMethod::Kms));
    }

    #[test]
    fn the_frames_of_a_second_always_add_up_to_the_refresh_rate() {
        let split = |game: f64, ssw: f64| {
            let frames = VideoInfo {
                hz: 72,
                game_fps: game,
                ssw_fps: ssw,
                ..VideoInfo::default()
            }
            .frames();
            assert_eq!(frames.game + frames.ssw + frames.repeated, 72);
            (frames.game, frames.ssw, frames.repeated)
        };
        assert_eq!(split(70.2, 1.9), (70, 2, 0));
        assert_eq!(split(70.0, 0.0), (70, 0, 2), "SSW off: the rest repeats");
        assert_eq!(split(36.1, 35.8), (36, 36, 0));
        assert_eq!(split(73.4, 3.0), (72, 0, 0), "the counters may overlap");
        assert_eq!(split(0.0, 0.0), (0, 0, 72));
    }

    #[test]
    fn settings_are_read_changed_and_passed_on() {
        let line = r#"{"event":"settings","revision":3,"settings":[{"name":"ssw_mode","value":"auto","apply":"live","options":["off","auto"]},{"name":"refresh_hz","value":"72","apply":"stream","min":"60","max":"120"},{"name":"broken"}]}"#;
        let mut settings = Settings::from_json(&Value::parse(line).unwrap(), true).unwrap();
        assert_eq!(settings.list.len(), 2);
        assert_eq!(settings.get("ssw_mode"), Some("auto"));
        assert_eq!(settings.list[1].apply, Apply::Stream);
        settings.set("ssw_mode", "off");
        settings.set("unknown", "1");
        assert_eq!(settings.get("ssw_mode"), Some("off"));
        let passed = format!("{{\"settings\":{}}}", settings.list_json());
        assert_eq!(
            Settings::from_json(&Value::parse(&passed).unwrap(), true).unwrap(),
            settings
        );
    }

    #[test]
    fn only_plain_words_reach_the_servers_command_line() {
        assert!(plain_setting("ssw_mode", "locked-half"));
        assert!(plain_setting("bitrate_mbps", "37.5"));
        assert!(plain_setting("spectator_view", "16:9"));
        for (name, value) in [
            ("", "1"),
            ("ssw_mode", ""),
            ("ssw_mode", "--config"),
            ("ssw mode", "auto"),
            ("ssw_mode", "a b"),
            ("ssw_mode", "a\nquit"),
            ("--json", "1"),
        ] {
            assert!(!plain_setting(name, value), "{name:?}={value:?}");
        }
    }
}

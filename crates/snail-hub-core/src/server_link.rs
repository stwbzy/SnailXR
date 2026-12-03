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

/// What the server is sending right now (`ctl status --json`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VideoInfo {
    /// `hevc` or `avc`, as the server names it.
    pub codec: String,
    /// Refresh rate of the stream.
    pub hz: u32,
    /// Encoder target.
    pub bitrate_mbps: f64,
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
        let flag = |key: &str| stream.get(key).and_then(Value::as_bool).unwrap_or(false);
        Some(Self {
            codec: stream.str_at("codec").unwrap_or_default().to_owned(),
            hz: whole(number("fps")),
            bitrate_mbps: number("bitrate_mbps"),
            game: flag("game"),
            game_fps: number("game_fps"),
            ssw_fps: number("ssw_fps"),
            ssw_active: flag("ssw_active"),
            uptime_s: value.get("uptime_s").and_then(Value::as_u64).unwrap_or(0),
        })
    }

    /// The JSON object the daemon passes on.
    pub fn to_json(&self) -> String {
        let finite = |value: f64| if value.is_finite() { value } else { 0.0 };
        format!(
            "{{\"uptime_s\":{},\"stream\":{{\"codec\":{},\"fps\":{},\"bitrate_mbps\":{:.1},\
             \"game\":{},\"game_fps\":{:.1},\"ssw_fps\":{:.1},\"ssw_active\":{}}}}}",
            self.uptime_s,
            quote(&self.codec),
            self.hz,
            finite(self.bitrate_mbps),
            self.game,
            finite(self.game_fps),
            finite(self.ssw_fps),
            self.ssw_active
        )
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
        assert_eq!(video.uptime_s, 2520);
        assert!(video.game && video.ssw_active);
        let again = VideoInfo::from_status(&Value::parse(&video.to_json()).unwrap()).unwrap();
        assert_eq!(again, video);
        assert!(VideoInfo::from_status(&Value::parse("{}").unwrap()).is_none());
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

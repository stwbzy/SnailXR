//! The hub daemon: the supervisor in a process of its own, so closing the window leaves the
//! server running (owner decision, plan §9.5) and reopening the app re-attaches to it.
//!
//! The window and the headless CLI are both clients of one local socket,
//! `$XDG_RUNTIME_DIR/snailxr/hub.sock` (directory `0700`, so only this user can talk to it).
//! A request is one line, the reply one line of JSON, then the connection closes:
//!
//! | request | what it does |
//! | --- | --- |
//! | `ping` | answers `{"ok":true}` |
//! | `status` | [`DaemonStatus`]: state, processes, headset, monitors, pairing code |
//! | `log <since>` | log lines newer than that sequence number |
//! | `start` / `stop` | wants the server running / stopped (the daemon stays) |
//! | `quit` | stops everything and exits the daemon |
//! | `pairings list` / `forget <id>` / `reset` | headsets the PC accepts |
//! | `settings` | the server's settings: from it when it runs, from its file when not |
//! | `set <name> <value>` | changes one: applied at once when the server runs, and saved |
//!
//! What the server is doing comes from its own events socket (`snail-server serve
//! --events-socket`, F2), read by a thread here; nothing is scraped from the text log. The same
//! thread asks for the live video numbers, only while a window is looking.
//!
//! While the server is wanted, another thread keeps the USB link of a plugged Quest ready
//! ([`crate::usb`]).
//!
//! The daemon never uses `sudo` and opens no network port.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::clock;
use crate::json::{quote, quote_opt, Value};
use crate::logfile::RotatingLog;
use crate::paths::Paths;
use crate::preflight;
use crate::server_link::{self, CaptureMethod, Settings, VideoInfo};
use crate::signal;
use crate::store::HubConfig;
use crate::supervisor::{
    standard_specs, Event, LogLine, Policy, RunOptions, State, Stream, Supervisor,
};
use crate::system::RealSystem;
use crate::usb::{self, UsbInfo};

/// Longest request line accepted.
const MAX_REQUEST: u64 = 512;
/// Log lines the daemon keeps for the window.
const LOG_KEPT: usize = 2000;
/// Log lines sent in one reply.
const LOG_PER_REPLY: usize = 600;
/// How long a client may take to send its request or read the reply.
const IO_TIMEOUT: Duration = Duration::from_secs(2);
/// How often the server is asked for the live video numbers.
const VIDEO_EVERY: Duration = Duration::from_millis(900);
/// Nobody asked for the status in this long: stop asking the server too.
const WATCHED_FOR: Duration = Duration::from_secs(4);
/// How often the USB cable is looked at while waiting for a ready link.
const USB_EVERY: Duration = Duration::from_secs(2);
/// Once `adb reverse` is already ready, recheck more gently so we do not poke
/// `adbd` every 2 s during an active USB stream.
const USB_READY_EVERY: Duration = Duration::from_secs(6);

// ---------------------------------------------------------------- what the server reports

/// The server finished starting (`ready` event).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadyInfo {
    /// Name the PC shows to headsets.
    pub name: Option<String>,
    /// LAN address headsets use.
    pub ip: Option<String>,
    /// Control address (`ip:port`).
    pub control: String,
    /// Realtime address.
    pub realtime: String,
    /// Discovery port, when the beacon is on.
    pub discovery: Option<u16>,
}

/// A pairing code that is still valid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingInfo {
    /// The four digits to type in the headset.
    pub code: String,
    /// The headset that asked.
    pub headset: String,
    /// Milliseconds left.
    pub expires_in_ms: u64,
}

/// How the last pairing attempt ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingOutcome {
    /// `paired`, `authenticated`, `wrong_code`, `locked` or `disabled`.
    pub result: String,
    /// The headset.
    pub headset: String,
    /// Tries left after a wrong code.
    pub attempts_left: Option<u64>,
    /// Seconds until a locked headset may try again.
    pub retry_after_s: Option<u64>,
}

/// The monitors the capture helper (or portal fallback) offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopInfo {
    /// A monitor is being captured.
    pub active: bool,
    /// Which one.
    pub output: Option<String>,
    /// Every monitor on offer.
    pub outputs: Vec<String>,
    /// Active desktop capture backend (`kms`, `portal_pipewire`, `none`), if reported.
    pub capture_method: Option<CaptureMethod>,
}

/// Something the user may want to fix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Warning {
    /// Stable code.
    pub code: String,
    /// Text for people.
    pub text: String,
}

/// What the running server last said, folded from its events.
#[derive(Clone, Debug, Default)]
pub struct Live {
    ready: Option<ReadyInfo>,
    headset: Option<String>,
    pairing: Option<(String, String, Instant)>,
    outcome: Option<PairingOutcome>,
    desktop: Option<DesktopInfo>,
    warnings: Vec<Warning>,
    stopping: Option<String>,
    connected: bool,
    video: Option<VideoInfo>,
    /// Last time a client asked for the status.
    watched: Option<Instant>,
}

impl Live {
    /// Folds one event line of the server into the state. Unknown events are ignored, so a
    /// newer server never breaks an older app.
    pub fn apply(&mut self, event: &Value, now: Instant) {
        let text = |key: &str| event.str_at(key).map(str::to_owned);
        match event.str_at("event") {
            Some("ready") => {
                self.stopping = None;
                self.ready = Some(ReadyInfo {
                    name: text("name"),
                    ip: text("ip"),
                    control: text("control").unwrap_or_default(),
                    realtime: text("realtime").unwrap_or_default(),
                    discovery: event
                        .get("discovery")
                        .and_then(Value::as_u64)
                        .and_then(|p| u16::try_from(p).ok()),
                });
            }
            Some("headset") => {
                self.headset = (event.str_at("state") == Some("connected"))
                    .then(|| text("name").unwrap_or_default());
            }
            Some("pairing_code") => {
                if let Some(code) = text("code") {
                    let wait = event.get("expires_ms").and_then(Value::as_u64).unwrap_or(0);
                    self.pairing = Some((
                        code,
                        text("headset").unwrap_or_default(),
                        now.checked_add(Duration::from_millis(wait.min(3_600_000)))
                            .unwrap_or(now),
                    ));
                }
            }
            Some("pairing_result") => {
                let result = text("result").unwrap_or_default();
                if matches!(result.as_str(), "paired" | "authenticated") {
                    self.pairing = None;
                }
                self.outcome = Some(PairingOutcome {
                    result,
                    headset: text("headset").unwrap_or_default(),
                    attempts_left: event.get("attempts_left").and_then(Value::as_u64),
                    retry_after_s: event.get("retry_after_s").and_then(Value::as_u64),
                });
            }
            Some("desktop") => {
                self.desktop = Some(DesktopInfo {
                    active: event
                        .get("active")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    output: text("output"),
                    outputs: event
                        .get("outputs")
                        .and_then(Value::as_array)
                        .map(|list| {
                            list.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_owned)
                                .collect()
                        })
                        .unwrap_or_default(),
                    capture_method: event
                        .str_at("capture_method")
                        .and_then(CaptureMethod::from_wire),
                });
            }
            Some("warning") => {
                let code = text("code").unwrap_or_default();
                self.warnings.retain(|w| w.code != code);
                if self.warnings.len() < 8 {
                    self.warnings.push(Warning {
                        code,
                        text: text("text").unwrap_or_default(),
                    });
                }
            }
            Some("stopping") => self.stopping = text("reason"),
            _ => {}
        }
    }

    /// Forgets everything: the server went away.
    pub fn clear(&mut self) {
        *self = Self {
            watched: self.watched,
            ..Self::default()
        };
    }
}

// ---------------------------------------------------------------- the status the window reads

/// Everything the window shows about the daemon, in one reply.
#[derive(Clone, Debug, PartialEq)]
pub struct DaemonStatus {
    /// Process id of the daemon.
    pub daemon_pid: u32,
    /// Version of the hub.
    pub version: String,
    /// `stopped`, `starting`, `running`, `degraded`, `stopping` or `failed`.
    pub state: String,
    /// Why, for `degraded` and `failed`.
    pub reason: Option<String>,
    /// The daemon is meant to be running the server.
    pub wanted: bool,
    /// Process id of `snail-server`.
    pub server_pid: Option<u32>,
    /// Process id of `snail-capture`.
    pub capture_pid: Option<u32>,
    /// Another server (not this daemon's) already listens on the control port.
    pub foreign_server: bool,
    /// The events channel of the server is connected.
    pub events: bool,
    /// What the server said it is.
    pub ready: Option<ReadyInfo>,
    /// Name of the connected headset.
    pub headset: Option<String>,
    /// A pairing code that is still valid.
    pub pairing: Option<PairingInfo>,
    /// How the last pairing attempt ended.
    pub outcome: Option<PairingOutcome>,
    /// Monitors.
    pub desktop: Option<DesktopInfo>,
    /// What is being sent, when the server says so.
    pub video: Option<VideoInfo>,
    /// A headset on a USB cable.
    pub usb: Option<UsbInfo>,
    /// Things to fix.
    pub warnings: Vec<Warning>,
    /// Sequence number of the newest log line.
    pub log_end: u64,
}

fn opt_u(value: Option<u64>) -> String {
    value.map_or_else(|| "null".to_owned(), |n| n.to_string())
}

impl DaemonStatus {
    /// The JSON the daemon sends.
    pub fn to_json(&self) -> String {
        let ready = self.ready.as_ref().map_or_else(
            || "null".to_owned(),
            |r| {
                format!(
                    "{{\"name\":{},\"ip\":{},\"control\":{},\"realtime\":{},\"discovery\":{}}}",
                    quote_opt(r.name.as_deref()),
                    quote_opt(r.ip.as_deref()),
                    quote(&r.control),
                    quote(&r.realtime),
                    opt_u(r.discovery.map(u64::from)),
                )
            },
        );
        let pairing = self.pairing.as_ref().map_or_else(
            || "null".to_owned(),
            |p| {
                format!(
                    "{{\"code\":{},\"headset\":{},\"expires_in_ms\":{}}}",
                    quote(&p.code),
                    quote(&p.headset),
                    p.expires_in_ms
                )
            },
        );
        let outcome = self.outcome.as_ref().map_or_else(
            || "null".to_owned(),
            |o| {
                format!(
                    "{{\"result\":{},\"headset\":{},\"attempts_left\":{},\"retry_after_s\":{}}}",
                    quote(&o.result),
                    quote(&o.headset),
                    opt_u(o.attempts_left),
                    opt_u(o.retry_after_s)
                )
            },
        );
        let desktop = self.desktop.as_ref().map_or_else(
            || "null".to_owned(),
            |d| {
                format!(
                    "{{\"active\":{},\"output\":{},\"outputs\":[{}],\"capture_method\":{}}}",
                    d.active,
                    quote_opt(d.output.as_deref()),
                    d.outputs
                        .iter()
                        .map(|o| quote(o))
                        .collect::<Vec<_>>()
                        .join(","),
                    quote_opt(d.capture_method.map(CaptureMethod::as_str)),
                )
            },
        );
        let video = self
            .video
            .as_ref()
            .map_or_else(|| "null".to_owned(), VideoInfo::to_json);
        let usb = self
            .usb
            .as_ref()
            .map_or_else(|| "null".to_owned(), UsbInfo::to_json);
        let warnings = self
            .warnings
            .iter()
            .map(|w| {
                format!(
                    "{{\"code\":{},\"text\":{}}}",
                    quote(&w.code),
                    quote(&w.text)
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "{{\"ok\":true,\"daemon_pid\":{},\"version\":{},\"state\":{},\"reason\":{},\
             \"wanted\":{},\"server_pid\":{},\"capture_pid\":{},\"foreign_server\":{},\
             \"events\":{},\"ready\":{ready},\"headset\":{},\"pairing\":{pairing},\
             \"outcome\":{outcome},\"desktop\":{desktop},\"video\":{video},\"usb\":{usb},\
             \"warnings\":[{warnings}],\"log_end\":{}}}",
            self.daemon_pid,
            quote(&self.version),
            quote(&self.state),
            quote_opt(self.reason.as_deref()),
            self.wanted,
            opt_u(self.server_pid.map(u64::from)),
            opt_u(self.capture_pid.map(u64::from)),
            self.foreign_server,
            self.events,
            quote_opt(self.headset.as_deref()),
            self.log_end,
        )
    }

    /// Reads what [`to_json`](Self::to_json) wrote.
    pub fn from_json(value: &Value) -> Result<Self, String> {
        let text = |v: &Value, key: &str| v.str_at(key).map(str::to_owned);
        let number = |v: &Value, key: &str| v.get(key).and_then(Value::as_u64);
        let flag = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        let object = |key: &str| value.get(key).filter(|v| !v.is_null());
        Ok(Self {
            daemon_pid: number(value, "daemon_pid")
                .and_then(|n| u32::try_from(n).ok())
                .ok_or("status without daemon_pid")?,
            version: text(value, "version").unwrap_or_default(),
            state: text(value, "state").ok_or("status without state")?,
            reason: text(value, "reason"),
            wanted: flag("wanted"),
            server_pid: number(value, "server_pid").and_then(|n| u32::try_from(n).ok()),
            capture_pid: number(value, "capture_pid").and_then(|n| u32::try_from(n).ok()),
            foreign_server: flag("foreign_server"),
            events: flag("events"),
            ready: object("ready").map(|r| ReadyInfo {
                name: text(r, "name"),
                ip: text(r, "ip"),
                control: text(r, "control").unwrap_or_default(),
                realtime: text(r, "realtime").unwrap_or_default(),
                discovery: number(r, "discovery").and_then(|p| u16::try_from(p).ok()),
            }),
            headset: text(value, "headset"),
            pairing: object("pairing").map(|p| PairingInfo {
                code: text(p, "code").unwrap_or_default(),
                headset: text(p, "headset").unwrap_or_default(),
                expires_in_ms: number(p, "expires_in_ms").unwrap_or(0),
            }),
            outcome: object("outcome").map(|o| PairingOutcome {
                result: text(o, "result").unwrap_or_default(),
                headset: text(o, "headset").unwrap_or_default(),
                attempts_left: number(o, "attempts_left"),
                retry_after_s: number(o, "retry_after_s"),
            }),
            desktop: object("desktop").map(|d| DesktopInfo {
                active: d.get("active").and_then(Value::as_bool).unwrap_or(false),
                output: text(d, "output"),
                outputs: d
                    .get("outputs")
                    .and_then(Value::as_array)
                    .map(|l| {
                        l.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default(),
                capture_method: d
                    .str_at("capture_method")
                    .and_then(CaptureMethod::from_wire),
            }),
            video: object("video").and_then(VideoInfo::from_status),
            usb: object("usb").and_then(UsbInfo::from_json),
            warnings: value
                .get("warnings")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .map(|w| Warning {
                            code: text(w, "code").unwrap_or_default(),
                            text: text(w, "text").unwrap_or_default(),
                        })
                        .collect()
                })
                .unwrap_or_default(),
            log_end: number(value, "log_end").unwrap_or(0),
        })
    }

    /// A few plain lines, for `snailxr-hub-cli ctl status` and the copied report. The pairing
    /// code is left out on purpose: a report gets pasted into issues.
    pub fn to_text(&self) -> String {
        let mut out = format!("state: {}", self.state);
        if let Some(reason) = &self.reason {
            out += &format!(" ({reason})");
        }
        out += &format!("\ndaemon: pid {} v{}", self.daemon_pid, self.version);
        for (label, pid) in [("server", self.server_pid), ("capture", self.capture_pid)] {
            out += &match pid {
                Some(pid) => format!("\n{label}: pid {pid}"),
                None => format!("\n{label}: not running"),
            };
        }
        if self.foreign_server {
            out += "\nanother server already listens on the control port";
        }
        if let Some(ready) = &self.ready {
            out += &format!(
                "\nname: {}  address: {}",
                ready.name.as_deref().unwrap_or("-"),
                ready.ip.as_deref().unwrap_or("-")
            );
        }
        out += &format!("\nheadset: {}", self.headset.as_deref().unwrap_or("none"));
        if let Some(usb) = &self.usb {
            out += &format!("\nusb: {}", usb.summary());
        }
        if let Some(desktop) = &self.desktop {
            let method = desktop
                .capture_method
                .or_else(|| self.video.as_ref().and_then(|v| v.capture_method))
                .map(|m| format!(" ({})", m.as_str()))
                .unwrap_or_default();
            out += &format!(
                "\ndesktop: {} of {}{method}",
                desktop.output.as_deref().unwrap_or("none"),
                desktop.outputs.join(", ")
            );
        }
        if let Some(video) = &self.video {
            let frames = video.frames();
            out += &format!(
                "\nvideo: {} at {} Hz, {:.0} Mbps",
                video.codec, video.hz, video.bitrate_mbps
            );
            if video.game {
                out += &format!(
                    "\nframes per second: {} from the game, {} from SSW, {} repeated",
                    frames.game, frames.ssw, frames.repeated
                );
            }
        }
        for warning in &self.warnings {
            out += &format!("\nwarning {}: {}", warning.code, warning.text);
        }
        out.push('\n');
        out
    }
}

/// One log line with its sequence number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogEntry {
    /// Grows by one per line, for the life of the daemon.
    pub seq: u64,
    /// Local time of day, `HH:MM:SS`.
    pub time: String,
    /// `capture`, `server` or `hub`.
    pub source: String,
    /// `out`, `err` or `hub`.
    pub stream: String,
    /// The line.
    pub text: String,
}

/// A headset the PC accepts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairedHeadset {
    /// Hex identity (what `forget` takes).
    pub id: String,
    /// Name the headset gave.
    pub name: String,
}

// ---------------------------------------------------------------- places

fn private_dir(dir: &Path) -> Result<(), String> {
    match std::fs::metadata(dir) {
        Ok(meta) => {
            let mine = std::fs::metadata("/proc/self")
                .map_err(|e| e.to_string())?
                .uid();
            if !meta.is_dir() || meta.uid() != mine {
                return Err(format!("{} is not a directory of yours", dir.display()));
            }
            if meta.permissions().mode() & 0o077 != 0 {
                std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
                    .map_err(|e| format!("{}: {e}", dir.display()))?;
            }
        }
        Err(_) => {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| format!("{}: {e}", dir.display()))?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- reading the server's events

/// Asks for the video numbers when a window is looking and it is time.
fn refresh_video(control: &Path, live: &Mutex<Live>, asked: &mut Option<Instant>) {
    let watched = live
        .lock()
        .is_ok_and(|l| l.watched.is_some_and(|at| at.elapsed() < WATCHED_FOR));
    if !watched || asked.is_some_and(|at| at.elapsed() < VIDEO_EVERY) {
        return;
    }
    *asked = Some(Instant::now());
    let video = server_link::ask(control, "status --json")
        .and_then(|line| Value::parse(&line))
        .ok()
        .as_ref()
        .and_then(VideoInfo::from_status);
    if let Ok(mut live) = live.lock() {
        live.video = video;
    }
}

fn events_feed(path: PathBuf, control: PathBuf, live: Arc<Mutex<Live>>, stop: Arc<AtomicBool>) {
    while !stop.load(Ordering::Acquire) {
        if let Ok(stream) = UnixStream::connect(&path) {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(400)));
            if let Ok(mut live) = live.lock() {
                live.clear();
                live.connected = true;
            }
            const MAX_EVENT_LINE: u64 = 1 << 20;
            let mut reader = BufReader::new(stream).take(MAX_EVENT_LINE);
            let mut line = String::new();
            let mut asked = None;
            while !stop.load(Ordering::Acquire) {
                refresh_video(&control, &live, &mut asked);
                match reader.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) if line.ends_with('\n') => {
                        if let Ok(event) = Value::parse(line.trim_end()) {
                            if let Ok(mut live) = live.lock() {
                                live.apply(&event, Instant::now());
                            }
                        }
                        line.clear();
                        reader.set_limit(MAX_EVENT_LINE);
                    }
                    // A partial line: stop if it hits the 1 MiB limit without a newline.
                    Ok(_) => {
                        if reader.limit() == 0 {
                            break;
                        }
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) => {}
                    Err(_) => break,
                }
            }
            if let Ok(mut live) = live.lock() {
                live.clear();
            }
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// What the USB thread knows.
#[derive(Default)]
struct UsbLink {
    wanted: AtomicBool,
    info: Mutex<Option<UsbInfo>>,
}

fn usb_feed(check: fn() -> Option<UsbInfo>, link: Arc<UsbLink>, stop: Arc<AtomicBool>) {
    let mut looked: Option<Instant> = None;
    let mut interval = USB_EVERY;
    while !stop.load(Ordering::Acquire) {
        if !link.wanted.load(Ordering::Acquire) {
            looked = None;
            interval = USB_EVERY;
            if let Ok(mut info) = link.info.lock() {
                *info = None;
            }
        } else if looked.is_none_or(|at| at.elapsed() >= interval) {
            let found = check();
            looked = Some(Instant::now());
            interval = if found
                .as_ref()
                .is_some_and(|info| info.state == crate::usb::UsbState::Ready)
            {
                USB_READY_EVERY
            } else {
                USB_EVERY
            };
            if let Ok(mut info) = link.info.lock() {
                *info = found;
            }
        }
        if !stop.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

// ---------------------------------------------------------------- the daemon

/// How the daemon runs.
#[derive(Clone, Debug)]
pub struct DaemonOptions {
    /// Which processes, and with which arguments.
    pub run: RunOptions,
    /// Timings of the supervisor.
    pub policy: Policy,
    /// Start the server as soon as the daemon is up.
    pub autostart: bool,
    /// Exit after this long with nothing running and nobody asking; `None` = never.
    pub idle_exit: Option<Duration>,
    /// Install SIGINT/SIGTERM handlers (the binary does; tests do not).
    pub handle_signals: bool,
    /// Does another server already listen on the control port? Replaceable so tests never
    /// depend on (or disturb) a real server on this PC.
    pub foreign_check: fn() -> bool,
    /// Prepares the USB link of a plugged headset. Replaceable so tests never run `adb`.
    pub usb_check: fn() -> Option<UsbInfo>,
}

fn real_usb_check() -> Option<UsbInfo> {
    usb::check(&RealSystem)
}

fn real_foreign_check() -> bool {
    preflight::server_listening(&RealSystem)
}

impl Default for DaemonOptions {
    fn default() -> Self {
        Self {
            run: RunOptions::default(),
            policy: Policy::default(),
            autostart: true,
            idle_exit: Some(Duration::from_secs(30 * 60)),
            handle_signals: false,
            foreign_check: real_foreign_check,
            usb_check: real_usb_check,
        }
    }
}

struct Daemon<'a> {
    paths: &'a Paths,
    options: &'a DaemonOptions,
    supervisor: Supervisor,
    live: Arc<Mutex<Live>>,
    usb: Arc<UsbLink>,
    usb_noted: Option<UsbInfo>,
    log: VecDeque<LogEntry>,
    next_seq: u64,
    quit: bool,
    last_request: Instant,
    foreign: bool,
    foreign_checked: Option<Instant>,
}

fn state_parts(state: &State) -> (&'static str, Option<String>) {
    match state {
        State::Stopped => ("stopped", None),
        State::Starting => ("starting", None),
        State::Running => ("running", None),
        State::Degraded { reason } => ("degraded", Some(reason.clone())),
        State::Stopping => ("stopping", None),
        State::Failed { reason } => ("failed", Some(reason.clone())),
    }
}

fn is_hex(text: &str) -> bool {
    !text.is_empty() && text.len() <= 64 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Daemon<'_> {
    fn remember(&mut self, line: &LogLine) {
        let stream = match line.stream {
            Stream::Stdout => "out",
            Stream::Stderr => "err",
            Stream::Hub => "hub",
        };
        self.log.push_back(LogEntry {
            seq: self.next_seq,
            time: clock::time_of_day(std::time::SystemTime::now()),
            source: line.source.clone(),
            stream: stream.into(),
            text: line.text.clone(),
        });
        self.next_seq += 1;
        while self.log.len() > LOG_KEPT {
            self.log.pop_front();
        }
    }

    fn note(&mut self, text: impl Into<String>) {
        self.remember(&LogLine {
            source: "hub".into(),
            stream: Stream::Hub,
            text: text.into(),
            pid: 0,
        });
    }

    fn tick(&mut self) {
        for event in self.supervisor.tick(Instant::now()) {
            if let Event::Log(line) = &event {
                self.remember(line);
            }
        }
        self.usb
            .wanted
            .store(self.supervisor.wanted(), Ordering::Release);
        let usb = self.usb.info.lock().ok().and_then(|info| info.clone());
        if usb != self.usb_noted {
            if let Some(usb) = &usb {
                self.note(format!("USB: {}", usb.summary()));
            } else if self.usb_noted.is_some() && self.supervisor.wanted() {
                self.note("USB: headset unplugged");
            }
            self.usb_noted = usb;
        }
        // Another server on the control port is only worth a look while ours is not running.
        let ours = self.supervisor.server_pid().is_some();
        if ours {
            self.foreign = false;
            self.foreign_checked = None;
        } else if self
            .foreign_checked
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(3))
        {
            self.foreign = !self.options.run.force && (self.options.foreign_check)();
            self.foreign_checked = Some(Instant::now());
        }
    }

    fn status(&self) -> DaemonStatus {
        let (state, reason) = state_parts(self.supervisor.state());
        let now = Instant::now();
        let live = self
            .live
            .lock()
            .map(|mut l| {
                l.watched = Some(now);
                l.clone()
            })
            .unwrap_or_default();
        let stopping = live.stopping.is_some();
        DaemonStatus {
            daemon_pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            state: state.into(),
            reason,
            wanted: self.supervisor.wanted(),
            server_pid: self.supervisor.server_pid(),
            capture_pid: self.supervisor.capture_pid(),
            foreign_server: self.foreign,
            events: live.connected,
            ready: if stopping { None } else { live.ready },
            headset: live.headset,
            pairing: live.pairing.filter(|(_, _, until)| *until > now).map(
                |(code, headset, until)| PairingInfo {
                    code,
                    headset,
                    expires_in_ms: u64::try_from(until.duration_since(now).as_millis())
                        .unwrap_or(u64::MAX),
                },
            ),
            outcome: live.outcome,
            desktop: live.desktop,
            video: live.video,
            usb: self.usb_noted.clone(),
            warnings: live.warnings,
            log_end: self.next_seq.saturating_sub(1),
        }
    }

    fn log_reply(&self, since: u64) -> String {
        let lines: Vec<&LogEntry> = self
            .log
            .iter()
            .filter(|l| l.seq > since)
            .take(LOG_PER_REPLY)
            .collect();
        let end = lines
            .last()
            .map_or(since.min(self.next_seq.saturating_sub(1)), |l| l.seq);
        let body = lines
            .iter()
            .map(|l| {
                format!(
                    "{{\"seq\":{},\"time\":{},\"source\":{},\"stream\":{},\"text\":{}}}",
                    l.seq,
                    quote(&l.time),
                    quote(&l.source),
                    quote(&l.stream),
                    quote(&l.text)
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "{{\"ok\":true,\"end\":{end},\"newest\":{},\"lines\":[{body}]}}",
            self.next_seq.saturating_sub(1)
        )
    }

    fn server_binary(&self) -> PathBuf {
        self.options
            .run
            .server_bin
            .clone()
            .unwrap_or_else(|| self.paths.server_bin())
    }

    /// `snail-server <what> …`: the file work belongs to the server, so it stays the only code
    /// that reads or writes the pairing secrets and `server.conf`.
    fn server_tool(&self, what: &str, args: &[&str]) -> Result<String, String> {
        let output = Command::new(self.server_binary())
            .arg(what)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("cannot run snail-server: {e}"))?;
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if output.status.success() {
            Ok(stdout)
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            Err(stderr
                .lines()
                .next()
                .unwrap_or("the server command failed")
                .trim_start_matches("snail-server error: ")
                .to_owned())
        }
    }

    fn pairings(&self, args: &[&str]) -> Result<String, String> {
        self.server_tool("pairings", args)
    }

    /// Our server runs and talks to us, so its control socket is the one to ask. Another
    /// server on this PC is never asked or changed.
    fn server_answers(&self) -> bool {
        self.supervisor.server_pid().is_some() && self.live.lock().is_ok_and(|l| l.connected)
    }

    fn settings(&self) -> Result<Settings, String> {
        let live = self.server_answers();
        let line = if live {
            server_link::ask(&self.paths.control_socket(), "settings --json")?
        } else {
            self.server_tool("settings", &["--json"])?
        };
        Settings::from_json(&Value::parse(&line)?, live)
            .ok_or_else(|| "this snail-server is too old to list its settings".into())
    }

    /// Applies the change to a running server first: if it refuses, nothing is saved.
    fn set(&mut self, name: &str, value: &str) -> Result<(), String> {
        if !server_link::plain_setting(name, value) {
            return Err("not a setting".into());
        }
        if self.server_answers() {
            server_link::ask(&self.paths.control_socket(), &format!("set {name} {value}"))?;
        }
        self.server_tool("settings", &["set", name, value])?;
        self.note(format!("{name} = {value}"));
        Ok(())
    }

    fn handle(&mut self, request: &str) -> String {
        self.last_request = Instant::now();
        let words: Vec<&str> = request.split_whitespace().collect();
        let fail = |message: &str| format!("{{\"ok\":false,\"error\":{}}}", quote(message));
        const OK: &str = "{\"ok\":true}";
        match words.as_slice() {
            ["ping"] => OK.into(),
            ["status"] => self.status().to_json(),
            ["log"] => self.log_reply(0),
            ["log", since] => since
                .parse::<u64>()
                .map_or_else(|_| fail("log needs a number"), |n| self.log_reply(n)),
            ["start"] => {
                if self.foreign && self.supervisor.server_pid().is_none() {
                    return fail(&format!(
                        "another server already listens on TCP {}; stop it first",
                        crate::CONTROL_PORT
                    ));
                }
                self.note("start requested");
                self.supervisor.start();
                OK.into()
            }
            ["stop"] => {
                self.note("stop requested");
                self.supervisor.stop();
                OK.into()
            }
            ["quit"] => {
                self.note("quit requested");
                self.quit = true;
                OK.into()
            }
            ["pairings", "list"] => match self.pairings(&["list"]) {
                Ok(text) => {
                    let items = text
                        .lines()
                        .filter_map(|line| {
                            let (id, name) = line.split_once("  ")?;
                            is_hex(id).then(|| {
                                format!("{{\"id\":{},\"name\":{}}}", quote(id), quote(name.trim()))
                            })
                        })
                        .collect::<Vec<_>>()
                        .join(",");
                    format!("{{\"ok\":true,\"headsets\":[{items}]}}")
                }
                Err(e) => fail(&e),
            },
            ["pairings", "forget", id] if is_hex(id) => match self.pairings(&["forget", id]) {
                Ok(_) => {
                    self.note(format!("headset {id} forgotten"));
                    OK.into()
                }
                Err(e) => fail(&e),
            },
            ["pairings", "forget", _] => fail("not a headset id"),
            ["pairings", "reset"] => match self.pairings(&["reset"]) {
                Ok(_) => {
                    self.note("every paired headset was removed");
                    OK.into()
                }
                Err(e) => fail(&e),
            },
            ["settings"] => match self.settings() {
                Ok(settings) => format!(
                    "{{\"ok\":true,\"live\":{},\"settings\":{}}}",
                    settings.live,
                    settings.list_json()
                ),
                Err(e) => fail(&e),
            },
            ["set", name, value] => match self.set(name, value) {
                Ok(()) => OK.into(),
                Err(e) => fail(&e),
            },
            _ => fail("unknown request"),
        }
    }

    fn serve_one(&mut self, stream: UnixStream) {
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
        let mut line = String::new();
        let mut reader = BufReader::new((&stream).take(MAX_REQUEST));
        let reply = match reader.read_line(&mut line) {
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                "{\"ok\":false,\"error\":\"request is not text\"}".into()
            }
            Ok(0) | Err(_) => return,
            Ok(_) if !line.ends_with('\n') => {
                "{\"ok\":false,\"error\":\"request too long\"}".into()
            }
            Ok(_) => self.handle(line.trim()),
        };
        let mut stream = &stream;
        let _ = stream.write_all(reply.as_bytes());
        let _ = stream.write_all(b"\n");
    }
}

/// Binds the daemon socket, or says another daemon owns it.
fn bind(paths: &Paths) -> Result<(UnixListener, u64), String> {
    private_dir(&paths.hub_dir())?;
    let socket = paths.hub_socket();
    if UnixStream::connect(&socket).is_ok() {
        return Err("SnailXR Server is already running (its daemon answers)".into());
    }
    if let Ok(meta) = std::fs::symlink_metadata(&socket) {
        if !meta.file_type().is_socket() {
            return Err(format!("{} exists and is not a socket", socket.display()));
        }
        let _ = std::fs::remove_file(&socket);
    }
    let listener = UnixListener::bind(&socket).map_err(|e| format!("{}: {e}", socket.display()))?;
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| e.to_string())?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let inode = std::fs::metadata(&socket).map_err(|e| e.to_string())?.ino();
    Ok((listener, inode))
}

/// Runs the daemon until `quit`, a termination signal or the idle timeout. Returns 0.
///
/// `ready` is called once the socket accepts connections (the CLI prints a line; tests wait
/// on it).
pub fn serve(
    paths: &Paths,
    options: &DaemonOptions,
    ready: impl FnOnce(),
    log: &mut dyn Write,
) -> Result<i32, String> {
    let (listener, inode) = bind(paths)?;
    let socket = paths.hub_socket();
    let (config, problems) = HubConfig::load(&paths.hub_conf());
    for problem in problems {
        let _ = writeln!(log, "[hub] settings: {problem}");
    }
    let mut run = options.run.clone();
    run.events_socket = Some(paths.server_events_socket());
    let (capture, server) = standard_specs(paths, &config, &run);
    let mut supervisor = Supervisor::new(capture, server, options.policy.clone());
    if let Ok(file) = RotatingLog::open(&paths.state, "hub.log", 1 << 20, 3) {
        supervisor = supervisor.with_log_file(file);
    }
    if options.handle_signals {
        signal::install_termination_handlers();
        signal::ignore_hangup();
    }
    let live = Arc::new(Mutex::new(Live::default()));
    let stop_feed = Arc::new(AtomicBool::new(false));
    let feed = {
        let (path, control, live, stop) = (
            paths.server_events_socket(),
            paths.control_socket(),
            live.clone(),
            stop_feed.clone(),
        );
        std::thread::spawn(move || events_feed(path, control, live, stop))
    };
    let usb = Arc::new(UsbLink::default());
    let usb_thread = {
        let (check, link, stop) = (options.usb_check, usb.clone(), stop_feed.clone());
        std::thread::spawn(move || usb_feed(check, link, stop))
    };
    let mut daemon = Daemon {
        paths,
        options,
        supervisor,
        live,
        usb,
        usb_noted: None,
        log: VecDeque::new(),
        next_seq: 1,
        quit: false,
        last_request: Instant::now(),
        foreign: false,
        foreign_checked: None,
    };
    daemon.note(format!("daemon {} started", std::process::id()));
    daemon.tick();
    if options.autostart {
        if daemon.foreign {
            daemon.note(format!(
                "not starting: another server already listens on TCP {}",
                crate::CONTROL_PORT
            ));
        } else {
            daemon.supervisor.start();
        }
    }
    ready();
    loop {
        daemon.tick();
        for _ in 0..8 {
            match listener.accept() {
                Ok((stream, _)) => daemon.serve_one(stream),
                Err(_) => break,
            }
        }
        let idle = matches!(
            daemon.supervisor.state(),
            State::Stopped | State::Failed { .. }
        ) && options
            .idle_exit
            .is_some_and(|limit| daemon.last_request.elapsed() >= limit);
        if daemon.quit || idle || (options.handle_signals && signal::termination_requested()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    let clean = daemon
        .supervisor
        .shutdown_with(Duration::from_secs(10), |event| {
            if let Event::Log(line) = event {
                let _ = writeln!(log, "[{}] {}", line.source, line.text);
            }
        });
    if !clean {
        let _ = writeln!(log, "[hub] a process did not stop in time and was killed");
    }
    stop_feed.store(true, Ordering::Release);
    let _ = feed.join();
    let _ = usb_thread.join();
    // Remove the socket only when it is still ours.
    if std::fs::metadata(&socket).is_ok_and(|m| m.ino() == inode) {
        let _ = std::fs::remove_file(&socket);
    }
    Ok(0)
}

// ---------------------------------------------------------------- the client

/// Talks to a running daemon. Cheap to create; every call opens its own connection.
#[derive(Clone, Debug)]
pub struct Client {
    socket: PathBuf,
}

impl Client {
    /// A client for this user's daemon.
    pub fn new(paths: &Paths) -> Self {
        Self {
            socket: paths.hub_socket(),
        }
    }

    fn request(&self, line: &str) -> Result<Value, String> {
        let mut stream = UnixStream::connect(&self.socket)
            .map_err(|e| format!("the SnailXR Server daemon is not running ({e})"))?;
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .and_then(|()| stream.set_write_timeout(Some(IO_TIMEOUT)))
            .map_err(|e| e.to_string())?;
        stream
            .write_all(format!("{line}\n").as_bytes())
            .map_err(|e| e.to_string())?;
        let mut reply = String::new();
        BufReader::new(stream.take(2 << 20))
            .read_line(&mut reply)
            .map_err(|e| e.to_string())?;
        let value = Value::parse(reply.trim())?;
        if value.get("ok").and_then(Value::as_bool) == Some(true) {
            Ok(value)
        } else {
            Err(value
                .str_at("error")
                .unwrap_or("the daemon refused the request")
                .to_owned())
        }
    }

    /// True when a daemon answers.
    pub fn alive(&self) -> bool {
        self.request("ping").is_ok()
    }

    /// The current state.
    pub fn status(&self) -> Result<DaemonStatus, String> {
        DaemonStatus::from_json(&self.request("status")?)
    }

    /// Log lines after `since` (0 = everything kept), and the sequence to ask from next time.
    pub fn log_since(&self, since: u64) -> Result<(Vec<LogEntry>, u64), String> {
        let value = self.request(&format!("log {since}"))?;
        let lines = value
            .get("lines")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|l| {
                        Some(LogEntry {
                            seq: l.get("seq")?.as_u64()?,
                            time: l.str_at("time").unwrap_or_default().to_owned(),
                            source: l.str_at("source")?.to_owned(),
                            stream: l.str_at("stream")?.to_owned(),
                            text: l.str_at("text")?.to_owned(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok((
            lines,
            value.get("end").and_then(Value::as_u64).unwrap_or(since),
        ))
    }

    /// Wants the server running.
    pub fn start(&self) -> Result<(), String> {
        self.request("start").map(|_| ())
    }

    /// Wants the server stopped; the daemon stays.
    pub fn stop(&self) -> Result<(), String> {
        self.request("stop").map(|_| ())
    }

    /// Stops everything and ends the daemon.
    pub fn quit(&self) -> Result<(), String> {
        self.request("quit").map(|_| ())
    }

    /// The headsets the PC accepts.
    pub fn paired(&self) -> Result<Vec<PairedHeadset>, String> {
        let value = self.request("pairings list")?;
        Ok(value
            .get("headsets")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|h| {
                        Some(PairedHeadset {
                            id: h.str_at("id")?.to_owned(),
                            name: h.str_at("name")?.to_owned(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Forgets one headset (by its id or a prefix).
    pub fn forget(&self, id: &str) -> Result<(), String> {
        self.request(&format!("pairings forget {id}")).map(|_| ())
    }

    /// Forgets every headset.
    pub fn reset_pairings(&self) -> Result<(), String> {
        self.request("pairings reset").map(|_| ())
    }

    /// The server's settings.
    pub fn settings(&self) -> Result<Settings, String> {
        let value = self.request("settings")?;
        let live = value.get("live").and_then(Value::as_bool).unwrap_or(false);
        Settings::from_json(&value, live).ok_or_else(|| "the daemon sent no settings".into())
    }

    /// Changes one of them: at once if the server runs, and for the next time it starts.
    pub fn set(&self, name: &str, value: &str) -> Result<(), String> {
        if !server_link::plain_setting(name, value) {
            return Err("not a setting".into());
        }
        self.request(&format!("set {name} {value}")).map(|_| ())
    }
}

/// Starts `exe args…` as a daemon that outlives this process: its own process group, no
/// terminal, output to the hub log only.
pub fn spawn_detached(exe: &Path, args: &[OsString]) -> std::io::Result<()> {
    let mut command = Command::new(exe);
    // What an AppImage tells the program inside it. The daemon is not inside.
    for name in ["APPDIR", "APPIMAGE", "ARGV0", "OWD"] {
        command.env_remove(name);
    }
    let mut child = command
        .current_dir("/")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    // Reap it if this process outlives it; if this process exits first, init does.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// A client for a daemon that is up: reuses the running one, or starts `exe args…` and waits
/// up to `wait` for it. Never starts a second daemon (the socket decides).
pub fn ensure_running(
    paths: &Paths,
    exe: &Path,
    args: &[OsString],
    wait: Duration,
) -> Result<Client, String> {
    let client = Client::new(paths);
    if client.alive() {
        return Ok(client);
    }
    spawn_detached(exe, args).map_err(|e| format!("cannot start {}: {e}", exe.display()))?;
    let deadline = Instant::now() + wait;
    while Instant::now() < deadline {
        if client.alive() {
            return Ok(client);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(format!(
        "the SnailXR Server daemon did not come up in {}s (see {}/hub.log)",
        wait.as_secs(),
        paths.state.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(json: &str) -> Value {
        Value::parse(json).unwrap()
    }

    #[test]
    fn live_state_follows_the_servers_events() {
        let now = Instant::now();
        let mut live = Live::default();
        for line in [
            r#"{"event":"hello","protocol":1,"server":"snail-server","version":"0.1","pid":9}"#,
            r#"{"event":"ready","control":"0.0.0.0:39451","realtime":"0.0.0.0:39452","discovery":39450,"name":"Mi PC","ip":"192.168.1.5"}"#,
            r#"{"event":"headset","state":"connected","name":"Quest 3"}"#,
            r#"{"event":"pairing_code","code":"4821","headset":"Quest 3","expires_ms":60000}"#,
            r#"{"event":"desktop","active":true,"output":"DP-1","outputs":["DP-1","HDMI-A-1"]}"#,
            r#"{"event":"warning","code":"sndbuf_clamped","text":"buffer"}"#,
            r#"{"event":"warning","code":"sndbuf_clamped","text":"buffer again"}"#,
            r#"{"event":"from_the_future","x":1}"#,
        ] {
            live.apply(&at(line), now);
        }
        assert_eq!(live.ready.as_ref().unwrap().discovery, Some(39450));
        assert_eq!(live.headset.as_deref(), Some("Quest 3"));
        assert_eq!(live.pairing.as_ref().unwrap().0, "4821");
        assert_eq!(live.desktop.as_ref().unwrap().outputs.len(), 2);
        assert_eq!(
            live.warnings.len(),
            1,
            "the same code replaces, never piles up"
        );
        assert_eq!(live.warnings[0].text, "buffer again");

        live.apply(
            &at(r#"{"event":"pairing_result","result":"paired","headset":"Quest 3"}"#),
            now,
        );
        assert!(live.pairing.is_none(), "a code that was used is gone");
        assert_eq!(live.outcome.as_ref().unwrap().result, "paired");
        live.apply(
            &at(r#"{"event":"headset","state":"disconnected","name":"Quest 3"}"#),
            now,
        );
        assert!(live.headset.is_none());
        live.clear();
        assert!(live.ready.is_none() && !live.connected);
    }

    #[test]
    fn a_wrong_code_keeps_the_code_and_reports_the_tries_left() {
        let now = Instant::now();
        let mut live = Live::default();
        live.apply(
            &at(r#"{"event":"pairing_code","code":"1111","headset":"Q","expires_ms":5000}"#),
            now,
        );
        live.apply(
            &at(r#"{"event":"pairing_result","result":"wrong_code","headset":"Q","attempts_left":2}"#),
            now,
        );
        assert!(live.pairing.is_some());
        let outcome = live.outcome.unwrap();
        assert_eq!(
            (outcome.attempts_left, outcome.retry_after_s),
            (Some(2), None)
        );
    }

    fn sample() -> DaemonStatus {
        DaemonStatus {
            daemon_pid: 42,
            version: "0.1.0".into(),
            state: "degraded".into(),
            reason: Some("the capture helper \"x\" is not running".into()),
            wanted: true,
            server_pid: Some(77),
            capture_pid: None,
            foreign_server: false,
            events: true,
            ready: Some(ReadyInfo {
                name: Some("PC de \"Ana\"".into()),
                ip: None,
                control: "0.0.0.0:39451".into(),
                realtime: "0.0.0.0:39452".into(),
                discovery: Some(39450),
            }),
            headset: Some("Quest\n3".into()),
            pairing: Some(PairingInfo {
                code: "0007".into(),
                headset: "Quest 3".into(),
                expires_in_ms: 31_000,
            }),
            outcome: Some(PairingOutcome {
                result: "wrong_code".into(),
                headset: "Quest 3".into(),
                attempts_left: Some(2),
                retry_after_s: None,
            }),
            desktop: Some(DesktopInfo {
                active: false,
                output: None,
                outputs: vec!["DP-1".into()],
                capture_method: Some(CaptureMethod::Kms),
            }),
            video: Some(VideoInfo {
                codec: "hevc".into(),
                color_bits: 10,
                eye_width: 1600,
                eye_height: 1792,
                hz: 72,
                bitrate_mbps: 65.0,
                effective_bitrate_mbps: Some(61.4),
                game: true,
                game_fps: 70.0,
                ssw_fps: 2.0,
                ssw_active: true,
                uptime_s: 2_520,
                render_ms: Some(4.2),
                encode_ms: Some(2.6),
                network_rtt_ms: Some(3.1),
                decode_ms: Some(3.8),
                total_ms: Some(13.7),
                dropped_frames: 1,
                battery_pct: Some(84),
                battery_charging: Some(true),
                capture_method: Some(CaptureMethod::Kms),
            }),
            usb: Some(UsbInfo {
                state: crate::usb::UsbState::Ready,
                model: Some("Quest 3S".into()),
                speed_mbps: Some(5000),
            }),
            warnings: vec![Warning {
                code: "c".into(),
                text: "t\u{2028}".into(),
            }],
            log_end: 12,
        }
    }

    #[test]
    fn the_status_survives_the_wire() {
        let status = sample();
        let json = status.to_json();
        assert!(!json.contains('\n'), "one line");
        assert_eq!(DaemonStatus::from_json(&at(&json)).unwrap(), status);
        let bare = DaemonStatus {
            reason: None,
            server_pid: None,
            ready: None,
            headset: None,
            pairing: None,
            outcome: None,
            desktop: None,
            video: None,
            warnings: Vec::new(),
            ..status
        };
        assert_eq!(DaemonStatus::from_json(&at(&bare.to_json())).unwrap(), bare);
        assert!(DaemonStatus::from_json(&at("{}")).is_err());
    }

    #[test]
    fn the_report_text_never_carries_the_pairing_code() {
        let text = sample().to_text();
        assert!(text.contains("state: degraded"));
        assert!(text.contains("70 from the game, 2 from SSW, 0 repeated"));
        assert!(!text.contains("0007"), "{text}");
    }

    #[test]
    fn headset_ids_are_checked_before_they_reach_a_command() {
        assert!(is_hex("0a1b2c3d"));
        for bad in ["", "xyz", "--help", "a b", "../x", &"a".repeat(65)] {
            assert!(!is_hex(bad), "{bad:?}");
        }
    }
}

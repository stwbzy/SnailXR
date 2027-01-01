//! Machine-readable events of `serve` (SnailXR Server plan, F2).
//!
//! One JSON object per line, for the desktop app (or any script) that supervises the server
//! instead of scraping its text log. Nothing is emitted unless a reader is attached with
//! `--events-fd N` or `--events-socket PATH`; with neither flag the server behaves as before and
//! this module only remembers the last state so `ctl status --json` can answer.
//!
//! Every reader first gets `hello` and then the current state (`ready`, `headset`, `desktop`,
//! and a pairing code that is still valid), so an app that starts after the server, or
//! reconnects, needs no history. A reader that stops reading is dropped, never waited for: the
//! server's threads must not stall on an observer.
//!
//! The channel is as private as `control.sock`: a descriptor the parent handed down, or a Unix
//! socket inside a `0700` directory. It carries the pairing code, which is the one secret in it.

use std::io::{self, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::socket_guard::{validate_private_socket_parent, OwnedSocketPath};

/// Version of the line format; bumped only when a field changes meaning.
pub const EVENTS_PROTOCOL: u32 = 1;

/// Conventional socket name inside the IPC directory.
pub const EVENTS_SOCKET_NAME: &str = "events.sock";

/// Lines a reader may be behind before it is dropped. A session produces a handful.
const READER_QUEUE: usize = 256;
/// Readers attached at once through the socket.
const MAX_SOCKET_READERS: usize = 8;
/// A socket reader that does not take a line in this time is dropped.
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

/// Something that happened in the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The endpoints are open and the headset can connect.
    Ready {
        control: String,
        realtime: String,
        /// UDP port of the LAN beacon, `None` with `--no-discovery`.
        discovery: Option<u16>,
        /// Name announced on the LAN.
        name: Option<String>,
        /// This PC's LAN address, when it has one.
        ip: Option<String>,
    },
    /// A headset started or ended a session.
    Headset { connected: bool, name: String },
    /// A new pairing code for the person at the PC to type on the headset.
    PairingCode {
        code: String,
        headset: String,
        expires: Duration,
    },
    /// How a pairing attempt ended: `paired`, `authenticated`, `wrong_code`, `locked` or
    /// `disabled`.
    PairingResult {
        result: &'static str,
        headset: String,
        attempts_left: Option<u8>,
        retry_after_s: Option<u16>,
    },
    /// The monitors the capture helper (or portal fallback) offers and the one being shown.
    Desktop {
        active: bool,
        output: Option<String>,
        outputs: Vec<String>,
        /// Active capture backend: `"kms"`, `"portal_pipewire"`, or `"none"`.
        capture_method: &'static str,
    },
    /// Something the user may want to fix; `code` is stable, `text` is for people.
    Warning { code: &'static str, text: String },
    /// The server is about to stop: `quit` or `signal`.
    Stopping { reason: &'static str },
}

impl Event {
    fn name(&self) -> &'static str {
        match self {
            Self::Ready { .. } => "ready",
            Self::Headset { .. } => "headset",
            Self::PairingCode { .. } => "pairing_code",
            Self::PairingResult { .. } => "pairing_result",
            Self::Desktop { .. } => "desktop",
            Self::Warning { .. } => "warning",
            Self::Stopping { .. } => "stopping",
        }
    }

    /// The members of the JSON object, without braces and without `"event"`.
    fn fields(&self) -> String {
        match self {
            Self::Ready {
                control,
                realtime,
                discovery,
                name,
                ip,
            } => format!(
                "\"control\":{},\"realtime\":{},\"discovery\":{},\"name\":{},\"ip\":{}",
                json_str(control),
                json_str(realtime),
                discovery.map_or_else(|| "null".to_owned(), |port| port.to_string()),
                json_opt(name.as_deref()),
                json_opt(ip.as_deref()),
            ),
            Self::Headset { connected, name } => format!(
                "\"state\":{},\"name\":{}",
                json_str(if *connected {
                    "connected"
                } else {
                    "disconnected"
                }),
                json_str(name)
            ),
            Self::PairingCode {
                code,
                headset,
                expires,
            } => format!(
                "\"code\":{},\"headset\":{},\"expires_ms\":{}",
                json_str(code),
                json_str(headset),
                expires.as_millis()
            ),
            Self::PairingResult {
                result,
                headset,
                attempts_left,
                retry_after_s,
            } => {
                let mut out = format!(
                    "\"result\":{},\"headset\":{}",
                    json_str(result),
                    json_str(headset)
                );
                if let Some(left) = attempts_left {
                    out += &format!(",\"attempts_left\":{left}");
                }
                if let Some(seconds) = retry_after_s {
                    out += &format!(",\"retry_after_s\":{seconds}");
                }
                out
            }
            Self::Desktop {
                active,
                output,
                outputs,
                capture_method,
            } => format!(
                "\"active\":{active},\"output\":{},\"outputs\":[{}],\"capture_method\":{}",
                json_opt(output.as_deref()),
                outputs
                    .iter()
                    .map(|name| json_str(name))
                    .collect::<Vec<_>>()
                    .join(","),
                json_str(if capture_method.is_empty() {
                    "none"
                } else {
                    capture_method
                })
            ),
            Self::Warning { code, text } => {
                format!("\"code\":{},\"text\":{}", json_str(code), json_str(text))
            }
            Self::Stopping { reason } => format!("\"reason\":{}", json_str(reason)),
        }
    }

    /// The line a reader receives, without the newline.
    pub fn to_line(&self) -> String {
        format!("{{\"event\":\"{}\",{}}}", self.name(), self.fields())
    }
}

/// A JSON string literal: quotes, backslashes and control characters escaped.
pub fn json_str(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            // U+2028/2029 are valid JSON but end a line in other readers.
            c if c.is_control() || c == '\u{2028}' || c == '\u{2029}' => {
                out.push_str(&format!("\\u{:04x}", u32::from(c)));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_opt(text: Option<&str>) -> String {
    text.map_or_else(|| "null".to_owned(), json_str)
}

/// The stream the server is sending, for `status --json`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StreamStatus {
    pub codec: String,
    /// Bits per color of the video: 8 or 10.
    pub color_bits: u8,
    pub eye_width: u32,
    pub eye_height: u32,
    pub fps: u32,
    pub bitrate_mbps: f64,
    /// Measured live effective bitrate over the recent window, in Mbps.
    pub effective_bitrate_mbps: f64,
    pub abr: bool,
    pub settings_revision: u64,
    /// A VR application is connected (otherwise the desktop is what is sent).
    pub game: bool,
    /// Frames per second the application delivers.
    pub game_fps: f32,
    /// Frames per second the headset synthesizes (SSW).
    pub ssw_fps: f32,
    /// The SSW mode, by its `server.conf` name.
    pub ssw_mode: &'static str,
    /// The connected headset can synthesize and is being sent motion fields.
    pub ssw_active: bool,
    /// Per-stage latency p50 in milliseconds (`None` when not yet measured).
    pub render_ms: Option<f32>,
    pub encode_ms: Option<f32>,
    pub network_rtt_ms: Option<f32>,
    pub decode_ms: Option<f32>,
    pub total_ms: Option<f32>,
    /// Cumulative dropped frames (PC admission + link + headset late drops).
    pub dropped_frames: u64,
    /// Headset battery percentage (`0..=100`), if reported.
    pub battery_pct: Option<u8>,
    /// Headset battery charging state, if reported.
    pub battery_charging: Option<bool>,
    /// Active desktop capture backend (`"kms"`, `"portal_pipewire"`, or `"none"`).
    pub capture_method: &'static str,
}

/// What a reader that arrives late has to be told.
struct Sticky {
    ready: Option<Event>,
    headset: Option<String>,
    desktop: Option<Event>,
    pairing_code: Option<(Event, Instant)>,
}

struct State {
    sticky: Sticky,
    readers: Vec<SyncSender<Arc<str>>>,
}

struct Inner {
    started: Instant,
    state: Mutex<State>,
}

/// Cheap to clone; every clone feeds the same readers.
#[derive(Clone)]
pub struct Events {
    inner: Arc<Inner>,
}

impl Default for Events {
    fn default() -> Self {
        Self::new()
    }
}

impl Events {
    /// No readers yet; state is still remembered for `ctl status --json`.
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Inner {
                started: Instant::now(),
                state: Mutex::new(State {
                    sticky: Sticky {
                        ready: None,
                        headset: None,
                        desktop: None,
                        pairing_code: None,
                    },
                    readers: Vec::new(),
                }),
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Tells every reader, and remembers what a later reader must be told.
    pub fn emit(&self, event: Event) {
        let mut state = self.lock();
        match &event {
            Event::Ready { .. } => state.sticky.ready = Some(event.clone()),
            Event::Headset { connected, name } => {
                state.sticky.headset = connected.then(|| name.clone());
                if *connected {
                    state.sticky.pairing_code = None;
                }
            }
            Event::PairingCode { expires, .. } => {
                state.sticky.pairing_code = Some((event.clone(), Instant::now() + *expires));
            }
            Event::PairingResult { .. } => state.sticky.pairing_code = None,
            Event::Desktop { .. } => state.sticky.desktop = Some(event.clone()),
            Event::Warning { .. } | Event::Stopping { .. } => {}
        }
        if state.readers.is_empty() {
            return;
        }
        let mut dropped_slow = false;
        let line: Arc<str> = event.to_line().into();
        state
            .readers
            .retain(|reader| match reader.try_send(Arc::clone(&line)) {
                Ok(()) => true,
                Err(TrySendError::Disconnected(_)) => false,
                Err(TrySendError::Full(_)) => {
                    dropped_slow = true;
                    false
                }
            });
        drop(state);
        if dropped_slow {
            eprintln!(
                "snail-server: events: a reader fell {READER_QUEUE} lines behind and was dropped"
            );
        }
    }

    /// `hello` plus the current state, as a new reader receives them.
    fn replay(&self, state: &State) -> Vec<String> {
        let mut lines = vec![format!(
            "{{\"event\":\"hello\",\"protocol\":{EVENTS_PROTOCOL},\"server\":\"snail-server\",\"version\":{},\"pid\":{}}}",
            json_str(env!("CARGO_PKG_VERSION")),
            std::process::id()
        )];
        if let Some(ready) = &state.sticky.ready {
            lines.push(ready.to_line());
        }
        if let Some(name) = &state.sticky.headset {
            lines.push(
                Event::Headset {
                    connected: true,
                    name: name.clone(),
                }
                .to_line(),
            );
        }
        if let Some(desktop) = &state.sticky.desktop {
            lines.push(desktop.to_line());
        }
        if let Some((Event::PairingCode { code, headset, .. }, deadline)) =
            &state.sticky.pairing_code
        {
            let left = deadline.saturating_duration_since(Instant::now());
            if !left.is_zero() {
                lines.push(
                    Event::PairingCode {
                        code: code.clone(),
                        headset: headset.clone(),
                        expires: left,
                    }
                    .to_line(),
                );
            }
        }
        lines
    }

    /// Adds a reader, giving it `hello` and the state first, atomically with respect to
    /// [`Events::emit`]: no line is missed or repeated.
    fn subscribe(&self) -> Receiver<Arc<str>> {
        let (tx, rx) = mpsc::sync_channel(READER_QUEUE);
        let mut state = self.lock();
        for line in self.replay(&state) {
            let _ = tx.try_send(line.into());
        }
        state.readers.push(tx);
        rx
    }

    /// Current readers (for tests and the startup log).
    pub fn readers(&self) -> usize {
        self.lock().readers.len()
    }

    /// The `status --json` answer: remembered state plus the stream, one line. The pairing code
    /// is deliberately absent: it only travels as an event.
    pub fn status_line(&self, stream: &StreamStatus) -> String {
        let state = self.lock();
        let object = |event: &Option<Event>| {
            event
                .as_ref()
                .map_or_else(|| "null".to_owned(), |e| format!("{{{}}}", e.fields()))
        };
        let headset = state.sticky.headset.as_deref().map_or_else(
            || "null".to_owned(),
            |name| format!("{{\"name\":{}}}", json_str(name)),
        );
        let finite = |value: f64| if value.is_finite() { value } else { 0.0 };
        let opt_ms = |value: Option<f32>| match value {
            Some(v) if v.is_finite() && v >= 0.0 => format!("{v:.1}"),
            _ => "null".to_owned(),
        };
        let opt_u8 =
            |value: Option<u8>| value.map_or_else(|| "null".to_owned(), |v| v.min(100).to_string());
        let opt_bool =
            |value: Option<bool>| value.map_or_else(|| "null".to_owned(), |b| b.to_string());
        let capture_method = if stream.capture_method.is_empty() {
            "none"
        } else {
            stream.capture_method
        };
        format!(
            "{{\"event\":\"status\",\"protocol\":{EVENTS_PROTOCOL},\"pid\":{},\"uptime_s\":{},\"ready\":{},\"headset\":{headset},\"desktop\":{},\"stream\":{{\"codec\":{},\"color_bits\":{},\"eye_width\":{},\"eye_height\":{},\"fps\":{},\"bitrate_mbps\":{:.1},\"effective_bitrate_mbps\":{:.1},\"abr\":{},\"settings_revision\":{},\"game\":{},\"game_fps\":{:.1},\"ssw_fps\":{:.1},\"ssw_mode\":{},\"ssw_active\":{},\"render_ms\":{},\"encode_ms\":{},\"network_rtt_ms\":{},\"decode_ms\":{},\"total_ms\":{},\"dropped_frames\":{},\"battery_pct\":{},\"battery_charging\":{},\"capture_method\":{}}}}}",
            std::process::id(),
            self.inner.started.elapsed().as_secs(),
            object(&state.sticky.ready),
            object(&state.sticky.desktop),
            json_str(&stream.codec),
            stream.color_bits,
            stream.eye_width,
            stream.eye_height,
            stream.fps,
            finite(stream.bitrate_mbps),
            finite(stream.effective_bitrate_mbps),
            stream.abr,
            stream.settings_revision,
            stream.game,
            finite(f64::from(stream.game_fps)),
            finite(f64::from(stream.ssw_fps)),
            json_str(stream.ssw_mode),
            stream.ssw_active,
            opt_ms(stream.render_ms),
            opt_ms(stream.encode_ms),
            opt_ms(stream.network_rtt_ms),
            opt_ms(stream.decode_ms),
            opt_ms(stream.total_ms),
            stream.dropped_frames,
            opt_u8(stream.battery_pct),
            opt_bool(stream.battery_charging),
            json_str(capture_method),
        )
    }

    /// `--events-fd N`: writes to a descriptor the parent opened (a pipe or a file; `3>file`
    /// in a shell). Stdin, stdout and stderr are refused: they already carry the text log.
    pub fn attach_fd(&self, fd: i32) -> io::Result<()> {
        if fd < 3 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "--events-fd must be 3 or higher (0-2 are the text channels)",
            ));
        }
        // Reopening through /proc keeps the crate free of `unsafe`; it works for pipes and files.
        let file = std::fs::OpenOptions::new()
            .append(true)
            .open(format!("/proc/self/fd/{fd}"))
            .map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!("cannot write to descriptor {fd} (open pipe or file needed): {e}"),
                )
            })?;
        spawn_writer("snailxr-events-fd", file, self.subscribe(), None, false);
        Ok(())
    }

    /// `--events-socket PATH`: any number of local readers, each told the current state on
    /// connecting. The parent directory must be `0700`.
    pub fn listen(&self, path: PathBuf) -> io::Result<EventsSocketGuard> {
        validate_private_socket_parent(&path, "events socket")?;
        let listener = UnixListener::bind(&path)?;
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        let socket = OwnedSocketPath::from_bound(&path)?;
        let stop = Arc::new(AtomicBool::new(false));
        let active_socket_readers = Arc::new(AtomicUsize::new(0));
        let (events, thread_stop) = (self.clone(), Arc::clone(&stop));
        let thread = thread::Builder::new()
            .name("snailxr-events-sock".into())
            .spawn(move || {
                while !thread_stop.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            if snail_local_ipc::verify_same_user(&stream).is_err() {
                                continue;
                            }
                            if active_socket_readers.load(Ordering::Acquire) >= MAX_SOCKET_READERS {
                                continue; // dropping the stream closes it
                            }
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
                            let _ = stream.shutdown(std::net::Shutdown::Read);
                            active_socket_readers.fetch_add(1, Ordering::AcqRel);
                            spawn_writer(
                                "snailxr-events-reader",
                                stream,
                                events.subscribe(),
                                Some(Arc::clone(&active_socket_readers)),
                                true,
                            );
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(25));
                        }
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                        Err(_) => break,
                    }
                }
            })?;
        Ok(EventsSocketGuard {
            stop,
            _socket: socket,
            thread: Some(thread),
        })
    }
}

struct ActiveReaderGuard(Option<Arc<AtomicUsize>>);

impl Drop for ActiveReaderGuard {
    fn drop(&mut self) {
        if let Some(count) = self.0.take() {
            count.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

fn spawn_writer(
    name: &str,
    mut out: impl Write + Send + 'static,
    lines: Receiver<Arc<str>>,
    active: Option<Arc<AtomicUsize>>,
    probe_eof: bool,
) {
    let guard = ActiveReaderGuard(active);
    let spawned = thread::Builder::new().name(name.into()).spawn(move || {
        let _guard = guard;
        // Ends when the reader goes away (write error or idle EOF probe) or the server drops its sender.
        loop {
            let line = if probe_eof {
                match lines.recv_timeout(Duration::from_millis(25)) {
                    Ok(line) => line,
                    Err(RecvTimeoutError::Timeout) => {
                        if out.write(&[]).is_err() {
                            break;
                        }
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            } else {
                match lines.recv() {
                    Ok(line) => line,
                    Err(_) => break,
                }
            };
            if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
                break;
            }
        }
    });
    if spawned.is_err() {
        // `_guard` drops here if spawning failed.
    }
}

/// The listening socket; unlinks itself and stops accepting on drop.
pub struct EventsSocketGuard {
    stop: Arc<AtomicBool>,
    _socket: OwnedSocketPath,
    thread: Option<JoinHandle<()>>,
}

impl Drop for EventsSocketGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Connects to an events socket (used by tests and by `snail-server ctl`-style tools).
pub fn connect(path: &Path) -> io::Result<UnixStream> {
    UnixStream::connect(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::PermissionsExt;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("snail-events-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    fn ready() -> Event {
        Event::Ready {
            control: "0.0.0.0:39451".into(),
            realtime: "0.0.0.0:39452".into(),
            discovery: Some(39450),
            name: Some("Mi PC".into()),
            ip: Some("192.168.1.20".into()),
        }
    }

    fn read_lines(stream: UnixStream, count: usize) -> Vec<String> {
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        BufReader::new(stream)
            .lines()
            .take(count)
            .map(Result::unwrap)
            .collect()
    }

    #[test]
    fn strings_are_escaped_so_a_headset_name_cannot_break_the_line() {
        assert_eq!(json_str("Quest 3S"), "\"Quest 3S\"");
        assert_eq!(
            json_str("a\"b\\c\nd\u{1b}e\u{2028}"),
            "\"a\\\"b\\\\c\\nd\\u001be\\u2028\""
        );
        let line = Event::Headset {
            connected: true,
            name: "x\"},\"event\":\"pairing_code\",\"y\":\"".into(),
        }
        .to_line();
        assert!(!line.contains('\n'));
        assert_eq!(line.matches("\"event\"").count(), 1, "{line}");
    }

    #[test]
    fn every_event_has_a_stable_line() {
        assert_eq!(
            ready().to_line(),
            r#"{"event":"ready","control":"0.0.0.0:39451","realtime":"0.0.0.0:39452","discovery":39450,"name":"Mi PC","ip":"192.168.1.20"}"#
        );
        assert_eq!(
            Event::Headset {
                connected: false,
                name: "Quest".into()
            }
            .to_line(),
            r#"{"event":"headset","state":"disconnected","name":"Quest"}"#
        );
        assert_eq!(
            Event::PairingCode {
                code: "4821".into(),
                headset: "Quest".into(),
                expires: Duration::from_secs(120)
            }
            .to_line(),
            r#"{"event":"pairing_code","code":"4821","headset":"Quest","expires_ms":120000}"#
        );
        assert_eq!(
            Event::PairingResult {
                result: "wrong_code",
                headset: "Quest".into(),
                attempts_left: Some(2),
                retry_after_s: None
            }
            .to_line(),
            r#"{"event":"pairing_result","result":"wrong_code","headset":"Quest","attempts_left":2}"#
        );
        assert_eq!(
            Event::Desktop {
                active: true,
                output: Some("DP-1".into()),
                outputs: vec!["DP-1".into(), "HDMI-A-1".into()],
                capture_method: "kms",
            }
            .to_line(),
            r#"{"event":"desktop","active":true,"output":"DP-1","outputs":["DP-1","HDMI-A-1"],"capture_method":"kms"}"#
        );
        assert_eq!(
            Event::Desktop {
                active: false,
                output: None,
                outputs: vec![],
                capture_method: "none",
            }
            .to_line(),
            r#"{"event":"desktop","active":false,"output":null,"outputs":[],"capture_method":"none"}"#
        );
        assert_eq!(
            Event::Desktop {
                active: true,
                output: Some("PipeWire-42".into()),
                outputs: vec!["PipeWire-42".into()],
                capture_method: "portal_pipewire",
            }
            .to_line(),
            r#"{"event":"desktop","active":true,"output":"PipeWire-42","outputs":["PipeWire-42"],"capture_method":"portal_pipewire"}"#
        );
        assert_eq!(
            Event::Warning {
                code: "sndbuf_clamped",
                text: "x".into()
            }
            .to_line(),
            r#"{"event":"warning","code":"sndbuf_clamped","text":"x"}"#
        );
        assert_eq!(
            Event::Stopping { reason: "quit" }.to_line(),
            r#"{"event":"stopping","reason":"quit"}"#
        );
    }

    #[test]
    fn a_late_reader_is_told_hello_and_the_current_state() {
        let events = Events::new();
        events.emit(ready());
        events.emit(Event::Headset {
            connected: true,
            name: "Quest".into(),
        });
        events.emit(Event::Desktop {
            active: true,
            output: Some("DP-1".into()),
            outputs: vec!["DP-1".into()],
            capture_method: "kms",
        });
        events.emit(Event::Warning {
            code: "x",
            text: "not state".into(),
        });
        let rx = events.subscribe();
        let lines: Vec<String> = rx.try_iter().map(|l| l.to_string()).collect();
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert!(lines[0].starts_with(r#"{"event":"hello","protocol":1,"server":"snail-server""#));
        assert!(lines[1].contains("\"event\":\"ready\""));
        assert!(lines[2].contains("\"state\":\"connected\""));
        assert!(lines[3].contains("\"event\":\"desktop\""));
        // Then it gets what happens next, in order.
        events.emit(Event::Headset {
            connected: false,
            name: "Quest".into(),
        });
        assert!(rx.try_recv().unwrap().contains("disconnected"));
        // And a reader after the disconnect is not told about a headset.
        let later: Vec<_> = events.subscribe().try_iter().collect();
        assert!(later.iter().all(|l| !l.contains("\"event\":\"headset\"")));
    }

    #[test]
    fn a_pairing_code_is_replayed_with_the_time_it_has_left_and_not_after_it_ends() {
        let events = Events::new();
        events.emit(Event::PairingCode {
            code: "4821".into(),
            headset: "Quest".into(),
            expires: Duration::from_secs(120),
        });
        let replayed = events
            .subscribe()
            .try_iter()
            .map(|l| l.to_string())
            .find(|l| l.contains("pairing_code"))
            .unwrap();
        let left: u64 = replayed
            .split("\"expires_ms\":")
            .nth(1)
            .unwrap()
            .trim_end_matches('}')
            .parse()
            .unwrap();
        assert!((119_000..=120_000).contains(&left), "{replayed}");

        for end in [
            Event::PairingResult {
                result: "paired",
                headset: "Quest".into(),
                attempts_left: None,
                retry_after_s: None,
            },
            Event::Headset {
                connected: true,
                name: "Quest".into(),
            },
        ] {
            events.emit(Event::PairingCode {
                code: "1111".into(),
                headset: "Quest".into(),
                expires: Duration::from_secs(60),
            });
            events.emit(end);
            assert!(events
                .subscribe()
                .try_iter()
                .all(|l| !l.contains("pairing_code")));
        }

        events.emit(Event::PairingCode {
            code: "2222".into(),
            headset: "Quest".into(),
            expires: Duration::from_millis(1),
        });
        thread::sleep(Duration::from_millis(10));
        assert!(
            events.subscribe().try_iter().all(|l| !l.contains("2222")),
            "expired codes are not replayed"
        );
    }

    #[test]
    fn a_reader_that_never_reads_is_dropped_instead_of_blocking_the_server() {
        let events = Events::new();
        let _stuck = events.subscribe(); // never read
        let live = events.subscribe();
        assert_eq!(events.readers(), 2);
        for n in 0..=READER_QUEUE {
            events.emit(Event::Warning {
                code: "flood",
                text: n.to_string(),
            });
            let _ = live.try_recv(); // the healthy reader keeps up
        }
        assert_eq!(events.readers(), 1, "only the stuck reader goes");
    }

    #[test]
    fn status_json_carries_the_state_and_never_the_pairing_code() {
        let events = Events::new();
        let stream = StreamStatus {
            codec: "hevc".into(),
            color_bits: 10,
            eye_width: 1600,
            eye_height: 1792,
            fps: 90,
            bitrate_mbps: 70.0,
            effective_bitrate_mbps: 64.2,
            abr: false,
            settings_revision: 3,
            game: true,
            game_fps: 70.04,
            ssw_fps: f32::NAN,
            ssw_mode: "auto",
            ssw_active: true,
            render_ms: Some(4.2),
            encode_ms: Some(2.6),
            network_rtt_ms: Some(3.1),
            decode_ms: Some(3.8),
            total_ms: Some(13.7),
            dropped_frames: 2,
            battery_pct: Some(84),
            battery_charging: Some(true),
            capture_method: "portal_pipewire",
        };
        let empty = events.status_line(&stream);
        assert!(
            empty.contains("\"ready\":null,\"headset\":null,\"desktop\":null"),
            "{empty}"
        );
        events.emit(ready());
        events.emit(Event::Headset {
            connected: true,
            name: "Quest".into(),
        });
        events.emit(Event::PairingCode {
            code: "9876".into(),
            headset: "Quest".into(),
            expires: Duration::from_secs(60),
        });
        let line = events.status_line(&stream);
        assert!(
            line.contains(r#""ready":{"control":"0.0.0.0:39451""#),
            "{line}"
        );
        assert!(line.contains(r#""headset":{"name":"Quest"}"#), "{line}");
        assert!(line.contains(r#""stream":{"codec":"hevc","color_bits":10,"eye_width":1600,"eye_height":1792,"fps":90,"bitrate_mbps":70.0,"effective_bitrate_mbps":64.2,"abr":false,"settings_revision":3,"game":true,"game_fps":70.0,"ssw_fps":0.0,"ssw_mode":"auto","ssw_active":true,"render_ms":4.2,"encode_ms":2.6,"network_rtt_ms":3.1,"decode_ms":3.8,"total_ms":13.7,"dropped_frames":2,"battery_pct":84,"battery_charging":true,"capture_method":"portal_pipewire"}"#), "{line}");
        assert!(!line.contains("9876") && !line.contains('\n'), "{line}");
        // Default StreamStatus serializes capture_method as "none".
        let default_line = events.status_line(&StreamStatus::default());
        assert!(
            default_line.contains(r#""capture_method":"none""#),
            "{default_line}"
        );
    }

    #[test]
    fn the_socket_serves_every_reader_and_cleans_up() {
        let dir = temp_dir("sock");
        let path = dir.join(EVENTS_SOCKET_NAME);
        let events = Events::new();
        events.emit(ready());
        let guard = events.listen(path.clone()).unwrap();
        let first = connect(&path).unwrap();
        let second = connect(&path).unwrap();
        // hello + ready for each, even though ready happened before they connected
        wait_for(|| events.readers() == 2);
        events.emit(Event::Stopping { reason: "quit" });
        for stream in [first, second] {
            let lines = read_lines(stream, 3);
            assert!(lines[0].contains("\"event\":\"hello\""), "{lines:?}");
            assert!(lines[1].contains("\"event\":\"ready\""), "{lines:?}");
            assert!(lines[2].contains("\"event\":\"stopping\""), "{lines:?}");
        }
        drop(guard);
        assert!(!path.exists(), "socket unlinked on drop");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_socket_refuses_a_directory_others_can_enter() {
        let dir = temp_dir("open");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let error = Events::new()
            .listen(dir.join(EVENTS_SOCKET_NAME))
            .err()
            .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn disconnected_socket_readers_while_idle_do_not_exhaust_slots() {
        let dir = temp_dir("idle-churn");
        let path = dir.join(EVENTS_SOCKET_NAME);
        let events = Events::new();
        events.emit(ready());
        let guard = events.listen(path.clone()).unwrap();

        for _ in 0..(MAX_SOCKET_READERS + 4) {
            let stream = connect(&path).unwrap();
            let lines = read_lines(stream, 1);
            assert!(lines[0].contains("\"event\":\"hello\""), "{lines:?}");
            // `stream` drops here without any new `events.emit()` call.
        }

        let late = connect(&path).unwrap();
        let lines = read_lines(late, 2);
        assert!(lines[0].contains("\"event\":\"hello\""), "{lines:?}");
        assert!(lines[1].contains("\"event\":\"ready\""), "{lines:?}");

        drop(guard);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_descriptor_receives_the_lines_and_the_standard_ones_are_refused() {
        let events = Events::new();
        assert!(events.attach_fd(1).is_err() && events.attach_fd(2).is_err());
        assert!(
            events.attach_fd(9_999).is_err(),
            "a closed descriptor is an error, not a panic"
        );
        let dir = temp_dir("fd");
        let path = dir.join("events.log");
        let file = std::fs::File::create(&path).unwrap();
        events.emit(ready());
        events.attach_fd(file.as_raw_fd()).unwrap();
        events.emit(Event::Stopping { reason: "signal" });
        wait_for(|| std::fs::read_to_string(&path).is_ok_and(|t| t.lines().count() >= 3));
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert!(
            lines[0].contains("hello") && lines[1].contains("ready") && lines[2].contains("signal"),
            "{text}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn wait_for(mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < deadline, "timed out");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

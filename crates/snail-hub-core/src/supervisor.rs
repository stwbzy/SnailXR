//! Starts `snail-capture`, then `snail-server`, restarts them with backoff when they die,
//! and stops them in the reverse order (plan §4, "Estados del supervisor").
//!
//! Single-threaded and driven by [`Supervisor::tick`], so the UI calls it from its frame
//! loop and tests call it with a hand-moved clock. The only threads are the ones that read
//! the children's output.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant, SystemTime};

use crate::logfile::{utc_stamp, RotatingLog};
use crate::paths::Paths;
use crate::signal::{self, Signal};
use crate::store::HubConfig;

/// How the supervisor knows a child is up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ready {
    /// As soon as it is spawned.
    Immediately,
    /// When a line of standard output starts with this (the server prints `READY …`).
    StdoutPrefix(String),
    /// When this path exists (the helper creates its socket).
    PathExists(PathBuf),
}

/// One program to keep alive.
#[derive(Clone, Debug)]
pub struct ChildSpec {
    /// Short name used in logs and events (`capture`, `server`).
    pub name: String,
    /// Executable.
    pub program: PathBuf,
    /// Arguments.
    pub args: Vec<OsString>,
    /// Extra environment.
    pub env: Vec<(OsString, OsString)>,
    /// Readiness rule.
    pub ready: Ready,
}

/// Timings. [`Policy::default`] is what the app uses; tests shrink them.
#[derive(Clone, Debug)]
pub struct Policy {
    /// A child that is not ready after this long is killed and counts as a failure.
    pub start_timeout: Duration,
    /// First restart delay; doubles each failure.
    pub backoff_initial: Duration,
    /// Longest restart delay.
    pub backoff_max: Duration,
    /// Running this long resets the failure count.
    pub stable_after: Duration,
    /// Consecutive failures after which the supervisor gives up on that child.
    pub max_failures: u32,
    /// Time a child gets to stop before SIGKILL.
    pub stop_grace: Duration,
    /// Log lines kept in memory.
    pub log_capacity: usize,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            start_timeout: Duration::from_secs(20),
            backoff_initial: Duration::from_secs(1),
            backoff_max: Duration::from_secs(30),
            stable_after: Duration::from_secs(30),
            max_failures: 5,
            stop_grace: Duration::from_secs(6),
            log_capacity: 2000,
        }
    }
}

/// Which stream a log line came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stream {
    /// Standard output.
    Stdout,
    /// Standard error.
    Stderr,
    /// The supervisor itself.
    Hub,
}

/// One line of output of a child (or of the supervisor).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogLine {
    /// `capture`, `server` or `hub`.
    pub source: String,
    /// Which stream.
    pub stream: Stream,
    /// The text without the newline.
    pub text: String,
    /// Process id that wrote it (0 for the hub).
    pub pid: u32,
}

/// Overall state, as the UI shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// Nothing is running and nothing is wanted.
    Stopped,
    /// Starting, or waiting to restart.
    Starting,
    /// Server and (when enabled) capture are up.
    Running,
    /// The server is up but capture is not.
    Degraded {
        /// What is wrong with capture.
        reason: String,
    },
    /// Stopping children.
    Stopping,
    /// The server could not be kept running.
    Failed {
        /// Why the supervisor gave up.
        reason: String,
    },
}

/// What happened during a [`Supervisor::tick`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The overall state changed.
    StateChanged(State),
    /// A child was spawned.
    Started {
        /// Child name.
        name: String,
        /// Its process id.
        pid: u32,
    },
    /// A child became ready.
    Ready {
        /// Child name.
        name: String,
    },
    /// A child exited.
    Exited {
        /// Child name.
        name: String,
        /// `exit 1`, `signal 9`…
        status: String,
        /// How long it ran.
        uptime: Duration,
    },
    /// A restart is scheduled.
    RestartScheduled {
        /// Child name.
        name: String,
        /// After this long.
        after: Duration,
    },
    /// The supervisor stopped trying to keep this child alive.
    GaveUp {
        /// Child name.
        name: String,
        /// Why.
        reason: String,
    },
    /// A line of output.
    Log(LogLine),
}

#[derive(Default)]
struct StopProgress {
    began: Option<Instant>,
    term_sent: bool,
    killed: bool,
}

struct Managed {
    spec: ChildSpec,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    started: Option<Instant>,
    ready: bool,
    failures: u32,
    restart_at: Option<Instant>,
    gave_up: Option<String>,
    stop: StopProgress,
}

impl Managed {
    fn new(spec: ChildSpec) -> Self {
        Self {
            spec,
            child: None,
            stdin: None,
            started: None,
            ready: false,
            failures: 0,
            restart_at: None,
            gave_up: None,
            stop: StopProgress::default(),
        }
    }

    fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    fn up(&self) -> bool {
        self.child.is_some() && self.ready
    }

    fn within_start_window(&self, now: Instant, policy: &Policy) -> bool {
        self.child.is_some()
            && !self.ready
            && self
                .started
                .is_some_and(|s| now.duration_since(s) < policy.start_timeout)
    }
}

fn describe(status: ExitStatus) -> String {
    use std::os::unix::process::ExitStatusExt;
    match (status.code(), status.signal()) {
        (Some(code), _) => format!("exit {code}"),
        (None, Some(signal)) => format!("signal {signal}"),
        _ => "unknown".to_owned(),
    }
}

fn backoff(policy: &Policy, failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(16);
    policy
        .backoff_initial
        .saturating_mul(1 << doublings)
        .min(policy.backoff_max)
}

const MAX_LINE: usize = 8192;

fn pump(mut source: impl Read, name: String, stream: Stream, pid: u32, tx: Sender<LogLine>) {
    let mut buffer = [0_u8; 4096];
    let mut line: Vec<u8> = Vec::new();
    let flush = |line: &mut Vec<u8>| -> bool {
        let mut text = String::from_utf8_lossy(line).into_owned();
        line.clear();
        if text.ends_with('\r') {
            text.pop();
        }
        tx.send(LogLine {
            source: name.clone(),
            stream,
            text,
            pid,
        })
        .is_ok()
    };
    loop {
        match source.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                for &byte in &buffer[..read] {
                    if byte == b'\n' || line.len() >= MAX_LINE {
                        if !flush(&mut line) {
                            return;
                        }
                        if byte == b'\n' {
                            continue;
                        }
                    }
                    line.push(byte);
                }
            }
        }
    }
    if !line.is_empty() {
        flush(&mut line);
    }
}

/// Keeps the capture helper and the server alive.
pub struct Supervisor {
    policy: Policy,
    capture: Option<Managed>,
    server: Managed,
    wanted: bool,
    state: State,
    ring: VecDeque<LogLine>,
    tx: Sender<LogLine>,
    rx: Receiver<LogLine>,
    file: Option<RotatingLog>,
    events: Vec<Event>,
}

impl Supervisor {
    /// A supervisor that is stopped until [`start`](Self::start).
    pub fn new(capture: Option<ChildSpec>, server: ChildSpec, policy: Policy) -> Self {
        let (tx, rx) = channel();
        Self {
            policy,
            capture: capture.map(Managed::new),
            server: Managed::new(server),
            wanted: false,
            state: State::Stopped,
            ring: VecDeque::new(),
            tx,
            rx,
            file: None,
            events: Vec::new(),
        }
    }

    /// Also writes every log line and state change to a rotated file.
    pub fn with_log_file(mut self, file: RotatingLog) -> Self {
        self.file = Some(file);
        self
    }

    /// Current state.
    pub fn state(&self) -> &State {
        &self.state
    }

    /// Whether the supervisor is meant to be running things.
    pub fn wanted(&self) -> bool {
        self.wanted
    }

    /// The last log lines, oldest first.
    pub fn log(&self) -> impl Iterator<Item = &LogLine> {
        self.ring.iter()
    }

    /// Process id of the server, while it runs.
    pub fn server_pid(&self) -> Option<u32> {
        self.server.pid()
    }

    /// Process id of the capture helper, while it runs.
    pub fn capture_pid(&self) -> Option<u32> {
        self.capture.as_ref().and_then(Managed::pid)
    }

    /// Wants everything running. Clears failures so a manual start retries a child that was given up on.
    pub fn start(&mut self) {
        self.wanted = true;
        for managed in self
            .capture
            .iter_mut()
            .chain(std::iter::once(&mut self.server))
        {
            managed.failures = 0;
            managed.gave_up = None;
            managed.restart_at = None;
            managed.stop = StopProgress::default();
        }
    }

    /// Wants everything stopped: server first (asked to `quit`), then capture (SIGTERM).
    pub fn stop(&mut self) {
        self.wanted = false;
    }

    /// Stops and waits up to `timeout`, handing every event to `on_event`; anything still alive
    /// afterwards is killed. True when everything had stopped by the deadline.
    pub fn shutdown_with(&mut self, timeout: Duration, mut on_event: impl FnMut(&Event)) -> bool {
        self.stop();
        let deadline = Instant::now() + timeout;
        loop {
            for event in self.tick(Instant::now()) {
                on_event(&event);
            }
            if matches!(self.state, State::Stopped) || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let clean = matches!(self.state, State::Stopped);
        self.kill_all();
        clean
    }

    /// [`shutdown_with`](Self::shutdown_with) that ignores the events.
    pub fn shutdown(&mut self, timeout: Duration) -> bool {
        self.shutdown_with(timeout, |_| {})
    }

    fn kill_all(&mut self) {
        for managed in self
            .capture
            .iter_mut()
            .chain(std::iter::once(&mut self.server))
        {
            if let Some(mut child) = managed.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
            managed.stdin = None;
            managed.ready = false;
        }
        self.state = State::Stopped;
    }

    fn note(&mut self, text: String) {
        let line = LogLine {
            source: "hub".into(),
            stream: Stream::Hub,
            text,
            pid: 0,
        };
        self.record(line);
    }

    fn record(&mut self, line: LogLine) {
        if let Some(file) = &mut self.file {
            let _ = file.append(&format!(
                "{} [{}] {}",
                utc_stamp(SystemTime::now()),
                line.source,
                line.text
            ));
        }
        if self.ring.len() >= self.policy.log_capacity {
            self.ring.pop_front();
        }
        self.ring.push_back(line.clone());
        self.events.push(Event::Log(line));
    }

    fn drain_logs(&mut self) {
        while let Ok(line) = self.rx.try_recv() {
            let ready_name = [self.capture.as_ref(), Some(&self.server)]
                .into_iter()
                .flatten()
                .find(|m| m.spec.name == line.source && m.pid() == Some(line.pid) && !m.ready)
                .filter(|m| matches!(&m.spec.ready, Ready::StdoutPrefix(prefix) if line.text.starts_with(prefix.as_str())))
                .map(|m| m.spec.name.clone());
            self.record(line);
            if let Some(name) = ready_name {
                self.mark_ready(&name);
            }
        }
    }

    fn managed_mut(&mut self, name: &str) -> Option<&mut Managed> {
        if self.server.spec.name == name {
            return Some(&mut self.server);
        }
        self.capture.as_mut().filter(|c| c.spec.name == name)
    }

    fn mark_ready(&mut self, name: &str) {
        if let Some(managed) = self.managed_mut(name) {
            managed.ready = true;
            self.events.push(Event::Ready {
                name: name.to_owned(),
            });
        }
    }

    fn spawn(&mut self, which: usize, now: Instant) {
        let tx = self.tx.clone();
        let managed = if which == 0 {
            self.capture.as_mut().expect("capture")
        } else {
            &mut self.server
        };
        let spec = managed.spec.clone();
        if let Ready::PathExists(path) = &spec.ready {
            clear_stale_socket(path);
        }
        let mut command = Command::new(&spec.program);
        command
            .args(&spec.args)
            .envs(spec.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Its own process group: Ctrl-C in the terminal reaches the hub, which stops the
            // children in order instead of every process dying at once.
            .process_group(0);
        match command.spawn() {
            Ok(mut child) => {
                let pid = child.id();
                managed.stdin = child.stdin.take();
                if let Some(out) = child.stdout.take() {
                    let (name, tx) = (spec.name.clone(), tx.clone());
                    std::thread::spawn(move || pump(out, name, Stream::Stdout, pid, tx));
                }
                if let Some(err) = child.stderr.take() {
                    let name = spec.name.clone();
                    std::thread::spawn(move || pump(err, name, Stream::Stderr, pid, tx));
                }
                managed.child = Some(child);
                managed.started = Some(now);
                managed.ready = matches!(spec.ready, Ready::Immediately);
                managed.restart_at = None;
                managed.stop = StopProgress::default();
                self.events.push(Event::Started {
                    name: spec.name.clone(),
                    pid,
                });
                if matches!(spec.ready, Ready::Immediately) {
                    self.events.push(Event::Ready { name: spec.name });
                }
            }
            Err(error) => {
                // Missing or not executable: retrying cannot fix it.
                let reason = format!("cannot start {}: {error}", spec.program.display());
                managed.gave_up = Some(reason.clone());
                self.note(reason.clone());
                self.events.push(Event::GaveUp {
                    name: spec.name,
                    reason,
                });
            }
        }
    }

    fn reap(&mut self, now: Instant) {
        for which in 0..2 {
            let wanted = self.wanted;
            let policy = self.policy.clone();
            let managed = if which == 0 {
                match self.capture.as_mut() {
                    Some(m) => m,
                    None => continue,
                }
            } else {
                &mut self.server
            };
            let Some(Ok(Some(status))) = managed.child.as_mut().map(Child::try_wait) else {
                continue;
            };
            let uptime = managed
                .started
                .map_or(Duration::ZERO, |s| now.duration_since(s));
            let name = managed.spec.name.clone();
            managed.child = None;
            managed.stdin = None;
            managed.ready = false;
            managed.stop = StopProgress::default();
            let mut extra = Vec::new();
            extra.push(Event::Exited {
                name: name.clone(),
                status: describe(status),
                uptime,
            });
            if wanted && managed.gave_up.is_none() {
                if uptime >= policy.stable_after {
                    managed.failures = 0;
                }
                managed.failures += 1;
                if managed.failures > policy.max_failures {
                    let reason = format!(
                        "{name} failed {} times in a row (last: {})",
                        managed.failures,
                        describe(status)
                    );
                    managed.gave_up = Some(reason.clone());
                    extra.push(Event::GaveUp {
                        name: name.clone(),
                        reason,
                    });
                } else {
                    let after = backoff(&policy, managed.failures);
                    managed.restart_at = Some(now + after);
                    extra.push(Event::RestartScheduled {
                        name: name.clone(),
                        after,
                    });
                }
            }
            for event in &extra {
                match event {
                    Event::Exited { status, uptime, .. } => self.note(format!(
                        "{name} exited ({status}) after {:.1}s",
                        uptime.as_secs_f32()
                    )),
                    Event::RestartScheduled { after, .. } => {
                        self.note(format!("restarting {name} in {:.1}s", after.as_secs_f32()))
                    }
                    Event::GaveUp { reason, .. } => self.note(reason.clone()),
                    _ => {}
                }
            }
            self.events.extend(extra);
        }
    }

    fn check_ready(&mut self, now: Instant) {
        let policy = self.policy.clone();
        let mut ready = Vec::new();
        let mut timed_out = Vec::new();
        for managed in self
            .capture
            .iter_mut()
            .chain(std::iter::once(&mut self.server))
        {
            if managed.child.is_none() || managed.ready {
                continue;
            }
            if matches!(&managed.spec.ready, Ready::PathExists(path) if path.exists()) {
                ready.push(managed.spec.name.clone());
            } else if managed
                .started
                .is_some_and(|s| now.duration_since(s) >= policy.start_timeout)
            {
                if let Some(child) = managed.child.as_mut() {
                    let _ = child.kill();
                }
                timed_out.push(managed.spec.name.clone());
            }
        }
        for name in ready {
            self.mark_ready(&name);
        }
        for name in timed_out {
            self.note(format!(
                "{name} was not ready after {}s, killing it",
                policy.start_timeout.as_secs()
            ));
        }
    }

    fn start_if_due(&mut self, which: usize, now: Instant) {
        let managed = if which == 0 {
            self.capture.as_ref()
        } else {
            Some(&self.server)
        };
        let due = managed.is_some_and(|m| {
            m.child.is_none() && m.gave_up.is_none() && m.restart_at.is_none_or(|t| now >= t)
        });
        if due {
            self.spawn(which, now);
        }
    }

    fn advance_start(&mut self, now: Instant) {
        self.start_if_due(0, now);
        // The server waits for a capture helper that is still coming up, but never for one
        // that is down or gave up: a PC without capture still serves the headset.
        let capture_coming_up = self
            .capture
            .as_ref()
            .is_some_and(|c| c.within_start_window(now, &self.policy));
        if !capture_coming_up {
            self.start_if_due(1, now);
        }
    }

    fn stop_child(managed: &mut Managed, now: Instant, grace: Duration, quit_line: Option<&str>) {
        let Some(pid) = managed.pid() else { return };
        let began = *managed.stop.began.get_or_insert_with(|| {
            if let (Some(line), Some(mut stdin)) = (quit_line, managed.stdin.take()) {
                let _ = stdin.write_all(line.as_bytes());
                let _ = stdin.flush();
            }
            now
        });
        // Without a graceful channel, ask with SIGTERM right away.
        let term_after = if quit_line.is_some() {
            grace / 2
        } else {
            Duration::ZERO
        };
        let elapsed = now.duration_since(began);
        if !managed.stop.term_sent && elapsed >= term_after {
            managed.stop.term_sent = true;
            signal::send(pid, Signal::Term);
        }
        if !managed.stop.killed && elapsed >= grace {
            managed.stop.killed = true;
            signal::send(pid, Signal::Kill);
        }
    }

    fn advance_stop(&mut self, now: Instant) {
        let grace = self.policy.stop_grace;
        Self::stop_child(&mut self.server, now, grace, Some("quit\n"));
        // Capture goes down after the server that uses it, unless the server is stuck.
        let server_gone = self.server.child.is_none() || self.server.stop.killed;
        if let Some(capture) = self.capture.as_mut().filter(|_| server_gone) {
            Self::stop_child(capture, now, grace, None);
        }
    }

    fn refresh_state(&mut self) {
        let any_child =
            self.server.child.is_some() || self.capture.as_ref().is_some_and(|c| c.child.is_some());
        let next = if !self.wanted {
            if any_child {
                State::Stopping
            } else {
                State::Stopped
            }
        } else if let Some(reason) = &self.server.gave_up {
            State::Failed {
                reason: reason.clone(),
            }
        } else if self.server.up() {
            match &self.capture {
                Some(capture) if !capture.up() => State::Degraded {
                    reason: capture
                        .gave_up
                        .clone()
                        .unwrap_or_else(|| "the capture helper is not running".to_owned()),
                },
                _ => State::Running,
            }
        } else {
            State::Starting
        };
        if next != self.state {
            self.state = next.clone();
            self.note(format!("state: {next:?}"));
            self.events.push(Event::StateChanged(next));
        }
    }

    /// Does everything that is due at `now` and returns what happened.
    pub fn tick(&mut self, now: Instant) -> Vec<Event> {
        self.drain_logs();
        self.reap(now);
        self.check_ready(now);
        if self.wanted {
            self.advance_start(now);
        } else {
            self.advance_stop(now);
        }
        self.drain_logs();
        self.refresh_state();
        std::mem::take(&mut self.events)
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        // Never leave orphans behind if the owner goes away without `shutdown`.
        self.kill_all();
    }
}

/// How the standard pair of processes is started.
#[derive(Clone, Debug, Default)]
pub struct RunOptions {
    /// Replaces `~/.local/share/snailxr/current/bin/snail-server`.
    pub server_bin: Option<PathBuf>,
    /// Replaces `/usr/local/libexec/snailxr/snail-capture`.
    pub capture_bin: Option<PathBuf>,
    /// Do not start the capture helper (and tell the server there is no desktop).
    pub no_capture: bool,
    /// Start even when something already listens on the control port.
    pub force: bool,
    /// Extra arguments for `snail-server serve`.
    pub server_args: Vec<OsString>,
    /// Ask the server to publish its events here (`--events-socket`); the daemon reads them.
    pub events_socket: Option<PathBuf>,
}

/// The standard capture + server pair for this user's settings.
pub fn standard_specs(
    paths: &Paths,
    config: &HubConfig,
    options: &RunOptions,
) -> (Option<ChildSpec>, ChildSpec) {
    let capture_on = config.capture_enabled && !options.no_capture;
    let capture = capture_on.then(|| ChildSpec {
        name: "capture".into(),
        program: options
            .capture_bin
            .clone()
            .unwrap_or_else(|| paths.capture_helper()),
        args: vec!["serve".into()],
        env: Vec::new(),
        ready: Ready::PathExists(paths.capture_socket()),
    });
    let mut args: Vec<OsString> = vec!["serve".into()];
    if let Some(name) = &config.server_name {
        args.push("--name".into());
        args.push(name.into());
    }
    if !capture_on {
        args.push("--no-desktop".into());
    }
    if let Some(socket) = &options.events_socket {
        args.push("--events-socket".into());
        args.push(socket.into());
    }
    args.extend(options.server_args.iter().cloned());
    let server = ChildSpec {
        name: "server".into(),
        program: options
            .server_bin
            .clone()
            .unwrap_or_else(|| paths.server_bin()),
        args,
        env: Vec::new(),
        ready: Ready::StdoutPrefix("READY".into()),
    };
    (capture, server)
}

fn clear_stale_socket(path: &std::path::Path) {
    use std::os::unix::fs::FileTypeExt;
    use std::os::unix::net::UnixStream;
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    if !meta.file_type().is_socket() {
        return;
    }
    if let Err(err) = UnixStream::connect(path) {
        if err.kind() == std::io::ErrorKind::ConnectionRefused {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_and_caps() {
        let policy = Policy::default();
        let seconds: Vec<u64> = (1..=8).map(|n| backoff(&policy, n).as_secs()).collect();
        assert_eq!(seconds, [1, 2, 4, 8, 16, 30, 30, 30]);
        assert_eq!(backoff(&policy, 0), policy.backoff_initial);
        assert_eq!(backoff(&policy, u32::MAX), policy.backoff_max);
    }

    #[test]
    fn long_and_split_lines_are_bounded_and_ordered() {
        let (tx, rx) = channel();
        let mut input = vec![b'x'; MAX_LINE + 10];
        input.extend(b"\nsecond\r\nlast");
        pump(&input[..], "t".into(), Stream::Stdout, 7, tx);
        let lines: Vec<String> = rx.iter().map(|l| l.text).collect();
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert_eq!(lines[0].len(), MAX_LINE);
        assert_eq!(&lines[1..], ["xxxxxxxxxx", "second", "last"]);
    }

    #[test]
    fn standard_specs_follow_the_settings() {
        let paths = Paths::from_lookup(|k| (k == "HOME").then(|| "/home/ana".to_owned())).unwrap();
        let (mut config, _) = HubConfig::parse("server_name = Mi PC\n");
        let (capture, server) = standard_specs(&paths, &config, &RunOptions::default());
        assert_eq!(
            capture.unwrap().program,
            PathBuf::from("/usr/local/libexec/snailxr/snail-capture")
        );
        assert_eq!(server.args, ["serve", "--name", "Mi PC"]);
        config.capture_enabled = false;
        let (capture, server) = standard_specs(&paths, &config, &RunOptions::default());
        assert!(capture.is_none());
        assert!(server.args.iter().any(|a| a == "--no-desktop"));
    }
}

//! The thread that talks to the daemon, so the window never waits on a socket.
//!
//! The window sends [`Command`]s and receives [`Update`]s; every call to the daemon has a
//! timeout (`snail_hub_core::daemon`), so a stuck daemon shows up as "lost", not as a frozen
//! window.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use snail_hub_core::autostart::{self, Env};
use snail_hub_core::daemon::{self, Client, DaemonStatus, LogEntry, PairedHeadset};
use snail_hub_core::obs_plugin::{self, Places};
use snail_hub_core::paths::Paths;
use snail_hub_core::payload::{self, Installed, Payload};
use snail_hub_core::preflight::{self, Report};
use snail_hub_core::roblox_vr;
use snail_hub_core::scripts::{self, Prepared, Selection};
use snail_hub_core::server_link::Settings;
use snail_hub_core::system::RealSystem;
use snail_hub_core::usb;

use crate::model::Setup;

/// How often the daemon is asked for its status.
const POLL: Duration = Duration::from_millis(500);
/// How often the PC checks (firewall, helper, …) are repeated.
const REPORT_EVERY: Duration = Duration::from_secs(10);
/// How often the settings of a running server are read again: the headset changes them too.
const SETTINGS_EVERY: Duration = Duration::from_secs(3);
/// A server that has just started says it is there a moment before it takes questions: until this
/// long has passed without an answer, nothing is wrong.
const SETTINGS_PATIENCE: Duration = Duration::from_secs(6);
/// How long a fresh daemon may take to answer.
const BOOT_WAIT: Duration = Duration::from_secs(8);
/// A daemon that went away is only brought back this often.
const RESPAWN_EVERY: Duration = Duration::from_secs(5);
/// How long the daemon may take to stop the server and exit.
const QUIT_WAIT: Duration = Duration::from_secs(14);
/// Log lines asked from the daemon per poll are small; this bounds what the window keeps.
pub const LOG_KEEP: usize = 600;

/// What the window asks of the worker.
#[derive(Debug)]
pub enum Command {
    /// Start the server (and the capture helper).
    Start,
    /// Stop them, leaving the daemon up.
    Stop,
    /// Unpair one headset (hex id).
    Forget(String),
    /// Unpair every headset.
    ResetPairings,
    /// Read the paired headsets again.
    RefreshPaired,
    /// Change a server setting. Answered with one [`Update::Saved`].
    Set(String, String),
    /// Install the release this app came in, then start.
    Install,
    /// Make Steam's games use SnailXR again.
    Register,
    /// Run the PC checks now.
    Recheck,
    /// Start the daemon with the session (`true`) or no longer (`false`).
    Autostart(bool),
    /// Disable the tarball install's units that would start a second server.
    AutostartFix,
    /// Install the OBS source (`true`) or remove it (`false`).
    ObsPlugin(bool),
    /// Download/update the Roblox VR companion if needed and prepare Roblox in one click.
    SetupRobloxVr,
    /// Launch Roblox VR over SnailXR's native OpenXR runtime.
    LaunchRobloxVr,
    /// Remove the user-installed Roblox VR companion package.
    UninstallRobloxVr,
    /// Prepare the USB cable (forward ports via `adb reverse`) and open SnailXR on the headset.
    ConnectUsb,
    /// Prepare the administrator steps that would fix what the checks found.
    PrepareScript,
    /// Stop everything, end the daemon and report [`Update::Gone`].
    QuitDaemon,
    /// The window is closing and the daemon stays: end this thread.
    Detach,
}

/// What the worker tells the window.
#[derive(Debug)]
pub enum Update {
    /// How the installation stands.
    Setup(Setup),
    /// A fresh daemon is being started.
    Booting,
    /// The daemon's status.
    Status(Box<DaemonStatus>, Instant),
    /// New log lines, oldest first.
    Log(Vec<LogEntry>),
    /// The paired headsets, or why they could not be read.
    Paired(Result<Vec<PairedHeadset>, String>),
    /// The server's settings, or why they could not be read.
    Settings(Result<Settings, String>),
    /// A change of a setting was saved, or refused.
    Saved(Result<(), String>),
    /// The administrator steps; `None` when nothing needs them.
    Script(Option<Result<Prepared, String>>),
    /// Result of the PC checks.
    Report(Box<Report>),
    /// How starting with the session stands.
    Autostart(Box<autostart::Status>),
    /// How the OBS source stands.
    ObsPlugin(Box<obs_plugin::Status>),
    /// How the optional Roblox VR companion bridge stands.
    RobloxVr(Box<roblox_vr::Status>),
    /// Live progress stage while the one-click Roblox VR setup is running.
    RobloxVrStage(Option<roblox_vr::SetupStage>),
    /// The daemon cannot be reached.
    Lost(String),
    /// Something the user did worked (`true`) or failed, in words.
    Notice(bool, String),
    /// The 1-click USB connect attempt finished.
    UsbConnectDone,
    /// The daemon ended (after [`Command::QuitDaemon`]).
    Gone,
}

/// Where the window learns that there is something to read.
pub trait Wake: Send + Sync + 'static {
    /// Ask the UI thread to drain the updates.
    fn wake(&self);
}

struct Worker<W: Wake> {
    paths: Paths,
    client: Client,
    exe: PathBuf,
    /// The release this app came in; `None` in a development build.
    release: Option<Payload>,
    /// Nothing is installed yet, so there is no daemon to talk to.
    waiting: bool,
    updates: Sender<Update>,
    waker: Arc<W>,
    /// Guards against starting two one-click Roblox VR setups at the same time.
    roblox_setup_running: Arc<AtomicBool>,
    /// What the daemon said last about the server, and about the headset.
    state: String,
    headset: bool,
    log_cursor: u64,
    last_daemon_pid: Option<u32>,
    /// The running server the settings were last read from, and when.
    settings_of: (Option<u32>, Instant),
    /// Whether the last settings read succeeded.
    settings_ok: bool,
    /// Since when they cannot be read.
    settings_failing: Option<Instant>,
    /// What the last checks say is missing.
    missing: Selection,
}

/// What fails since `since` may still be a server on its way up.
fn young(since: Instant) -> bool {
    since.elapsed() < SETTINGS_PATIENCE
}

impl<W: Wake> Worker<W> {
    fn send(&self, update: Update) {
        if self.updates.send(update).is_ok() {
            self.waker.wake();
        }
    }

    /// Says how it went. With an empty `ok`, only when it went wrong: the window already shows
    /// the rest.
    fn notice(&self, result: Result<(), String>, ok: &str) {
        match result {
            Ok(()) if ok.is_empty() => {}
            Ok(()) => self.send(Update::Notice(true, ok.to_owned())),
            Err(error) => self.send(Update::Notice(false, error)),
        }
    }

    /// Installs this app's release. An update that fails leaves the one there was.
    fn install(&mut self) {
        let Some(release) = &self.release else {
            return;
        };
        self.send(Update::Setup(Setup::Installing));
        let update = release.installed(&self.paths) != Installed::Nothing;
        let has_prev_hub = update && self.paths.hub_bin().is_file();
        match release.install() {
            Ok(warning) => {
                self.waiting = false;
                self.send(Update::Setup(Setup::Done));
                if let Some(warning) = warning {
                    self.send(Update::Notice(false, warning));
                } else if update {
                    let old = self.client.status().is_ok_and(|s| busy(&s.state));
                    let then = if old { UPDATED_LATER } else { UPDATED };
                    let text = format!("SnailXR {}{then}", release.version());
                    self.send(Update::Notice(true, text));
                }
            }
            Err(error) if has_prev_hub => {
                self.send(Update::Setup(Setup::Done));
                self.send(Update::Notice(false, error));
            }
            Err(error) => {
                self.waiting = true;
                self.send(Update::Setup(Setup::Failed(error)));
            }
        }
    }

    /// Ends a daemon of another build when no server depends on it: what is opened is what runs.
    fn retire(&self) {
        if self.release.is_none() {
            return;
        }
        let Ok(status) = self.client.status() else {
            return;
        };
        let runs = std::fs::read_link(format!("/proc/{}/exe", status.daemon_pid));
        let ours = self.paths.hub_bin().canonicalize();
        let same = matches!((runs, ours), (Ok(runs), Ok(ours)) if runs == ours);
        if !same && !busy(&status.state) && self.client.quit().is_ok() {
            self.wait_for_the_end();
        }
    }

    fn wait_for_the_end(&self) {
        let deadline = Instant::now() + QUIT_WAIT;
        while self.client.alive() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Everything the window shows besides the status.
    fn refresh_all(&mut self) {
        self.poll();
        self.recheck();
        self.autostart(None);
        self.obs_plugin(None);
        self.roblox_vr(false);
        self.refresh_paired();
        if self.settings_of.0.is_none() {
            self.refresh_settings(None);
        }
    }

    /// Brings the daemon up if nothing answers. `autostart`: start the server with it.
    fn ensure(&mut self, autostart: bool) -> Result<(), String> {
        if self.client.alive() {
            return Ok(());
        }
        let exe = match &self.release {
            Some(release) if release.installed(&self.paths) == Installed::Nothing => {
                self.waiting = true;
                self.send(Update::Setup(Setup::Missing));
                return Ok(());
            }
            Some(_) => self.paths.hub_bin(),
            None => self.exe.clone(),
        };
        self.log_cursor = 0;
        self.send(Update::Booting);
        let mut args: Vec<OsString> = vec!["--daemon".into()];
        if !autostart {
            args.push("--no-autostart".into());
        }
        daemon::ensure_running(&self.paths, &exe, &args, BOOT_WAIT).map(|_| ())
    }

    fn poll(&mut self) -> bool {
        let status = match self.client.status() {
            Ok(status) => status,
            Err(error) => {
                self.send(Update::Lost(error));
                return false;
            }
        };
        // A restarted daemon numbers its log from 1 again.
        if self
            .last_daemon_pid
            .is_some_and(|prev| prev != status.daemon_pid)
            || status.log_end < self.log_cursor
        {
            self.log_cursor = 0;
        }
        let daemon_changed = self.last_daemon_pid != Some(status.daemon_pid);
        self.last_daemon_pid = Some(status.daemon_pid);
        self.state.clone_from(&status.state);
        // It may have been paired just now.
        let headset = status.headset.is_some();
        if headset && !self.headset {
            self.refresh_paired();
        }
        self.headset = headset;
        if daemon_changed {
            self.settings_failing = None;
            self.settings_ok = false;
        }
        let end = status.log_end;
        // The events channel comes up a moment after the process; only then does it answer.
        let server = status.server_pid.filter(|_| status.events);
        let (of, at) = self.settings_of;
        if server != of
            || daemon_changed
            || self.settings_failing.is_some_and(young)
            || ((server.is_some() || !self.settings_ok) && at.elapsed() >= SETTINGS_EVERY)
        {
            self.refresh_settings(server);
        }
        self.send(Update::Status(Box::new(status), Instant::now()));
        if end > self.log_cursor {
            match self.client.log_since(self.log_cursor) {
                Ok((lines, cursor)) => {
                    self.log_cursor = cursor;
                    if !lines.is_empty() {
                        self.send(Update::Log(lines));
                    }
                }
                Err(error) => self.send(Update::Lost(error)),
            }
        }
        true
    }

    fn refresh_paired(&self) {
        self.send(Update::Paired(self.client.paired()));
    }

    fn refresh_settings(&mut self, server: Option<u32>) {
        self.settings_of = (server, Instant::now());
        let settings = self.client.settings();
        self.settings_ok = settings.is_ok();
        if self.settings_ok {
            self.settings_failing = None;
        } else if young(*self.settings_failing.get_or_insert_with(Instant::now)) {
            return;
        }
        self.send(Update::Settings(settings));
    }

    fn recheck(&mut self) {
        let report = preflight::run(&RealSystem, &self.paths);
        let missed = self.missing;
        self.missing = scripts::selection_for(&report);
        self.send(Update::Report(Box::new(report)));
        // The permission was just given: the capture that had given up can start now.
        if missed.capture && !self.missing.capture && self.state == "degraded" {
            self.notice(self.client.start(), "");
        }
    }

    fn prepare_script(&self) {
        let script = (self.missing != Selection::default()).then(|| {
            match scripts::prepare(&RealSystem, &self.paths, self.missing, None) {
                Err(err) if err.contains("local network is unknown") => {
                    if self.missing.capture || self.missing.uinput || self.missing.standable_ports {
                        let without_fw = Selection {
                            firewall: false,
                            ..self.missing
                        };
                        scripts::prepare(&RealSystem, &self.paths, without_fw, None)
                    } else {
                        Err("Connect this PC to the headset's local network so the firewall rule knows which network to allow".to_owned())
                    }
                }
                other => other,
            }
        });
        self.send(Update::Script(script));
    }

    /// Reads how starting with the session stands. `change`: switch it on or off first.
    fn autostart(&mut self, change: Option<bool>) {
        let env = Env::from_process();
        let mut result = Ok(());
        if let Some(on) = change {
            let done = if on {
                autostart::enable(&RealSystem, &self.paths, &env)
            } else {
                autostart::disable(&RealSystem, &self.paths, &env)
            };
            result = done.map(drop);
        }
        let mut status = autostart::status(&RealSystem, &self.paths, &env);
        // An entry written by an older version (another path, another contents) is fixed
        // quietly: the user already asked for it.
        if change.is_none() && status.enabled && status.stale {
            if let Ok(fixed) = autostart::enable(&RealSystem, &self.paths, &env) {
                status = fixed;
            }
        }
        self.send(Update::Autostart(Box::new(status)));
        if change.is_some() {
            self.notice(result, "");
        }
    }

    /// Reads how the OBS source stands. `change`: install or remove it first.
    fn obs_plugin(&mut self, change: Option<bool>) {
        let places = Places::from_process(&self.paths);
        let source = obs_plugin::find_source(&self.paths, &self.exe);
        let source = source.as_deref();
        let result = match change {
            Some(true) => obs_plugin::install(&RealSystem, &places, source).map(drop),
            Some(false) => obs_plugin::uninstall(&RealSystem, &places, source).map(drop),
            None => Ok(()),
        };
        let mut status = obs_plugin::status(&places, source);
        // Installed by an older release, or OBS appeared in the other form since: the user
        // already asked for it, so it follows quietly.
        if change.is_none() && status.stale() && source.is_some() {
            if let Ok(fixed) = obs_plugin::install(&RealSystem, &places, source) {
                status = fixed;
            }
        }
        self.send(Update::ObsPlugin(Box::new(status)));
        match change {
            Some(true) => self.notice(result, OBS_INSTALLED),
            Some(false) => self.notice(result, OBS_REMOVED),
            None => {}
        }
    }

    fn roblox_vr(&mut self, launch: bool) {
        let places = roblox_vr::Places::from_process(&self.paths, &self.exe);
        if launch {
            let result = roblox_vr::launch_vr(&places, "balanced");
            self.notice(result, ROBLOX_LAUNCHED);
        }
        let status = roblox_vr::status(&places);
        self.send(Update::RobloxVr(Box::new(status)));
    }

    fn setup_roblox_vr(&mut self) {
        if self.roblox_setup_running.swap(true, Ordering::AcqRel) {
            return;
        }
        let places = roblox_vr::Places::from_process(&self.paths, &self.exe);
        let updates = self.updates.clone();
        let waker = Arc::clone(&self.waker);
        let running = Arc::clone(&self.roblox_setup_running);
        let _ = std::thread::Builder::new()
            .name("roblox-vr-setup".into())
            .spawn(move || {
                let emit = |update: Update| {
                    if updates.send(update).is_ok() {
                        waker.wake();
                    }
                };
                let outcome = roblox_vr::setup(&places, |stage| {
                    emit(Update::RobloxVrStage(Some(stage)));
                });
                emit(Update::RobloxVrStage(None));
                match outcome {
                    Ok(status) => {
                        emit(Update::RobloxVr(Box::new(status)));
                        emit(Update::Notice(true, ROBLOX_READY.to_owned()));
                    }
                    Err(error) => {
                        let status = roblox_vr::status(&places);
                        emit(Update::RobloxVr(Box::new(status)));
                        emit(Update::Notice(false, error));
                    }
                }
                running.store(false, Ordering::Release);
            });
    }

    fn uninstall_roblox_vr(&mut self) {
        let places = roblox_vr::Places::from_process(&self.paths, &self.exe);
        match roblox_vr::uninstall(&places) {
            Ok(status) => {
                self.send(Update::RobloxVr(Box::new(status)));
                self.send(Update::Notice(true, ROBLOX_REMOVED.to_owned()));
            }
            Err(error) => {
                let status = roblox_vr::status(&places);
                self.send(Update::RobloxVr(Box::new(status)));
                self.send(Update::Notice(false, error));
            }
        }
    }

    fn autostart_fix(&mut self) {
        let env = Env::from_process();
        let result = autostart::resolve_conflicts(&RealSystem, &self.paths, &env);
        let status = match &result {
            Ok(status) => status.clone(),
            Err(_) => autostart::status(&RealSystem, &self.paths, &env),
        };
        self.send(Update::Autostart(Box::new(status)));
        self.notice(result.map(drop), "");
    }

    fn connect_usb(&mut self) {
        if !busy(&self.state) {
            self.retire();
            if let Err(error) = self.ensure(false).and_then(|()| self.client.start()) {
                self.send(Update::UsbConnectDone);
                self.notice(Err(error), "");
                return;
            }
        }
        let result = usb::connect(&RealSystem);
        self.send(Update::UsbConnectDone);
        match result {
            Ok(outcome) => {
                let ok = if outcome.launched {
                    USB_CONNECTED
                } else {
                    USB_READY
                };
                self.notice(Ok(()), ok);
            }
            Err(error) => self.notice(Err(error), ""),
        }
    }

    /// Returns false when the thread must end.
    fn handle(&mut self, command: Command) -> bool {
        match command {
            Command::Start => {
                // After an update the old daemon stays until its server stops.
                self.retire();
                let result = self.ensure(false).and_then(|()| self.client.start());
                self.notice(result, "");
            }
            Command::Stop => self.notice(self.client.stop(), ""),
            Command::Forget(id) => {
                let result = self.client.forget(&id);
                self.notice(result, "Headset forgotten");
                self.refresh_paired();
            }
            Command::ResetPairings => {
                let result = self.client.reset_pairings();
                self.notice(result, "All headsets forgotten");
                self.refresh_paired();
            }
            Command::RefreshPaired => self.refresh_paired(),
            Command::Set(name, value) => {
                let result = self.client.set(&name, &value);
                self.send(Update::Saved(result));
                self.refresh_settings(self.settings_of.0);
            }
            Command::Install => {
                self.install();
                if !self.waiting {
                    let result = self.ensure(true);
                    self.notice(result, "");
                    self.refresh_all();
                }
            }
            Command::Register => {
                self.notice(payload::register(&self.paths), REGISTERED);
                self.recheck();
            }
            Command::Recheck => {
                self.recheck();
                self.autostart(None);
                self.obs_plugin(None);
                self.roblox_vr(false);
            }
            Command::Autostart(on) => self.autostart(Some(on)),
            Command::AutostartFix => self.autostart_fix(),
            Command::ObsPlugin(on) => self.obs_plugin(Some(on)),
            Command::SetupRobloxVr => self.setup_roblox_vr(),
            Command::LaunchRobloxVr => self.roblox_vr(true),
            Command::UninstallRobloxVr => self.uninstall_roblox_vr(),
            Command::ConnectUsb => self.connect_usb(),
            Command::PrepareScript => self.prepare_script(),
            Command::QuitDaemon => {
                let asked = self.client.quit();
                if asked.is_err() && !self.client.alive() {
                    self.send(Update::Gone);
                    return false;
                }
                self.notice(asked, "");
                self.wait_for_the_end();
                self.send(Update::Gone);
                return false;
            }
            Command::Detach => return false,
        }
        true
    }
}

/// Ends of the messages after an update; `says` translates them.
pub const UPDATED: &str = " installed";
/// The same with a server running, which keeps the old programs until it stops.
pub const UPDATED_LATER: &str = " installed. Stop the server and start it to use it";
/// Said after [`Command::ObsPlugin`]`(true)`; `says` translates it.
pub const OBS_INSTALLED: &str =
    "OBS plugin installed. Restart OBS and add the source SnailXR (VR view)";
/// Said after [`Command::ObsPlugin`]`(false)`.
pub const OBS_REMOVED: &str = "OBS plugin removed";
/// Said after [`Command::LaunchRobloxVr`].
pub const ROBLOX_LAUNCHED: &str = "Launching Roblox VR";
/// Said after [`Command::SetupRobloxVr`] succeeds.
pub const ROBLOX_READY: &str = "Roblox VR is ready to play";
/// Said after [`Command::UninstallRobloxVr`].
pub const ROBLOX_REMOVED: &str = "Roblox VR removed";
/// Said after [`Command::Register`].
pub const REGISTERED: &str = "Steam games use SnailXR";
/// Said after [`Command::ConnectUsb`] when SnailXR was opened on the headset.
pub const USB_CONNECTED: &str = "USB cable ready. Opening SnailXR on the headset";
/// Said after [`Command::ConnectUsb`] when ports are forwarded but the headset app was not launched.
pub const USB_READY: &str = "USB cable ready. Open SnailXR on the headset and choose USB cable";

/// The server is up or on its way somewhere.
fn busy(state: &str) -> bool {
    !matches!(state, "stopped" | "failed")
}

/// Starts the worker thread. `exe` is this program: what runs as the daemon (`exe --daemon`), or,
/// when it belongs to a release, what tells which.
pub fn spawn<W: Wake>(
    paths: Paths,
    exe: PathBuf,
    commands: Receiver<Command>,
    updates: Sender<Update>,
    waker: W,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let client = Client::new(&paths);
        let mut worker = Worker {
            paths,
            client,
            release: Payload::of(&exe),
            exe,
            waiting: false,
            updates,
            waker: Arc::new(waker),
            roblox_setup_running: Arc::new(AtomicBool::new(false)),
            state: String::new(),
            headset: false,
            log_cursor: 0,
            last_daemon_pid: None,
            settings_of: (None, Instant::now()),
            settings_ok: false,
            settings_failing: None,
            missing: Selection::default(),
        };
        let mut respawned = Instant::now() - RESPAWN_EVERY;
        // The first daemon this window starts also starts the server: opening the app is
        // asking for SnailXR. One that was already running is left as it is.
        let older = |r: &Payload| r.installed(&worker.paths) == Installed::Other;
        if worker.release.as_ref().is_some_and(older) {
            worker.install();
        }
        worker.retire();
        if let Err(error) = worker.ensure(true) {
            worker.send(Update::Lost(error));
        }
        if worker.waiting {
            worker.recheck();
            worker.autostart(None);
            worker.obs_plugin(None);
            worker.roblox_vr(false);
        } else {
            worker.refresh_all();
        }
        let mut last_report = Instant::now();
        loop {
            match commands.recv_timeout(POLL) {
                Ok(command) => {
                    if !worker.handle(command) {
                        return;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {}
            }
            if !worker.waiting && !worker.poll() && respawned.elapsed() >= RESPAWN_EVERY {
                respawned = Instant::now();
                // Not the first start: do not surprise the user with a running server.
                if let Err(error) = worker.ensure(false) {
                    worker.send(Update::Lost(error));
                } else {
                    worker.refresh_paired();
                    worker.refresh_settings(None);
                }
            }
            if last_report.elapsed() >= REPORT_EVERY {
                last_report = Instant::now();
                worker.recheck();
                if !worker.roblox_setup_running.load(Ordering::Acquire) {
                    worker.roblox_vr(false);
                }
            }
        }
    })
}

//! What the window knows, and how an [`Update`] from the worker changes it. No drawing here,
//! so every rule (log cap, countdown, what closing does) is tested without a window.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use snail_hub_core::daemon::{DaemonStatus, LogEntry, PairedHeadset};
use snail_hub_core::preflight::{Report, Status};
use snail_hub_core::scripts::{selection_for, Prepared, Selection};
use snail_hub_core::server_link::{CaptureMethod, Settings};
use snail_ui::Language;

use crate::look::Theme;
use crate::worker::{Update, LOG_KEEP};

/// How long a result message ("Headset forgotten") stays on screen.
pub const NOTICE_FOR: Duration = Duration::from_secs(5);
/// How long "Forget" waits for its second click.
pub const CONFIRM_FOR: Duration = Duration::from_secs(5);
/// How long a button says that it copied.
pub const COPIED_FOR: Duration = Duration::from_secs(2);

/// The pages of the panel: what is touched every day, and one step behind it the rest.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Page {
    /// State, Start/Stop and the quick controls.
    Home,
    /// Settings of the video.
    Video,
    /// Paired headsets.
    Headsets,
    /// PC checks, look and language.
    Pc,
    /// What the server says.
    Log,
    /// The languages of the window, behind This PC.
    Language,
}

impl Page {
    /// In order.
    pub const ALL: [Self; 6] = [
        Self::Home,
        Self::Video,
        Self::Headsets,
        Self::Pc,
        Self::Log,
        Self::Language,
    ];

    /// Where the way back leads.
    pub const fn parent(self) -> Option<Self> {
        match self {
            Self::Home => None,
            Self::Language => Some(Self::Pc),
            _ => Some(Self::Home),
        }
    }

    /// How many pages it is behind the first one.
    pub const fn depth(self) -> u8 {
        match self {
            Self::Home => 0,
            Self::Language => 2,
            _ => 1,
        }
    }
}

/// The SSW modes the window offers. The server's fourth one, `adaptive`, switches between the
/// last two by itself and is only chosen from the headset.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Ssw {
    /// Never synthesize.
    Off,
    /// The game at half rate, the rest synthesized.
    Half,
    /// Synthesize only the frames the game does not deliver.
    Auto,
}

impl Ssw {
    /// In the order shown.
    pub const ALL: [Self; 3] = [Self::Off, Self::Half, Self::Auto];

    /// The value of `ssw_mode` in `server.conf`.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Half => "locked-half",
            Self::Auto => "auto",
        }
    }

    /// The mode a setting value means.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.key() == key)
    }
}

/// Whether SnailXR is installed for this user.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Setup {
    /// It is, or this is a development build.
    Done,
    /// It is not, and this app brings it.
    Missing,
    /// On it.
    Installing,
    /// It could not be, and why.
    Failed(String),
}

/// How the window stands with the daemon.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Link {
    /// A daemon is being started.
    Booting,
    /// It answers.
    Up,
    /// It does not, and why.
    Down(String),
}

/// A message about what the user just did.
#[derive(Clone, Debug)]
pub struct Notice {
    /// Worked (info) or failed (error).
    pub ok: bool,
    /// What to say.
    pub text: String,
    /// When it appeared.
    pub at: Instant,
}

/// What closing the window does to the daemon.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClosePlan {
    /// Leave the server running in the background.
    LeaveRunning,
    /// Nothing runs and nothing needs the daemon: end it too, so no process is left behind.
    EndDaemon,
}

/// What a second click on "Forget" forgets.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Forget {
    /// The headset with this id.
    One(String),
    /// All of them.
    All,
}

/// What was put on the clipboard last.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Copied {
    /// The administrator command.
    Command,
    /// The log.
    Log,
    /// The report.
    Report,
    /// The line that starts SnailXR with a window manager that has no autostart of its own.
    Autostart,
}

/// Everything the window shows.
pub struct Model {
    /// Language of the window.
    pub language: Language,
    /// It follows the desktop instead of being chosen.
    pub language_auto: bool,
    /// The language of the desktop.
    pub desktop_language: Language,
    /// Light, dark or like the desktop.
    pub theme: Theme,
    /// The desktop is dark, as far as it says.
    pub desktop_dark: bool,
    /// Closing the window leaves a running server alone.
    pub background_on_close: bool,
    /// The page on screen.
    pub page: Page,
    /// How the installation stands.
    pub setup: Setup,
    /// The missing permissions were given, or the user does without them: not asked again before
    /// the first headset.
    pub permits_done: bool,
    /// A previous report in this run saw missing `capture` or `uinput` permissions.
    pub saw_missing_local_permits: bool,
    /// State of the connection with the daemon.
    pub link: Link,
    /// The last status, and when it arrived.
    pub status: Option<(DaemonStatus, Instant)>,
    /// The log, oldest first.
    pub log: VecDeque<LogEntry>,
    /// Show only what may need attention.
    pub only_warnings: bool,
    /// The server's settings; `None` until read.
    pub settings: Option<Result<Settings, String>>,
    /// Changes sent and not answered yet: what the server says meanwhile is already old.
    pub unsaved: u32,
    /// The paired headsets; `None` until read.
    pub paired: Option<Result<Vec<PairedHeadset>, String>>,
    /// "Forget" was clicked once, and when.
    pub forget: Option<(Forget, Instant)>,
    /// The PC checks.
    pub report: Option<Report>,
    /// How starting with the session stands; `None` until read.
    pub autostart: Option<snail_hub_core::autostart::Status>,
    /// How the OBS source stands; `None` until read.
    pub obs: Option<snail_hub_core::obs_plugin::Status>,
    /// Installing or removing it was asked and not answered yet.
    pub obs_busy: bool,
    /// How the optional Roblox VR companion bridge stands; `None` until read.
    pub roblox: Option<snail_hub_core::roblox_vr::Status>,
    /// Launching, installing, or removing Roblox VR was asked and not answered yet.
    pub roblox_busy: bool,
    /// Current progress stage of the one-click Roblox VR setup, if running.
    pub roblox_stage: Option<snail_hub_core::roblox_vr::SetupStage>,
    /// A 1-click USB connect attempt is running.
    pub usb_busy: bool,
    /// The administrator steps that would fix them.
    pub script: Option<Result<Prepared, String>>,
    /// They were asked for since the last checks.
    pub script_asked: bool,
    /// The script is open for reading.
    pub reading_script: bool,
    /// The per-stage performance breakdown ("Show details" / "Ver detalles") is open.
    pub show_perf_details: bool,
    /// The healthy PC checks and PC info ("Show more" / "Ver más") are expanded.
    pub show_pc_checks: bool,
    /// The last result message.
    pub notice: Option<Notice>,
    /// The last thing copied, and when.
    pub copied: Option<(Copied, Instant)>,
    /// The user asked to stop everything and leave.
    pub leaving: bool,
    /// The daemon ended after being asked to.
    pub gone: bool,
}

impl Model {
    /// An empty model.
    pub fn new(language: Language, theme: Theme, background_on_close: bool) -> Self {
        Self {
            language,
            language_auto: false,
            desktop_language: language,
            theme,
            desktop_dark: true,
            background_on_close,
            page: Page::Home,
            setup: Setup::Done,
            permits_done: false,
            saw_missing_local_permits: false,
            link: Link::Booting,
            status: None,
            log: VecDeque::new(),
            only_warnings: false,
            settings: None,
            unsaved: 0,
            paired: None,
            forget: None,
            report: None,
            autostart: None,
            obs: None,
            obs_busy: false,
            roblox: None,
            roblox_busy: false,
            roblox_stage: None,
            usb_busy: false,
            script: None,
            script_asked: false,
            reading_script: false,
            show_perf_details: false,
            show_pc_checks: false,
            notice: None,
            copied: None,
            leaving: false,
            gone: false,
        }
    }

    /// Takes in what the worker reported. Returns true when something on screen changed.
    pub fn apply(&mut self, update: Update, now: Instant) -> bool {
        match update {
            Update::Setup(setup) => {
                let changed = self.setup != setup;
                // Installing again starts from the beginning.
                self.permits_done &= setup != Setup::Missing;
                if setup == Setup::Missing {
                    self.saw_missing_local_permits = false;
                }
                self.setup = setup;
                changed
            }
            Update::Booting => {
                let changed = self.link != Link::Booting;
                self.link = Link::Booting;
                changed
            }
            Update::Status(status, at) => {
                self.link = Link::Up;
                self.status = Some((*status, at));
                true
            }
            Update::Log(lines) => {
                self.log.extend(lines);
                while self.log.len() > LOG_KEEP {
                    self.log.pop_front();
                }
                true
            }
            Update::Settings(settings) => {
                if self.unsaved > 0 || self.settings.as_ref() == Some(&settings) {
                    return false;
                }
                self.settings = Some(settings);
                true
            }
            Update::Saved(result) => {
                self.unsaved = self.unsaved.saturating_sub(1);
                if let Err(text) = result {
                    self.notice = Some(Notice {
                        ok: false,
                        text,
                        at: now,
                    });
                }
                true
            }
            Update::Paired(paired) => {
                self.paired = Some(paired);
                true
            }
            Update::Report(report) => {
                let changed = self.report.as_ref() != Some(&*report);
                self.script_asked &= !changed;
                // A firewall cannot be read without root, so after the command it still looks
                // closed. The other two tell that it was run.
                let missing = selection_for(&report);
                let has_local_missing =
                    missing.capture || missing.uinput || missing.standable_ports;
                self.permits_done |= self.saw_missing_local_permits && !has_local_missing;
                self.saw_missing_local_permits |= has_local_missing;
                self.report = Some(*report);
                changed
            }
            Update::Autostart(status) => {
                let changed = self.autostart.as_ref() != Some(&*status);
                self.autostart = Some(*status);
                changed
            }
            Update::ObsPlugin(status) => {
                let changed = self.obs.as_ref() != Some(&*status) || self.obs_busy;
                self.obs = Some(*status);
                self.obs_busy = false;
                changed
            }
            Update::RobloxVr(status) => {
                let changed = self.roblox.as_ref() != Some(&*status)
                    || self.roblox_busy
                    || self.roblox_stage.is_some();
                self.roblox = Some(*status);
                self.roblox_busy = false;
                self.roblox_stage = None;
                changed
            }
            Update::RobloxVrStage(stage) => {
                let changed = self.roblox_stage != stage || (stage.is_some() && !self.roblox_busy);
                self.roblox_stage = stage;
                if stage.is_some() {
                    self.roblox_busy = true;
                }
                changed
            }
            Update::Script(script) => {
                let changed = self.script != script;
                self.script = script;
                self.reading_script &= matches!(self.script, Some(Ok(_)));
                changed
            }
            Update::Lost(error) => {
                let changed = self.link != Link::Down(error.clone()) || self.usb_busy;
                // What it showed is no longer true: do not keep a headset on screen.
                self.status = None;
                self.usb_busy = false;
                self.link = Link::Down(error);
                changed
            }
            Update::Notice(ok, text) => {
                self.notice = Some(Notice { ok, text, at: now });
                true
            }
            Update::UsbConnectDone => {
                let changed = self.usb_busy;
                self.usb_busy = false;
                changed
            }
            Update::Gone => {
                self.gone = true;
                true
            }
        }
    }

    /// The daemon's last status.
    pub fn daemon(&self) -> Option<&DaemonStatus> {
        self.status.as_ref().map(|(status, _)| status)
    }

    /// Live video and per-stage performance telemetry from the server, if running.
    pub fn video(&self) -> Option<&snail_hub_core::server_link::VideoInfo> {
        self.daemon().and_then(|status| status.video.as_ref())
    }

    /// Active desktop capture backend reported by `snail-server`, if known.
    pub fn capture_method(&self) -> Option<CaptureMethod> {
        self.video()
            .and_then(|v| v.capture_method)
            .filter(|&m| m != CaptureMethod::None)
            .or_else(|| {
                self.daemon()
                    .and_then(|s| s.desktop.as_ref())
                    .and_then(|d| d.capture_method)
                    .filter(|&m| m != CaptureMethod::None)
            })
            .or_else(|| self.video().and_then(|v| v.capture_method))
            .or_else(|| {
                self.daemon()
                    .and_then(|s| s.desktop.as_ref())
                    .and_then(|d| d.capture_method)
            })
    }

    /// Hardware video encoder label for telemetry (`NVENC` on NVIDIA, otherwise `VA-API`).
    pub fn encoder_label(&self) -> &'static str {
        let nvenc = self
            .report
            .as_ref()
            .and_then(|r| r.get("encoder"))
            .is_some_and(|c| c.message.to_ascii_lowercase().contains("nvenc"));
        if nvenc {
            "NVENC"
        } else {
            "VA-API"
        }
    }

    /// No headset was ever paired: the user is still setting SnailXR up.
    pub fn is_new(&self) -> bool {
        matches!(&self.paired, Some(Ok(list)) if list.is_empty())
    }

    /// The permissions to ask for before the first headset.
    pub fn permits(&self) -> Option<Selection> {
        let missing = selection_for(self.report.as_ref()?);
        (self.is_new() && !self.permits_done && missing != Selection::default()).then_some(missing)
    }

    /// The capture has no permission, as far as is known.
    pub fn capture_denied(&self) -> bool {
        self.report
            .as_ref()
            .is_none_or(|r| selection_for(r).capture)
    }

    /// Steam's games would not reach the headset: another VR program took them.
    pub fn taken(&self) -> bool {
        self.report
            .as_ref()
            .and_then(|r| r.get("openvr"))
            .is_some_and(|c| c.status == Status::Warn)
    }

    /// The server's settings, once read.
    pub fn server(&self) -> Option<&Settings> {
        self.settings.as_ref().and_then(|s| s.as_ref().ok())
    }

    /// The value of a server setting.
    pub fn setting(&self, name: &str) -> Option<&str> {
        self.server().and_then(|s| s.get(name))
    }

    /// The chosen SSW mode. `None` while unknown, or when it is one the window does not offer.
    pub fn ssw(&self) -> Option<Ssw> {
        self.setting("ssw_mode").and_then(Ssw::from_key)
    }

    /// The chosen refresh rate.
    pub fn hz(&self) -> u32 {
        self.setting("refresh_hz")
            .and_then(|v| v.parse().ok())
            .filter(|&hz| hz >= 2)
            .unwrap_or(72)
    }

    /// Shows a setting as changed at once; the server's answer comes later.
    pub fn change(&mut self, name: &str, value: &str) {
        if let Some(Ok(settings)) = &mut self.settings {
            settings.set(name, value);
            self.unsaved += 1;
        }
    }

    /// The notice that is still fresh.
    pub fn current_notice(&self, now: Instant) -> Option<&Notice> {
        self.notice
            .as_ref()
            .filter(|n| now.duration_since(n.at) < NOTICE_FOR)
    }

    /// `what` was clicked once and waits for its confirmation.
    pub fn armed(&self, what: &Forget, now: Instant) -> bool {
        self.forget
            .as_ref()
            .is_some_and(|(armed, at)| armed == what && now.duration_since(*at) < CONFIRM_FOR)
    }

    /// `what` was copied a moment ago.
    pub fn just_copied(&self, what: Copied, now: Instant) -> bool {
        self.copied
            .is_some_and(|(copied, at)| copied == what && now.duration_since(at) < COPIED_FOR)
    }

    /// The pairing code's remaining life, counted from when the status arrived.
    pub fn pairing_remaining(&self, now: Instant) -> Option<Duration> {
        let (status, at) = self.status.as_ref()?;
        let pairing = status.pairing.as_ref()?;
        let life = Duration::from_millis(pairing.expires_in_ms);
        Some(life.saturating_sub(now.duration_since(*at)))
    }

    /// Something on screen depends on the clock, so the window must repaint each second.
    pub fn needs_ticks(&self, now: Instant) -> bool {
        let fresh = |at: Instant, life: Duration| now.duration_since(at) < life + TICK_MARGIN;
        self.pairing_remaining(now).is_some()
            || self
                .notice
                .as_ref()
                .is_some_and(|n| fresh(n.at, NOTICE_FOR))
            || self
                .forget
                .as_ref()
                .is_some_and(|(_, at)| fresh(*at, CONFIRM_FOR))
            || self.copied.is_some_and(|(_, at)| fresh(at, COPIED_FOR))
    }

    /// The server (or its start-up) is in progress or up.
    pub fn server_active(&self) -> bool {
        self.daemon()
            .is_some_and(|s| matches!(s.state.as_str(), "starting" | "running" | "degraded"))
    }

    /// What to do with the daemon when the window closes.
    pub fn close_plan(&self) -> ClosePlan {
        if self.leaving {
            return ClosePlan::EndDaemon;
        }
        if self.server_active() && self.background_on_close {
            return ClosePlan::LeaveRunning;
        }
        // Nothing runs (or the user does not want it to outlive the window): the daemon
        // would sit idle for half an hour with nobody looking at it.
        ClosePlan::EndDaemon
    }

    /// What the server died of since it was last asked to start.
    pub fn server_error(&self) -> Option<&str> {
        for line in self.log.iter().rev() {
            let (source, text) = (line.source.as_str(), line.text.as_str());
            match source {
                "server" if text.starts_with("READY") => return None,
                "server" => {
                    if let Some((_, error)) = text.split_once("snail-server error: ") {
                        return Some(error);
                    }
                }
                "hub" if text == "start requested" || text.starts_with("daemon ") => return None,
                _ => {}
            }
        }
        None
    }

    /// The log as text, for the clipboard.
    pub fn log_text(&self) -> String {
        self.log.iter().map(log_line).collect()
    }

    /// Plain text for "Copy report": state, checks and the end of the log. It never contains
    /// the pairing code (the daemon's text report leaves it out).
    pub fn report_text(&self) -> String {
        let mut out = String::from("SnailXR Server report\n\n");
        match (&self.link, &self.status) {
            (_, Some((status, _))) => out += &status.to_text(),
            (Link::Down(error), None) => {
                let _ = writeln!(out, "daemon: not reachable ({error})");
            }
            _ => out += "daemon: starting\n",
        }
        if let Some(report) = &self.report {
            out += "\nChecks\n";
            out += &report.to_text();
        }
        out += "\nLog (last 80 lines)\n";
        for line in self.log.iter().skip(self.log.len().saturating_sub(80)) {
            out += &log_line(line);
        }
        out
    }
}

/// A repaint just after something expires, so it does not stay on screen.
const TICK_MARGIN: Duration = Duration::from_millis(1_200);

fn log_line(line: &LogEntry) -> String {
    format!("{} [{}] {}\n", line.time, line.source, line.text)
}

/// The line may be something to look at.
pub fn is_warning(line: &LogEntry) -> bool {
    let text = line.text.to_ascii_lowercase();
    line.stream == "err"
        || ["warning", "error", "failed", "panicked"]
            .iter()
            .any(|word| text.contains(word))
}

#[cfg(test)]
mod tests {
    use super::*;
    use snail_hub_core::daemon::PairingInfo;
    use snail_hub_core::server_link::{Apply, Setting};

    fn status(state: &str) -> DaemonStatus {
        crate::samples::status(state)
    }

    fn model() -> Model {
        Model::new(Language::English, Theme::Auto, true)
    }

    fn entry(seq: u64, text: &str) -> LogEntry {
        LogEntry {
            seq,
            time: "22:18:04".into(),
            source: "server".into(),
            stream: "out".into(),
            text: text.into(),
        }
    }

    fn settings(mode: &str) -> Settings {
        Settings {
            live: true,
            list: vec![Setting {
                name: "ssw_mode".into(),
                value: mode.into(),
                apply: Apply::Live,
            }],
        }
    }

    #[test]
    fn the_log_keeps_only_the_newest_lines() {
        let mut model = model();
        let lines = (0..LOG_KEEP as u64 + 50)
            .map(|i| entry(i, &format!("line {i}")))
            .collect();
        model.apply(Update::Log(lines), Instant::now());
        assert_eq!(model.log.len(), LOG_KEEP);
        assert_eq!(model.log.front().unwrap().text, "line 50");
        assert!(model
            .log_text()
            .ends_with(&format!("22:18:04 [server] line {}\n", LOG_KEEP + 49)));
        let mut loud = entry(1, "Error: no render node");
        assert!(is_warning(&loud));
        loud.text = "Quest 3 connected".into();
        assert!(!is_warning(&loud));
        loud.stream = "err".into();
        assert!(is_warning(&loud));
    }

    #[test]
    fn losing_the_daemon_forgets_what_the_server_said() {
        let mut model = model();
        let now = Instant::now();
        model.apply(Update::Status(Box::new(status("running")), now), now);
        assert_eq!(model.link, Link::Up);
        assert!(model.server_active());
        model.apply(Update::Lost("gone".into()), now);
        assert!(model.status.is_none() && !model.server_active());
        assert_eq!(model.link, Link::Down("gone".into()));
        assert!(
            !model.apply(Update::Lost("gone".into()), now),
            "same news is not a change"
        );
    }

    #[test]
    fn the_pairing_countdown_runs_from_when_the_status_arrived() {
        let mut model = model();
        let at = Instant::now();
        let mut running = status("running");
        running.pairing = Some(PairingInfo {
            code: "4821".into(),
            headset: "Quest 3".into(),
            expires_in_ms: 60_000,
        });
        model.apply(Update::Status(Box::new(running), at), at);
        let later = at + Duration::from_secs(20);
        assert_eq!(
            model.pairing_remaining(later),
            Some(Duration::from_secs(40))
        );
        assert_eq!(
            model.pairing_remaining(at + Duration::from_secs(90)),
            Some(Duration::ZERO),
            "an expired code never goes negative"
        );
        assert!(model.needs_ticks(later));
        model.apply(Update::Status(Box::new(status("running")), later), later);
        assert!(model.pairing_remaining(later).is_none() && !model.needs_ticks(later));
        // And the code is not in the report that gets copied.
        assert!(!model.report_text().contains("4821"));
    }

    #[test]
    fn a_choice_shows_at_once_and_old_news_does_not_undo_it() {
        let mut model = model();
        let now = Instant::now();
        assert_eq!(model.ssw(), None);
        model.apply(Update::Settings(Ok(settings("auto"))), now);
        assert_eq!(model.ssw(), Some(Ssw::Auto));
        model.change("ssw_mode", "locked-half");
        assert_eq!(model.ssw(), Some(Ssw::Half));
        // Read before the change arrived at the server.
        assert!(!model.apply(Update::Settings(Ok(settings("auto"))), now));
        assert_eq!(model.ssw(), Some(Ssw::Half));
        // Refused: the server's word counts again, and the user is told.
        model.apply(Update::Saved(Err("out of range".into())), now);
        assert!(model.current_notice(now).is_some_and(|n| !n.ok));
        model.apply(Update::Settings(Ok(settings("auto"))), now);
        assert_eq!(model.ssw(), Some(Ssw::Auto));
        // The headset may choose a mode the window does not offer.
        model.apply(Update::Settings(Ok(settings("adaptive"))), now);
        assert_eq!(
            (model.ssw(), model.setting("ssw_mode")),
            (None, Some("adaptive"))
        );
    }

    #[test]
    fn notices_and_the_forget_confirmation_expire() {
        let mut model = model();
        let now = Instant::now();
        model.apply(Update::Notice(true, "Done".into()), now);
        assert!(model.current_notice(now + Duration::from_secs(1)).is_some());
        assert!(model.current_notice(now + NOTICE_FOR).is_none());
        assert!(model.needs_ticks(now + NOTICE_FOR), "one last repaint");
        assert!(!model.needs_ticks(now + NOTICE_FOR * 2));
        let quest = Forget::One("aa".into());
        model.forget = Some((quest.clone(), now));
        assert!(model.armed(&quest, now + Duration::from_secs(1)));
        assert!(!model.armed(&Forget::All, now), "only the one clicked");
        assert!(!model.armed(&quest, now + CONFIRM_FOR));
        model.copied = Some((Copied::Log, now));
        assert!(model.just_copied(Copied::Log, now) && !model.just_copied(Copied::Report, now));
        assert!(!model.just_copied(Copied::Log, now + COPIED_FOR));
    }

    #[test]
    fn closing_leaves_a_running_server_and_ends_an_idle_daemon() {
        let mut model = model();
        let now = Instant::now();
        assert_eq!(
            model.close_plan(),
            ClosePlan::EndDaemon,
            "no daemon status yet"
        );
        for state in ["starting", "running", "degraded"] {
            model.apply(Update::Status(Box::new(status(state)), now), now);
            assert_eq!(model.close_plan(), ClosePlan::LeaveRunning, "{state}");
        }
        for state in ["stopped", "failed", "stopping"] {
            model.apply(Update::Status(Box::new(status(state)), now), now);
            assert_eq!(model.close_plan(), ClosePlan::EndDaemon, "{state}");
        }
        model.apply(Update::Status(Box::new(status("running")), now), now);
        model.background_on_close = false;
        assert_eq!(
            model.close_plan(),
            ClosePlan::EndDaemon,
            "the user chose to stop on close"
        );
        model.background_on_close = true;
        model.leaving = true;
        assert_eq!(model.close_plan(), ClosePlan::EndDaemon, "Quit and stop");
    }
}

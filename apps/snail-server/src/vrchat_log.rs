//! Finds out when the user presses «Calibrate FBT» in VRChat.
//!
//! VRChat has no OSC endpoint or avatar parameter for its full-body
//! calibration, but it always writes what its IK does to `output_log_*.txt`:
//!
//! 1. «Calibrate FBT» reloads the avatar the user already wears: `Switching
//!    <user> to avatar <name>`, `Initialize Limb Avatar VRCPlayer[Local]` and
//!    about a second later `Initialize SixPoint Avatar VRCPlayer[Local]`. The
//!    avatar now stands in T-pose waiting for the confirm.
//! 2. Pulling both triggers (either one with «One Handed Calibration») binds
//!    the trackers and logs a lone `Measure Human Avatar ... isRemeasure:True`.
//!
//! Any other reload (a new avatar, a height change, a world load) measures the
//! avatar right after `SixPoint`, because it keeps the previous calibration.
//! So: the same avatar again, not the first one of a world, and no measure
//! within [`MEASURE_GATE`].
//!
//! The log does not say whose avatar a measure belongs to. Another player's
//! can hide a calibration (the user then confirms by hand, as without this),
//! never start one.
//!
//! The file is only read while the estimated trackers are on
//! ([`VrchatLogWatcher::start`]). Nothing from it is stored or printed.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A reload that keeps its calibration measures the avatar sooner than this.
pub const MEASURE_GATE: Duration = Duration::from_millis(700);
const POLL: Duration = Duration::from_millis(100);
const IDLE_POLL: Duration = Duration::from_millis(500);
/// How often a newer log file (VRChat restarted) is looked for.
const RESCAN: Duration = Duration::from_secs(2);
/// Read back when attaching to a running VRChat, to know the current avatar.
const PRIME_BYTES: u64 = 8 * 1024 * 1024;
/// A longer line is not one of ours; it is dropped.
const MAX_LINE: usize = 64 * 1024;
const VRCHAT_APP_ID: &str = "438100";
const LOG_IN_PREFIX: &str = "pfx/drive_c/users/steamuser/AppData/LocalLow/VRChat/VRChat";

/// `SNAILXR_VRC_AUTO_TPOSE=0` leaves VRChat's calibration to the user.
pub fn auto_tpose_enabled() -> bool {
    std::env::var("SNAILXR_VRC_AUTO_TPOSE")
        .map_or(true, |v| v != "0" && !v.eq_ignore_ascii_case("false"))
}

/// What VRChat's log says about the local avatar.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VrchatEvent {
    /// The avatar stands in T-pose, waiting for the confirm.
    CalibrationStarted,
    /// An avatar was measured: the confirm, if one was due.
    Measured,
    /// The avatar or the world is being replaced; a calibration is over.
    AvatarReloaded,
}

/// Turns log lines into [`VrchatEvent`]s.
#[derive(Debug, Default)]
pub struct CalibrationDetector {
    /// `<user> to avatar <name>` of the last switch of any player.
    last_switch: Option<String>,
    /// The same, for the avatar the local player wears.
    worn: Option<String>,
    /// The worn avatar has had its IK set up in this world.
    settled: bool,
    /// The running reload put the same avatar back on.
    same_again: bool,
    /// Full-body IK set up at this time, no measure seen since.
    unmeasured_since: Option<Instant>,
}

impl CalibrationDetector {
    pub fn line(&mut self, line: &str, now: Instant) -> Option<VrchatEvent> {
        // "2026.12.02 22:25:21 Debug      -  [Behaviour] ..."
        let (_, message) = line.split_once(" -  ")?;
        if message.starts_with("Measure Human Avatar") {
            if !message.trim_end().ends_with("isRemeasure:True") {
                return None;
            }
            return match self.unmeasured_since.take() {
                Some(_) => None,
                None => Some(VrchatEvent::Measured),
            };
        }
        let message = message.strip_prefix("[Behaviour] ")?;
        if let Some(switch) = message.strip_prefix("Switching ") {
            if switch.contains(" to avatar ") {
                self.last_switch = Some(switch.trim_end().to_owned());
            }
            return None;
        }
        if message.starts_with("Entering Room") {
            self.settled = false;
            self.same_again = false;
            self.unmeasured_since = None;
            return Some(VrchatEvent::AvatarReloaded);
        }
        let (ik, player) = message
            .strip_prefix("Initialize ")?
            .split_once(" Avatar ")?;
        if !player.starts_with("VRCPlayer[Local]") {
            return None;
        }
        if ik == "Limb" {
            // The placeholder while the avatar loads; its switch was just logged.
            let switch = self.last_switch.take();
            self.same_again = self.settled && switch.is_some() && switch == self.worn;
            self.worn = switch;
            self.unmeasured_since = None;
            return Some(VrchatEvent::AvatarReloaded);
        }
        let full_body = matches!(ik, "SixPoint" | "FourPoint");
        self.unmeasured_since = (full_body && self.same_again).then_some(now);
        self.same_again = false;
        self.settled = true;
        None
    }

    /// Call after every batch of lines, and regularly while there are none.
    pub fn poll(&mut self, now: Instant) -> Option<VrchatEvent> {
        let since = self.unmeasured_since?;
        if now.saturating_duration_since(since) < MEASURE_GATE {
            return None;
        }
        self.unmeasured_since = None;
        Some(VrchatEvent::CalibrationStarted)
    }
}

/// Follows one growing log file.
#[derive(Debug)]
struct LogTail {
    path: PathBuf,
    file: File,
    partial: Vec<u8>,
    /// Inside a line that grew past [`MAX_LINE`].
    skipping: bool,
    detector: CalibrationDetector,
}

impl LogTail {
    /// `prime`: the file was already being written; learn the current avatar
    /// from its end without reporting old events.
    fn open(path: PathBuf, prime: bool, now: Instant) -> io::Result<Self> {
        let mut file = File::open(&path)?;
        if prime {
            let len = file.metadata()?.len();
            file.seek(SeekFrom::Start(len.saturating_sub(PRIME_BYTES)))?;
        }
        let mut tail = Self {
            path,
            file,
            partial: Vec::new(),
            skipping: false,
            detector: CalibrationDetector::default(),
        };
        if prime {
            tail.read(now, &mut |_| {})?;
            tail.detector.unmeasured_since = None;
        }
        Ok(tail)
    }

    fn read(&mut self, now: Instant, emit: &mut dyn FnMut(VrchatEvent)) -> io::Result<()> {
        let mut buffer = [0_u8; 16 * 1024];
        loop {
            let n = match self.file.read(&mut buffer) {
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            if n == 0 {
                return Ok(());
            }
            for piece in buffer[..n].split_inclusive(|b| *b == b'\n') {
                let ends = piece.last() == Some(&b'\n');
                if !self.skipping {
                    self.partial.extend_from_slice(piece);
                    if ends {
                        let line = String::from_utf8_lossy(&self.partial);
                        if let Some(event) = self.detector.line(line.trim_end(), now) {
                            emit(event);
                        }
                    }
                }
                self.skipping = !ends && (self.skipping || self.partial.len() > MAX_LINE);
                if ends || self.skipping {
                    self.partial.clear();
                }
            }
        }
    }
}

/// Background thread reporting VRChat's calibrations.
#[derive(Debug)]
pub struct VrchatLogWatcher {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl VrchatLogWatcher {
    /// Reads the log only while `active()`; calls `emit` from its own thread.
    pub fn start(
        active: impl Fn() -> bool + Send + 'static,
        emit: impl FnMut(VrchatEvent) + Send + 'static,
    ) -> io::Result<Self> {
        Self::start_in(log_dirs, active, emit)
    }

    fn start_in(
        dirs: impl Fn() -> Vec<PathBuf> + Send + 'static,
        active: impl Fn() -> bool + Send + 'static,
        mut emit: impl FnMut(VrchatEvent) + Send + 'static,
    ) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("vrchat-log".to_owned())
            .spawn(move || {
                let mut tail: Option<LogTail> = None;
                let mut last_scan: Option<Instant> = None;
                while !stopped.load(Ordering::Acquire) {
                    if !active() {
                        tail = None;
                        last_scan = None;
                        std::thread::park_timeout(IDLE_POLL);
                        continue;
                    }
                    let now = Instant::now();
                    if last_scan.is_none_or(|at| now - at >= RESCAN) {
                        // A file that appears while watching is read whole.
                        let prime = last_scan.is_none();
                        last_scan = Some(now);
                        if let Some(path) = newest_log(&dirs()) {
                            if tail.as_ref().is_none_or(|t| t.path != path) {
                                tail = LogTail::open(path, prime, now).ok();
                            }
                        }
                    }
                    if let Some(log) = &mut tail {
                        if log.read(now, &mut emit).is_err() {
                            // Attach again without replaying old events.
                            tail = None;
                            last_scan = None;
                        } else if let Some(event) = log.detector.poll(now) {
                            emit(event);
                        }
                    }
                    std::thread::park_timeout(POLL);
                }
            })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for VrchatLogWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

/// The newest `output_log_<date>_<time>.txt`; the names sort by start time.
fn newest_log(dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter()
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flatten()
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("output_log_") && n.ends_with(".txt"))
        })
        .max_by(|a, b| a.file_name().cmp(&b.file_name()))
}

/// VRChat's log folders: `SNAILXR_VRC_LOG_DIR`, or its Proton prefix in every
/// Steam library (native and Flatpak Steam).
fn log_dirs() -> Vec<PathBuf> {
    if let Some(dir) = std::env::var_os("SNAILXR_VRC_LOG_DIR") {
        return vec![PathBuf::from(dir)];
    }
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Vec::new();
    };
    let mut libraries = Vec::new();
    for root in [
        ".local/share/Steam",
        ".steam/steam",
        ".var/app/com.valvesoftware.Steam/.local/share/Steam",
    ] {
        let root = home.join(root);
        if let Ok(vdf) = std::fs::read_to_string(root.join("steamapps/libraryfolders.vdf")) {
            libraries.extend(library_paths(&vdf));
        }
        libraries.push(root);
    }
    let mut dirs: Vec<PathBuf> = libraries.iter().map(|l| log_dir_in(l)).collect();
    dirs.sort();
    dirs.dedup();
    dirs
}

fn log_dir_in(library: &Path) -> PathBuf {
    library
        .join("steamapps/compatdata")
        .join(VRCHAT_APP_ID)
        .join(LOG_IN_PREFIX)
}

/// The `"path"` values of `libraryfolders.vdf`.
fn library_paths(vdf: &str) -> Vec<PathBuf> {
    vdf.lines()
        .filter_map(|line| {
            let mut quoted = line.split('"').skip(1).step_by(2);
            (quoted.next() == Some("path"))
                .then(|| quoted.next())
                .flatten()
        })
        .map(|path| PathBuf::from(path.replace("\\\\", "\\")))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::Mutex;

    use super::*;

    const MEASURE: &str = "Measure Human Avatar Avatar isRemeasure:True";

    /// Feeds `(seconds, message)` lines, polling every 100 ms like the thread.
    fn events(lines: &[(f64, &str)]) -> Vec<VrchatEvent> {
        let start = Instant::now();
        let mut detector = CalibrationDetector::default();
        let mut out = Vec::new();
        let mut lines = lines.iter().peekable();
        let mut t = 0.0;
        while t < 120.0 {
            let now = start + Duration::from_secs_f64(t);
            while let Some((_, message)) = lines.next_if(|(at, _)| *at <= t) {
                let line = format!("2026.12.02 22:25:21 Debug      -  {message}");
                out.extend(detector.line(&line, now));
            }
            out.extend(detector.poll(now));
            t += 0.1;
        }
        out
    }

    fn started(lines: &[(f64, &str)]) -> usize {
        events(lines)
            .into_iter()
            .filter(|e| *e == VrchatEvent::CalibrationStarted)
            .count()
    }

    /// One reload as VRChat logs it; `measured` seconds after the IK set-up.
    fn reload<'a>(at: f64, switch: &'a str, ik: &'a str, measured: f64) -> Vec<(f64, &'a str)> {
        vec![
            (at, switch),
            (at, "Measure Human Avatar Avatar isRemeasure:False"),
            (
                at,
                "[Behaviour] Initialize Limb Avatar VRCPlayer[Local] 3 True 1",
            ),
            (at, MEASURE),
            (at + 1.0, "Measure Human Avatar Avatar isRemeasure:False"),
            (at + 1.0, ik),
            (at + 1.0 + measured, MEASURE),
        ]
    }

    const CHICHI: &str = "[Behaviour] Switching Someone to avatar Chichi";
    const RURI: &str = "[Behaviour] Switching Someone to avatar Ruri";
    const SIX: &str = "[Behaviour] Initialize SixPoint Avatar VRCPlayer[Local] 3 True 8";
    const THREE: &str = "[Behaviour] Initialize ThreePoint Avatar VRCPlayer[Local] 3 True 8";
    const ROOM: &str = "[Behaviour] Entering Room: Somewhere";

    #[test]
    fn calibrate_fbt_is_the_same_avatar_without_a_measure() {
        let log = [
            vec![(0.0, ROOM)],
            reload(1.0, CHICHI, SIX, 0.05),
            reload(20.0, CHICHI, SIX, 4.0),
            reload(40.0, CHICHI, SIX, 2.0),
        ]
        .concat();
        assert_eq!(started(&log), 2);
        // The confirm follows the calibration it belongs to.
        assert_eq!(
            events(&log)[events(&log).len() - 2..],
            [VrchatEvent::CalibrationStarted, VrchatEvent::Measured]
        );
    }

    #[test]
    fn first_calibration_after_switching_the_trackers_on() {
        let log = [
            reload(1.0, CHICHI, THREE, 0.0),
            reload(20.0, CHICHI, SIX, 5.0),
        ]
        .concat();
        assert_eq!(started(&log), 1);
    }

    #[test]
    fn other_reloads_are_not_calibrations() {
        // A height change or re-wearing the avatar keeps the calibration.
        let same = [reload(1.0, CHICHI, SIX, 0.0), reload(9.0, CHICHI, SIX, 0.3)].concat();
        assert_eq!(started(&same), 0);
        // A new avatar, even when a slow one is measured seconds later.
        let new = [reload(1.0, CHICHI, SIX, 0.0), reload(9.0, RURI, SIX, 4.0)].concat();
        assert_eq!(started(&new), 0);
        // The same avatar loading slowly in the next world.
        let world = [
            reload(1.0, CHICHI, SIX, 0.0),
            vec![(8.0, ROOM)],
            reload(9.0, CHICHI, SIX, 3.0),
        ]
        .concat();
        assert_eq!(started(&world), 0);
        // Full-body tracking is off.
        let three = [
            reload(1.0, CHICHI, SIX, 0.0),
            reload(9.0, CHICHI, THREE, 4.0),
        ]
        .concat();
        assert_eq!(started(&three), 0);
    }

    #[test]
    fn other_players_never_start_a_calibration() {
        let remote = [
            reload(1.0, CHICHI, SIX, 0.0),
            vec![
                (9.0, CHICHI),
                (
                    9.0,
                    "[Behaviour] Initialize Limb Avatar VRCPlayer[Remote] 7 False 1",
                ),
                (
                    10.0,
                    "[Behaviour] Initialize SixPoint Avatar VRCPlayer[Remote] 7 False 8",
                ),
            ],
        ]
        .concat();
        assert_eq!(started(&remote), 0);
    }

    #[test]
    fn junk_lines_are_ignored() {
        let mut d = CalibrationDetector::default();
        let now = Instant::now();
        for line in [
            "",
            " -  ",
            "[Behaviour] Initialize SixPoint Avatar VRCPlayer[Local] 3 True 8",
            "x -  [Behaviour] Initialize ",
            "x -  [Behaviour] Switching ",
        ] {
            assert_eq!(d.line(line, now), None, "{line:?}");
        }
    }

    #[test]
    fn library_paths_come_from_the_vdf() {
        let vdf = "\"libraryfolders\"\n{\n\t\"0\"\n\t{\n\t\t\"path\"\t\t\"/home/u/.local/share/Steam\"\n\t\t\"label\"\t\t\"\"\n\t}\n\t\"1\"\n\t{\n\t\t\"path\"\t\t\"/mnt/juegos nuevos\"\n\t}\n}\n";
        assert_eq!(
            library_paths(vdf),
            [
                PathBuf::from("/home/u/.local/share/Steam"),
                PathBuf::from("/mnt/juegos nuevos"),
            ]
        );
    }

    #[test]
    fn the_watcher_follows_a_running_log_only_while_active() {
        let dir = std::env::temp_dir().join(format!("snail-vrchat-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("output_log_2026-01-01_00-00-00.txt"), "old\n").unwrap();
        let path = dir.join("output_log_2026-12-02_22-23-37.txt");
        let mut log = File::create(&path).unwrap();
        let mut write = |messages: &[&str]| {
            for m in messages {
                write!(log, "2026.12.02 22:25:21 Debug      -  {m}\r\n\r\n").unwrap();
            }
        };
        let limb = "[Behaviour] Initialize Limb Avatar VRCPlayer[Local] 3 True 1";
        // Already there: worn avatar, and a calibration that must not fire.
        write(&[CHICHI, limb, SIX, MEASURE, CHICHI, limb, SIX]);

        let active = Arc::new(AtomicBool::new(true));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (a, s, d) = (Arc::clone(&active), Arc::clone(&seen), dir.clone());
        let watcher = VrchatLogWatcher::start_in(
            move || vec![d.clone(), PathBuf::from("/nonexistent")],
            move || a.load(Ordering::Acquire),
            move |event| s.lock().unwrap().push(event),
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(1200));
        assert_eq!(*seen.lock().unwrap(), []);

        write(&[CHICHI, limb, SIX]);
        std::thread::sleep(Duration::from_millis(1200));
        assert_eq!(
            *seen.lock().unwrap(),
            [VrchatEvent::AvatarReloaded, VrchatEvent::CalibrationStarted]
        );

        active.store(false, Ordering::Release);
        std::thread::sleep(Duration::from_millis(300));
        seen.lock().unwrap().clear();
        write(&[CHICHI, limb, SIX]);
        std::thread::sleep(Duration::from_millis(1000));
        assert_eq!(*seen.lock().unwrap(), []);
        drop(watcher);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `SNAILXR_VRC_LOG=<file> cargo test -p snail-server real_log -- --ignored --nocapture`
    /// lists the calibrations found in a real log, using its own timestamps.
    #[test]
    #[ignore = "needs a real VRChat log"]
    fn real_log_calibrations() {
        let bytes = std::fs::read(std::env::var_os("SNAILXR_VRC_LOG").unwrap()).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        let mut detector = CalibrationDetector::default();
        let start = Instant::now();
        let mut now = start;
        let mut last = "";
        for line in text.lines() {
            let stamp = line.get(..19).filter(|s| s.as_bytes()[4] == b'.');
            let Some(stamp) = stamp else { continue };
            if stamp != last {
                last = stamp;
                let n = |r: std::ops::Range<usize>| stamp[r].parse::<u64>().unwrap_or(0);
                let s = (n(8..10) * 24 + n(11..13)) * 3600 + n(14..16) * 60 + n(17..19);
                now = now.max(start + Duration::from_secs(s));
            }
            // Whole seconds only: the gate has passed once the second changes.
            if let Some(event) = detector.poll(now) {
                println!("{event:?} before {stamp}");
            }
            detector.line(line, now);
        }
    }
}

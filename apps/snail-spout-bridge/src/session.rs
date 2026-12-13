//! One OBS connection: wait for its `Hello`, keep a helper running next to the
//! game, turn the helper's rings and frames into mirror `Config`, `Buffer` and
//! `Frame` messages, and pass OBS's `Release` back as `FREE`. OBS's `Prefs`
//! (sender, frame rate, alpha) override the command line for this connection.
//!
//! Slot ownership: the helper writes a slot only while it is free; a slot
//! becomes OBS's with `Frame` and free again with `Release` (or at once if the
//! `Frame` could not be sent). So no slot is written while OBS reads it, as
//! the mirror protocol requires.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use snail_local_ipc::mirror::{
    MirrorByeReason, MirrorConfig, MirrorConnection, MirrorListener, MirrorMessage, MirrorMode,
    MirrorPrefs, DRM_FORMAT_ABGR8888, MIRROR_CAP_SHM, MIRROR_PREFS_KEEP_ALPHA,
};
use snail_local_ipc::SystemMonotonicClock;
use snail_spout::channel::{BridgeMsg, HelperMsg};
use snail_spout::game::find_game;
use snail_spout::sender::{format_name, pixel_order};
use snail_spout::RING_SLOTS;

use crate::container::{GameView, SHM_INSIDE};
use crate::launch::{read_procs, Helper, HelperArgs};
use crate::ring::Ring;

pub enum Event {
    Client(MirrorMessage),
    ClientGone(String),
    Helper(u64, HelperMsg),
    HelperGone(u64),
}

pub struct Settings {
    pub appid: String,
    pub exe: String,
    /// The helper on the host; each game gets it placed where it can see it.
    pub helper: PathBuf,
    pub helper_args: HelperArgs,
    pub tag: String,
}

const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
const RETRY_GAME: Duration = Duration::from_secs(2);
const RETRY_FAILED: Duration = Duration::from_secs(5);
const HELPER_GRACE: Duration = Duration::from_secs(3);
/// Frame rates a client may ask for (the helper's own range).
const FPS_RANGE: std::ops::RangeInclusive<u32> = 1..=144;

/// `base` with the client's `prefs` applied: zero fps and an empty sender
/// keep the command line's choice.
pub fn apply_prefs(base: &HelperArgs, prefs: &MirrorPrefs) -> HelperArgs {
    let name = prefs.sender_name();
    let name = name.trim();
    HelperArgs {
        sender: if name.is_empty() {
            base.sender.clone()
        } else {
            Some(name.to_owned())
        },
        fps: if prefs.fps == 0 {
            base.fps
        } else {
            prefs.fps.clamp(*FPS_RANGE.start(), *FPS_RANGE.end())
        },
        keep_alpha: prefs.flags & MIRROR_PREFS_KEEP_ALPHA != 0,
    }
}

fn log(text: impl AsRef<str>) {
    eprintln!("snail-spout-bridge: {}", text.as_ref());
}

fn now_ns() -> u64 {
    SystemMonotonicClock
        .now()
        .map(|t| t.as_nanos())
        .unwrap_or(0)
}

/// Serves `conn` until OBS disconnects. Other clients that connect meanwhile
/// are told `Busy`.
pub fn serve(conn: MirrorConnection, listener: &MirrorListener, settings: &Settings) {
    let conn = Arc::new(conn);
    let (tx, rx) = mpsc::channel::<Event>();
    let stop = Arc::new(AtomicBool::new(false));
    {
        let (conn, tx, stop) = (Arc::clone(&conn), tx.clone(), Arc::clone(&stop));
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                match conn.recv(Duration::from_millis(500)) {
                    Ok(Some((msg, _fd))) => {
                        if tx.send(Event::Client(msg)).is_err() {
                            return;
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        let _ = tx.send(Event::ClientGone(e.to_string()));
                        return;
                    }
                }
            }
        });
    }

    let mut session = Session {
        conn,
        settings,
        args: settings.helper_args.clone(),
        events: tx,
        helper: None,
        next_helper_id: 1,
        ring: None,
        shm_dir: None,
        generation: 0,
        next_attempt: Instant::now(),
        said: String::new(),
        greeted: false,
        frames: 0,
    };
    let started = Instant::now();
    loop {
        if let Ok(Some(other)) = listener.accept() {
            let _ = other.send(
                &MirrorMessage::Bye {
                    reason: MirrorByeReason::Busy,
                },
                None,
                true,
            );
        }
        if !session.greeted && started.elapsed() > HELLO_TIMEOUT {
            log("OBS did not say hello; closing");
            break;
        }
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(Event::Client(msg)) => {
                if !session.on_client(msg) {
                    break;
                }
            }
            Ok(Event::ClientGone(why)) => {
                log(format!("OBS disconnected ({why})"));
                break;
            }
            Ok(Event::Helper(id, msg)) => session.on_helper(id, msg),
            Ok(Event::HelperGone(id)) => session.on_helper_gone(id),
            // Start the helper only when OBS has nothing more queued, so the
            // `Prefs` that follow `Hello` are already applied.
            Err(RecvTimeoutError::Timeout) => {
                if session.greeted
                    && session.helper.is_none()
                    && Instant::now() >= session.next_attempt
                {
                    session.start_helper();
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    stop.store(true, Ordering::Relaxed);
    if let Some(helper) = session.helper.take() {
        helper.stop(HELPER_GRACE);
    }
    session.ring = None;
}

struct Session<'a> {
    conn: Arc<MirrorConnection>,
    settings: &'a Settings,
    /// This connection's helper arguments (the command line plus `Prefs`).
    args: HelperArgs,
    events: mpsc::Sender<Event>,
    helper: Option<Helper>,
    next_helper_id: u64,
    ring: Option<Ring>,
    /// The running helper's game's `/dev/shm`, as the host reaches it.
    shm_dir: Option<PathBuf>,
    generation: u32,
    next_attempt: Instant,
    /// The last status line logged, to say each one once.
    said: String,
    greeted: bool,
    frames: u64,
}

impl Session<'_> {
    fn say(&mut self, text: String) {
        if text != self.said {
            log(&text);
            self.said = text;
        }
    }

    fn send_client(&self, msg: &MirrorMessage, fd: Option<&std::os::fd::OwnedFd>) -> bool {
        match self.conn.send(msg, fd, true) {
            Ok(sent) => sent,
            Err(e) => {
                log(format!("cannot send to OBS: {e}"));
                false
            }
        }
    }

    fn send_helper(&mut self, msg: &BridgeMsg) {
        if let Some(helper) = self.helper.as_mut() {
            if let Err(e) = helper.send(msg) {
                log(format!("cannot talk to the helper: {e}"));
            }
        }
    }

    /// `false` ends the session.
    fn on_client(&mut self, msg: MirrorMessage) -> bool {
        match msg {
            MirrorMessage::Hello { caps } if !self.greeted => {
                if caps & MIRROR_CAP_SHM == 0 {
                    log("OBS cannot read shared memory; this source only offers it");
                    self.send_client(
                        &MirrorMessage::Bye {
                            reason: MirrorByeReason::Unsupported,
                        },
                        None,
                    );
                    return false;
                }
                self.greeted = true;
                log("OBS connected");
            }
            MirrorMessage::Prefs(prefs) if self.greeted => {
                let args = apply_prefs(&self.settings.helper_args, &prefs);
                if args != self.args {
                    log(format!(
                        "OBS asks for sender {}, {} fps, {}",
                        args.sender.as_deref().unwrap_or("auto"),
                        args.fps,
                        if args.keep_alpha {
                            "with alpha"
                        } else {
                            "opaque"
                        }
                    ));
                    self.args = args;
                    if let Some(helper) = self.helper.take() {
                        helper.stop(HELPER_GRACE);
                        self.ring = None;
                        self.next_attempt = Instant::now();
                    }
                }
            }
            MirrorMessage::Release { generation, slot } => {
                let Some(ring) = self.ring.as_mut() else {
                    return true;
                };
                if generation != ring.generation {
                    return true;
                }
                if let Some(held) = ring.held.get_mut(slot as usize) {
                    if *held {
                        *held = false;
                        self.send_helper(&BridgeMsg::Free { generation, slot });
                    }
                }
            }
            _ => {}
        }
        true
    }

    fn start_helper(&mut self) {
        let procs = read_procs();
        let Some(game) = find_game(&procs, &self.settings.appid, &self.settings.exe) else {
            self.say(format!(
                "waiting for {} (Steam app {}) to run under Proton",
                self.settings.exe, self.settings.appid
            ));
            self.next_attempt = Instant::now() + RETRY_GAME;
            return;
        };
        let view = GameView::of(game.pid);
        let shm_dir = view.shm_dir();
        let started = view
            .place_helper(&self.settings.helper, game.var("HOME"))
            .and_then(|helper| {
                if !shm_dir.is_dir() {
                    return Err(format!("the game has no {SHM_INSIDE}"));
                }
                let id = self.next_helper_id;
                self.next_helper_id += 1;
                Helper::start(id, game, &view, &helper, &self.args, self.events.clone())
                    .map(|started| (started, helper))
            });
        match started {
            Ok((helper, path)) => {
                log(format!(
                    "helper {} started next to {} (pid {})",
                    path.display(),
                    game.arg0,
                    game.pid
                ));
                self.said.clear();
                self.helper = Some(helper);
                self.shm_dir = Some(shm_dir);
            }
            Err(e) => {
                self.say(format!("cannot start the helper: {e}"));
                self.next_attempt = Instant::now() + RETRY_FAILED;
            }
        }
    }

    fn on_helper_gone(&mut self, id: u64) {
        if self.helper.as_ref().is_some_and(|h| h.id == id) {
            if let Some(helper) = self.helper.take() {
                helper.stop(HELPER_GRACE);
            }
            self.ring = None;
            self.shm_dir = None;
            log("the helper ended (game closed?); looking again");
            self.next_attempt = Instant::now() + RETRY_GAME;
        }
    }

    fn on_helper(&mut self, id: u64, msg: HelperMsg) {
        if self.helper.as_ref().is_none_or(|h| h.id != id) {
            return;
        }
        match msg {
            HelperMsg::Wait { reason } => self.say(reason),
            HelperMsg::Log { text } => log(format!("helper: {text}")),
            HelperMsg::Sender {
                width,
                height,
                format,
                name,
            } => self.new_ring(width, height, format, &name),
            HelperMsg::Mapped { generation } => self.ring_mapped(generation),
            HelperMsg::Frame {
                generation,
                slot,
                sequence,
            } => self.frame(generation, slot, sequence),
        }
    }

    fn new_ring(&mut self, width: u32, height: u32, format: u32, name: &str) {
        self.ring = None;
        if pixel_order(format).is_none() {
            self.say(format!(
                "sender {name:?} uses {} ({format}), which is not supported",
                format_name(format)
            ));
            return;
        }
        let Some(shm_dir) = self.shm_dir.clone() else {
            return;
        };
        self.generation = self.generation.wrapping_add(1).max(1);
        let ring = match Ring::create(
            &shm_dir,
            &self.settings.tag,
            self.generation,
            width,
            height,
            RING_SLOTS,
        ) {
            Ok(ring) => ring,
            Err(e) => {
                log(format!(
                    "cannot create the ring in {}: {e}",
                    shm_dir.display()
                ));
                return;
            }
        };
        // The helper opens the slots by the game's name for its /dev/shm.
        let inside = ring
            .prefix
            .file_name()
            .map(|name| Path::new(SHM_INSIDE).join(name));
        let Some(prefix) = inside.as_deref().and_then(snail_spout::game::wine_path) else {
            log("the ring path is not absolute UTF-8");
            return;
        };
        log(format!(
            "sender {name:?}: {width}x{height} {}; ring generation {}",
            format_name(format),
            ring.generation
        ));
        let msg = BridgeMsg::Ring {
            generation: ring.generation,
            width,
            height,
            stride: ring.stride,
            slots: ring.slots(),
            prefix,
        };
        self.ring = Some(ring);
        self.send_helper(&msg);
    }

    fn ring_mapped(&mut self, generation: u32) {
        let Some(ring) = self.ring.as_mut() else {
            return;
        };
        if generation != ring.generation || ring.mapped {
            return;
        }
        ring.unlink();
        let fds = match ring.fds() {
            Ok(fds) => fds,
            Err(e) => {
                log(format!("cannot share the ring: {e}"));
                self.ring = None;
                return;
            }
        };
        let config = MirrorConfig {
            generation,
            width: ring.width,
            height: ring.height,
            drm_fourcc: DRM_FORMAT_ABGR8888,
            modifier: 0,
            stride: ring.stride,
            offset: 0,
            size: ring.size,
            slots: ring.slots(),
            mode: MirrorMode::Shm,
            fps: self.args.fps,
        };
        // Config and buffers must all arrive: send them blocking.
        let mut ok = self
            .conn
            .send(&MirrorMessage::Config(config), None, false)
            .is_ok();
        for (slot, fd) in fds.iter().enumerate() {
            if !ok {
                break;
            }
            ok &= self
                .conn
                .send(
                    &MirrorMessage::Buffer {
                        generation,
                        slot: slot as u32,
                    },
                    Some(fd),
                    false,
                )
                .is_ok();
        }
        if ok {
            if let Some(ring) = self.ring.as_mut() {
                ring.mapped = true;
            }
        } else {
            log("cannot send the buffers to OBS");
            self.ring = None;
        }
    }

    fn frame(&mut self, generation: u32, slot: u32, sequence: u64) {
        let Some(ring) = self.ring.as_mut() else {
            return;
        };
        if generation != ring.generation || !ring.mapped || slot >= ring.slots() {
            return;
        }
        let msg = MirrorMessage::Frame {
            generation,
            slot,
            sequence,
            pts_ns: now_ns(),
        };
        if self.send_client(&msg, None) {
            if let Some(ring) = self.ring.as_mut() {
                ring.held[slot as usize] = true;
            }
            self.frames += 1;
            if self.frames == 1 {
                log("first frame sent to OBS");
            }
        } else {
            // OBS is behind: give the slot straight back.
            self.send_helper(&BridgeMsg::Free { generation, slot });
        }
    }
}

/// The default helper: next to this program, else the development build.
pub fn default_helper() -> PathBuf {
    let beside = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.join(snail_spout::HELPER_EXE)));
    match beside {
        Some(path) if path.is_file() => path,
        _ => Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../snail-spout-helper/target/x86_64-pc-windows-gnu/release")
            .join(snail_spout::HELPER_EXE),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> HelperArgs {
        HelperArgs {
            sender: None,
            fps: 60,
            keep_alpha: false,
        }
    }

    #[test]
    fn empty_prefs_keep_the_command_line() {
        let prefs = MirrorPrefs::new(0, 0, "").unwrap();
        assert_eq!(apply_prefs(&base(), &prefs), base());
    }

    #[test]
    fn prefs_override_and_clamp() {
        let prefs = MirrorPrefs::new(500, MIRROR_PREFS_KEEP_ALPHA, " VRCSender2 ").unwrap();
        let args = apply_prefs(&base(), &prefs);
        assert_eq!(args.sender.as_deref(), Some("VRCSender2"));
        assert_eq!(args.fps, 144);
        assert!(args.keep_alpha);
        let slow = MirrorPrefs::new(30, 0, "").unwrap();
        assert_eq!(apply_prefs(&base(), &slow).fps, 30);
    }
}

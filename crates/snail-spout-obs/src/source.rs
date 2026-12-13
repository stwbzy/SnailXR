//! The OBS callbacks and the socket worker.
//!
//! Threads: a worker per source owns the connection's reading side; the
//! graphics thread imports buffers, uploads the newest frame and sends
//! `Release` itself (a non-blocking send on the same socket, so a slot goes
//! back at once). `show`/`hide` decide whether the worker stays connected:
//! hidden for [`LINGER`], it disconnects and the bridge stops the helper.

use std::ffi::{c_void, CString};
use std::fs::File;
use std::os::fd::OwnedFd;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use snail_local_ipc::mirror::{
    MirrorByeReason, MirrorConfig, MirrorConnection, MirrorMessage, MirrorPrefs, MIRROR_CAP_SHM,
    MIRROR_PREFS_KEEP_ALPHA,
};

use crate::obs::{self, ObsData, ObsProperties, ObsSource, LOG_INFO, LOG_WARNING};
use crate::state::{flip_flags, obs_fps, valid_config, FrameQueue, SlotRef, MAX_SLOTS};
use crate::texts;

/// Hidden this long, the source disconnects (a quick scene switch keeps it).
const LINGER: Duration = Duration::from_secs(3);
const RETRY: Duration = Duration::from_secs(1);
const RETRY_AFTER_BYE: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(100);

const K_SENDER: &std::ffi::CStr = c"sender";
const K_FPS: &std::ffi::CStr = c"fps";
const K_ALPHA: &std::ffi::CStr = c"keep_alpha";
const K_FLIP_H: &std::ffi::CStr = c"flip_h";
const K_FLIP_V: &std::ffi::CStr = c"flip_v";
const K_SOCKET: &std::ffi::CStr = c"socket";

/// What the properties window shows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Status {
    Idle,
    NoBridge,
    Waiting,
    Busy,
    Refused,
    Receiving(u32, u32),
}

struct Shared {
    path: PathBuf,
    path_changed: bool,
    prefs: MirrorPrefs,
    prefs_changed: bool,
    shown: bool,
    hidden_since: Option<Instant>,
    stop: bool,
    status: Status,
    /// The live connection, for the graphics thread's `Release`.
    conn: Option<Arc<MirrorConnection>>,
    /// Complete buffers the graphics thread has not imported yet.
    setup: Option<(MirrorConfig, Vec<OwnedFd>)>,
    /// The graphics thread drops its buffers (connection gone).
    clear: bool,
    queue: FrameQueue,
    /// Slot currently being uploaded on the graphics thread (cannot be released by `hide()`).
    uploading: Option<SlotRef>,
    /// Set if `hide()` wanted to release `uploading` while the upload was in progress.
    release_after_upload: bool,
    /// Slots to give back that could not be sent yet.
    releases: Vec<SlotRef>,
}

impl Shared {
    fn wants_connection(&self) -> bool {
        self.shown || self.hidden_since.is_some_and(|t| t.elapsed() < LINGER)
    }

    fn forget_connection(&mut self) {
        self.conn = None;
        self.setup = None;
        self.clear = true;
        self.queue.reset();
        self.uploading = None;
        self.release_after_upload = false;
        self.releases.clear();
    }
}

struct Inner {
    state: Mutex<Shared>,
    wake: Condvar,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Sends the queued `Release`s; keeps the ones the socket did not take.
    fn flush_releases(&self) {
        let (conn, releases) = {
            let mut s = self.lock();
            if s.releases.is_empty() {
                return;
            }
            (s.conn.clone(), std::mem::take(&mut s.releases))
        };
        let Some(conn) = conn else {
            return;
        };
        let mut left = Vec::new();
        for r in releases {
            let msg = MirrorMessage::Release {
                generation: r.generation,
                slot: r.slot,
            };
            if !matches!(conn.send(&msg, None, true), Ok(true)) {
                left.push(r);
            }
        }
        if !left.is_empty() {
            let mut s = self.lock();
            if s.conn.as_ref().is_some_and(|c| Arc::ptr_eq(c, &conn)) {
                left.append(&mut s.releases);
                s.releases = left;
            }
        }
    }
}

/// A read-only mapping of one slot.
struct Map {
    ptr: *mut c_void,
    len: usize,
}

impl Map {
    fn new(fd: &OwnedFd, len: usize) -> Option<Self> {
        use std::os::fd::AsRawFd;
        // SAFETY: a fresh shared read-only mapping of a file we hold; the
        // length was checked against the file's size.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        (ptr != libc::MAP_FAILED).then_some(Self { ptr, len })
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        // SAFETY: unmaps exactly what `new` mapped.
        unsafe { libc::munmap(self.ptr, self.len) };
    }
}

/// Graphics-thread state.
struct Gfx {
    config: Option<MirrorConfig>,
    /// Single GPU texture shared across SHM slots (saves `(slots - 1)` copies in VRAM).
    texture: *mut obs::GsTexture,
    maps: Vec<Map>,
}

impl Default for Gfx {
    fn default() -> Self {
        Self {
            config: None,
            texture: std::ptr::null_mut(),
            maps: Vec::new(),
        }
    }
}

impl Gfx {
    /// Needs the graphics context.
    fn destroy(&mut self) {
        if !self.texture.is_null() {
            // SAFETY: created by gs_texture_create, destroyed once.
            unsafe { obs::gs_texture_destroy(self.texture) };
            self.texture = std::ptr::null_mut();
        }
        self.maps.clear();
        self.config = None;
    }

    /// Needs the graphics context.
    fn import(&mut self, config: MirrorConfig, fds: &[OwnedFd]) -> bool {
        self.destroy();
        let Ok(len) = usize::try_from(config.size) else {
            return false;
        };
        for fd in fds {
            let Some(map) = Map::new(fd, len) else {
                self.destroy();
                return false;
            };
            self.maps.push(map);
        }
        // SAFETY: plain texture creation with no initial data.
        let tex = unsafe {
            obs::gs_texture_create(
                config.width,
                config.height,
                obs::GS_RGBA,
                1,
                std::ptr::null(),
                obs::GS_DYNAMIC,
            )
        };
        if tex.is_null() {
            self.destroy();
            return false;
        }
        self.texture = tex;
        self.config = Some(config);
        true
    }
}

struct Source {
    inner: Arc<Inner>,
    worker: Option<JoinHandle<()>>,
    gfx: Mutex<Gfx>,
    width: AtomicU32,
    height: AtomicU32,
    flip_h: AtomicBool,
    flip_v: AtomicBool,
}

fn default_socket() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match home {
        Some(h) if h.is_absolute() => h.join(".local/share/snailxr/run"),
        _ => match std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) {
            Some(r) if r.is_absolute() => r.join("snailxr"),
            _ => PathBuf::from("/nonexistent"),
        },
    }
    .join(snail_spout::SPOUT_SOCKET_NAME)
}

// ------------------------------------------------------------------ worker

fn worker(inner: Arc<Inner>) {
    let mut conn: Option<Arc<MirrorConnection>> = None;
    let mut incoming: Option<(MirrorConfig, Vec<Option<OwnedFd>>)> = None;
    let mut next_attempt = Instant::now();
    let mut said_no_bridge = false;

    let disconnect = |conn: &mut Option<Arc<MirrorConnection>>, status: Status| {
        if conn.take().is_some() {
            let mut s = inner.lock();
            s.forget_connection();
            s.status = status;
        }
    };

    loop {
        let (want, path, path_changed, prefs) = {
            let mut s = inner.lock();
            if s.stop {
                break;
            }
            let want = s.wants_connection();
            let path_changed = std::mem::take(&mut s.path_changed);
            let prefs = std::mem::take(&mut s.prefs_changed).then_some(s.prefs);
            (want, s.path.clone(), path_changed, prefs)
        };
        if path_changed {
            said_no_bridge = false;
            next_attempt = Instant::now();
        }
        if (!want || path_changed) && conn.is_some() {
            if !want {
                obs::log(LOG_INFO, "source hidden; disconnecting from the bridge");
            }
            disconnect(&mut conn, Status::Idle);
            incoming = None;
        }
        if !want {
            let mut s = inner.lock();
            s.status = Status::Idle;
            if !s.stop && !s.wants_connection() {
                let _ = inner.wake.wait_timeout(s, Duration::from_millis(500));
            }
            continue;
        }

        let Some(c) = conn.clone() else {
            let now = Instant::now();
            if now < next_attempt {
                let s = inner.lock();
                if !s.stop && !s.path_changed && s.wants_connection() {
                    let _ = inner
                        .wake
                        .wait_timeout(s, (next_attempt - now).min(POLL * 5));
                }
                continue;
            }
            next_attempt = now + RETRY;
            match connect(&path, &inner) {
                Ok((c, sent_prefs)) => {
                    obs::log(LOG_INFO, &format!("connected to {}", path.display()));
                    said_no_bridge = false;
                    let c = Arc::new(c);
                    let mut s = inner.lock();
                    s.conn = Some(Arc::clone(&c));
                    s.status = Status::Waiting;
                    if s.prefs == sent_prefs {
                        s.prefs_changed = false;
                    }
                    drop(s);
                    conn = Some(c);
                }
                Err(e) => {
                    if !said_no_bridge {
                        obs::log(
                            LOG_WARNING,
                            &format!("cannot reach {} ({e}); retrying", path.display()),
                        );
                        said_no_bridge = true;
                    }
                    inner.lock().status = Status::NoBridge;
                }
            }
            continue;
        };

        if let Some(prefs) = prefs {
            if !matches!(c.send(&MirrorMessage::Prefs(prefs), None, false), Ok(true)) {
                disconnect(&mut conn, Status::NoBridge);
                incoming = None;
                continue;
            }
        }
        inner.flush_releases();
        match c.recv(POLL) {
            Ok(None) => {}
            Ok(Some((msg, fd))) => {
                if let Some((status, retry)) = on_message(&inner, &mut incoming, msg, fd) {
                    disconnect(&mut conn, status);
                    incoming = None;
                    next_attempt = Instant::now() + retry;
                }
            }
            Err(e) => {
                obs::log(LOG_INFO, &format!("bridge disconnected ({e})"));
                disconnect(&mut conn, Status::NoBridge);
                incoming = None;
                next_attempt = Instant::now() + RETRY;
            }
        }
    }
    disconnect(&mut conn, Status::Idle);
}

fn connect(
    path: &std::path::Path,
    inner: &Inner,
) -> std::io::Result<(MirrorConnection, MirrorPrefs)> {
    let c = MirrorConnection::connect(path, Duration::from_millis(500))?;
    let prefs = inner.lock().prefs;
    for msg in [
        MirrorMessage::Hello {
            caps: MIRROR_CAP_SHM,
        },
        MirrorMessage::Prefs(prefs),
    ] {
        if !c.send(&msg, None, false)? {
            return Err(std::io::ErrorKind::WouldBlock.into());
        }
    }
    Ok((c, prefs))
}

/// Handles one message. `Some((status, retry))` ends the connection.
fn on_message(
    inner: &Inner,
    incoming: &mut Option<(MirrorConfig, Vec<Option<OwnedFd>>)>,
    msg: MirrorMessage,
    fd: Option<OwnedFd>,
) -> Option<(Status, Duration)> {
    match msg {
        MirrorMessage::Config(config) => {
            if valid_config(&config) {
                *incoming = Some((config, (0..config.slots).map(|_| None).collect()));
            } else {
                obs::log(LOG_WARNING, &format!("unusable configuration {config:?}"));
                *incoming = None;
            }
        }
        MirrorMessage::Buffer { generation, slot } => {
            let (Some((config, fds)), Some(fd)) = (incoming.as_mut(), fd) else {
                return None;
            };
            if generation != config.generation || slot >= config.slots {
                return None;
            }
            let file = File::from(fd);
            if file.metadata().map(|m| m.len()).unwrap_or(0) < config.size {
                obs::log(LOG_WARNING, "a buffer is smaller than its configuration");
                return None;
            }
            fds[slot as usize] = Some(OwnedFd::from(file));
            if fds.iter().all(Option::is_some) {
                let (config, fds) = incoming.take().expect("checked above");
                let fds: Vec<OwnedFd> = fds.into_iter().flatten().collect();
                obs::log(
                    LOG_INFO,
                    &format!(
                        "{}x{}, {} buffers, {} fps",
                        config.width, config.height, config.slots, config.fps
                    ),
                );
                let mut s = inner.lock();
                s.status = Status::Receiving(config.width, config.height);
                s.setup = Some((config, fds));
            }
        }
        MirrorMessage::Frame {
            generation, slot, ..
        } => {
            if slot < MAX_SLOTS {
                let mut s = inner.lock();
                if let Some(old) = s.queue.on_frame(SlotRef { generation, slot }) {
                    s.releases.push(old);
                }
            }
        }
        MirrorMessage::Bye { reason } => {
            obs::log(LOG_INFO, &format!("bridge said goodbye: {reason:?}"));
            let status = match reason {
                MirrorByeReason::Busy => Status::Busy,
                MirrorByeReason::Unsupported => Status::Refused,
                _ => Status::NoBridge,
            };
            return Some((status, RETRY_AFTER_BYE));
        }
        _ => {}
    }
    None
}

// ---------------------------------------------------------------- settings

/// Reads the settings: updates the flips, returns (socket, prefs).
///
/// # Safety
/// `settings` is a live `obs_data_t`.
unsafe fn read_settings(settings: *mut ObsData) -> (PathBuf, MirrorPrefs, bool, bool) {
    // SAFETY: the caller's promise; keys are NUL-terminated literals.
    let (socket, sender, fps, alpha, flip_h, flip_v) = unsafe {
        (
            obs::c_str(obs::obs_data_get_string(settings, K_SOCKET.as_ptr())),
            obs::c_str(obs::obs_data_get_string(settings, K_SENDER.as_ptr())),
            obs::obs_data_get_int(settings, K_FPS.as_ptr()),
            obs::obs_data_get_bool(settings, K_ALPHA.as_ptr()),
            obs::obs_data_get_bool(settings, K_FLIP_H.as_ptr()),
            obs::obs_data_get_bool(settings, K_FLIP_V.as_ptr()),
        )
    };
    let socket = if socket.trim().is_empty() {
        default_socket()
    } else {
        PathBuf::from(socket.trim())
    };
    let fps = match u32::try_from(fps) {
        Ok(f) if f > 0 => f.min(144),
        // SAFETY: a plain libobs getter.
        _ => obs_fps(unsafe { obs::obs_get_frame_interval_ns() }),
    };
    let flags = if alpha { MIRROR_PREFS_KEEP_ALPHA } else { 0 };
    let prefs = MirrorPrefs::new(fps, flags, sender.trim()).unwrap_or_else(|| {
        obs::log(
            LOG_WARNING,
            "sender name too long (48 bytes at most); using automatic",
        );
        MirrorPrefs::new(fps, flags, "").expect("empty name fits")
    });
    (socket, prefs, flip_h, flip_v)
}

// --------------------------------------------------------------- callbacks

fn guard<R>(fallback: R, f: impl FnOnce() -> R) -> R {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| {
        obs::log(LOG_WARNING, "internal error (panic) caught");
        fallback
    })
}

/// # Safety
/// `data` is NULL or a pointer from [`create`] not yet destroyed.
unsafe fn source<'a>(data: *mut c_void) -> Option<&'a Source> {
    // SAFETY: the caller's promise.
    unsafe { data.cast::<Source>().as_ref() }
}

unsafe extern "C" fn get_name(_type_data: *mut c_void) -> *const std::ffi::c_char {
    guard(c"VRChat camera (SnailXR)".as_ptr(), || {
        texts::name_for(&obs::locale()).as_ptr()
    })
}

unsafe extern "C" fn create(settings: *mut ObsData, _source: *mut ObsSource) -> *mut c_void {
    guard(std::ptr::null_mut(), || {
        // SAFETY: OBS passes live settings.
        let (path, prefs, flip_h, flip_v) = unsafe { read_settings(settings) };
        let inner = Arc::new(Inner {
            state: Mutex::new(Shared {
                path,
                path_changed: false,
                prefs,
                prefs_changed: false,
                shown: false,
                hidden_since: None,
                stop: false,
                status: Status::Idle,
                conn: None,
                setup: None,
                clear: false,
                queue: FrameQueue::default(),
                uploading: None,
                release_after_upload: false,
                releases: Vec::new(),
            }),
            wake: Condvar::new(),
        });
        let worker = {
            let inner = Arc::clone(&inner);
            std::thread::Builder::new()
                .name("snailxr-spout".into())
                .spawn(move || worker(inner))
                .map_err(|e| obs::log(LOG_WARNING, &format!("no worker thread: {e}")))
                .ok()
        };
        let source = Box::new(Source {
            inner,
            worker,
            gfx: Mutex::new(Gfx::default()),
            width: AtomicU32::new(1920),
            height: AtomicU32::new(1080),
            flip_h: AtomicBool::new(flip_h),
            flip_v: AtomicBool::new(flip_v),
        });
        Box::into_raw(source).cast()
    })
}

unsafe extern "C" fn destroy(data: *mut c_void) {
    if data.is_null() {
        return;
    }
    guard((), || {
        // SAFETY: from `create`, destroyed once by OBS.
        let mut source = unsafe { Box::from_raw(data.cast::<Source>()) };
        source.inner.lock().stop = true;
        source.inner.wake.notify_all();
        if let Some(worker) = source.worker.take() {
            let _ = worker.join();
        }
        let gfx = source.gfx.get_mut().unwrap_or_else(|e| e.into_inner());
        if !gfx.texture.is_null() {
            // SAFETY: textures must be destroyed inside the graphics context.
            unsafe { obs::obs_enter_graphics() };
            gfx.destroy();
            // SAFETY: pairs with obs_enter_graphics.
            unsafe { obs::obs_leave_graphics() };
        }
    });
}

unsafe extern "C" fn update(data: *mut c_void, settings: *mut ObsData) {
    guard((), || {
        // SAFETY: OBS passes our pointer and live settings.
        let Some(source) = (unsafe { source(data) }) else {
            return;
        };
        // SAFETY: as above.
        let (path, prefs, flip_h, flip_v) = unsafe { read_settings(settings) };
        source.flip_h.store(flip_h, Ordering::Relaxed);
        source.flip_v.store(flip_v, Ordering::Relaxed);
        let mut s = source.inner.lock();
        if s.path != path {
            s.path = path;
            s.path_changed = true;
        }
        if s.prefs != prefs {
            s.prefs = prefs;
            s.prefs_changed = true;
        }
        drop(s);
        source.inner.wake.notify_all();
    });
}

unsafe extern "C" fn show(data: *mut c_void) {
    guard((), || {
        // SAFETY: OBS passes our pointer.
        let Some(source) = (unsafe { source(data) }) else {
            return;
        };
        let mut s = source.inner.lock();
        s.shown = true;
        s.hidden_since = None;
        drop(s);
        source.inner.wake.notify_all();
    });
}

unsafe extern "C" fn hide(data: *mut c_void) {
    guard((), || {
        // SAFETY: OBS passes our pointer.
        let Some(source) = (unsafe { source(data) }) else {
            return;
        };
        let mut s = source.inner.lock();
        s.shown = false;
        s.hidden_since = Some(Instant::now());
        let back = s.queue.hide();
        for r in back {
            if s.uploading == Some(r) {
                s.release_after_upload = true;
            } else {
                s.releases.push(r);
            }
        }
        drop(s);
        source.inner.flush_releases();
        source.inner.wake.notify_all();
    });
}

unsafe extern "C" fn get_width(data: *mut c_void) -> u32 {
    // SAFETY: OBS passes our pointer.
    unsafe { source(data) }.map_or(0, |s| s.width.load(Ordering::Relaxed))
}

unsafe extern "C" fn get_height(data: *mut c_void) -> u32 {
    // SAFETY: OBS passes our pointer.
    unsafe { source(data) }.map_or(0, |s| s.height.load(Ordering::Relaxed))
}

unsafe extern "C" fn get_defaults(settings: *mut ObsData) {
    guard((), || {
        let socket =
            CString::new(default_socket().to_string_lossy().into_owned()).unwrap_or_default();
        // SAFETY: OBS passes live settings; keys and values are C strings.
        unsafe {
            obs::obs_data_set_default_string(settings, K_SOCKET.as_ptr(), socket.as_ptr());
            obs::obs_data_set_default_string(settings, K_SENDER.as_ptr(), c"".as_ptr());
            obs::obs_data_set_default_int(settings, K_FPS.as_ptr(), 0);
            obs::obs_data_set_default_bool(settings, K_ALPHA.as_ptr(), false);
            obs::obs_data_set_default_bool(settings, K_FLIP_H.as_ptr(), false);
            obs::obs_data_set_default_bool(settings, K_FLIP_V.as_ptr(), false);
        }
    });
}

fn cstring(text: &str) -> CString {
    CString::new(text.replace('\0', " ")).unwrap_or_default()
}

unsafe extern "C" fn get_properties(data: *mut c_void) -> *mut ObsProperties {
    guard(std::ptr::null_mut(), || {
        let t = texts::for_locale(&obs::locale());
        // SAFETY: OBS passes our pointer or NULL.
        let status = unsafe { source(data) }.map(|s| s.inner.lock().status);
        let status = match status {
            None | Some(Status::Idle) => t.idle.to_owned(),
            Some(Status::NoBridge) => t.no_bridge.to_owned(),
            Some(Status::Waiting) => t.waiting.to_owned(),
            Some(Status::Busy) => t.busy.to_owned(),
            Some(Status::Refused) => t.refused.to_owned(),
            Some(Status::Receiving(w, h)) => format!("{} {w}×{h}.", t.receiving),
        };
        // OBS copies every name and description it is given.
        // SAFETY: plain libobs calls with live C strings.
        unsafe {
            let props = obs::obs_properties_create();
            let text = |key: &std::ffi::CStr, label: &str, kind: u32| {
                obs::obs_properties_add_text(props, key.as_ptr(), cstring(label).as_ptr(), kind)
            };
            text(c"status", &status, obs::OBS_TEXT_INFO);
            text(c"help", t.help, obs::OBS_TEXT_INFO);
            let sender = text(K_SENDER, t.sender, obs::OBS_TEXT_DEFAULT);
            obs::obs_property_set_long_description(sender, cstring(t.sender_help).as_ptr());
            let fps = obs::obs_properties_add_list(
                props,
                K_FPS.as_ptr(),
                cstring(t.fps).as_ptr(),
                obs::OBS_COMBO_TYPE_LIST,
                obs::OBS_COMBO_FORMAT_INT,
            );
            obs::obs_property_list_add_int(fps, cstring(t.fps_obs).as_ptr(), 0);
            for n in [30_i64, 60, 90, 120] {
                obs::obs_property_list_add_int(fps, cstring(&n.to_string()).as_ptr(), n);
            }
            for (key, label) in [
                (K_ALPHA, t.keep_alpha),
                (K_FLIP_H, t.flip_h),
                (K_FLIP_V, t.flip_v),
            ] {
                obs::obs_properties_add_bool(props, key.as_ptr(), cstring(label).as_ptr());
            }
            text(K_SOCKET, t.socket, obs::OBS_TEXT_DEFAULT);
            props
        }
    })
}

unsafe extern "C" fn video_render(data: *mut c_void, _effect: *mut obs::GsEffect) {
    guard((), || {
        // SAFETY: OBS passes our pointer, inside the graphics context.
        if let Some(source) = unsafe { source(data) } {
            render(source);
        }
    });
}

/// Runs in the graphics thread with the context active.
fn render(source: &Source) {
    let inner = &source.inner;
    let mut gfx = source.gfx.lock().unwrap_or_else(|e| e.into_inner());
    let (setup, clear) = {
        let mut s = inner.lock();
        (s.setup.take(), std::mem::take(&mut s.clear))
    };
    if clear && setup.is_none() {
        gfx.destroy();
    }
    if let Some((config, fds)) = setup {
        let back = inner.lock().queue.new_config();
        inner.lock().releases.extend(back);
        if gfx.import(config, &fds) {
            source.width.store(config.width, Ordering::Relaxed);
            source.height.store(config.height, Ordering::Relaxed);
        } else {
            obs::log(LOG_WARNING, "could not map the shared buffers");
        }
    }
    let Some(config) = gfx.config else {
        inner.flush_releases();
        return;
    };
    let step = {
        let mut s = inner.lock();
        let step = s.queue.render(config.generation, config.slots);
        if let Some(slot) = step.upload {
            s.uploading = Some(SlotRef {
                generation: config.generation,
                slot,
            });
            s.release_after_upload = false;
        }
        s.releases.extend(step.release.iter().copied());
        step
    };
    inner.flush_releases();
    if let Some(slot) = step.upload {
        let tex = gfx.texture;
        if let Some(map) = gfx.maps.get(slot as usize) {
            if !tex.is_null() {
                // SAFETY: the map holds `size` bytes and the config was checked so
                // `offset + stride * height <= size`; `uploading` prevents `hide()`
                // from releasing this slot until `gs_texture_set_image` finishes.
                unsafe {
                    let src = map.ptr.cast::<u8>().add(config.offset as usize);
                    obs::gs_texture_set_image(tex, src, config.stride, false);
                }
            }
        }
        let deferred_release = {
            let mut s = inner.lock();
            let slot_ref = s.uploading.take();
            if std::mem::take(&mut s.release_after_upload) {
                if let Some(r) = slot_ref {
                    s.releases.push(r);
                }
                true
            } else {
                false
            }
        };
        if deferred_release {
            inner.flush_releases();
        }
    }
    if step.draw.is_none() || gfx.texture.is_null() {
        return;
    }
    let tex = gfx.texture;
    let flip = flip_flags(
        source.flip_h.load(Ordering::Relaxed),
        source.flip_v.load(Ordering::Relaxed),
    );
    // SAFETY: standard OBS drawing with the default effect, as the C source.
    unsafe {
        let effect = obs::obs_get_base_effect(obs::OBS_EFFECT_DEFAULT);
        let image = obs::gs_effect_get_param_by_name(effect, c"image".as_ptr());
        obs::gs_effect_set_texture(image, tex);
        while obs::gs_effect_loop(effect, c"Draw".as_ptr()) {
            obs::gs_draw_sprite(tex, flip, config.width, config.height);
        }
    }
}

/// Registers the source type.
pub fn register() {
    guard((), || {
        let info = obs::ObsSourceInfo {
            id: c"snailxr_vrchat_camera".as_ptr(),
            kind: obs::OBS_SOURCE_TYPE_INPUT,
            output_flags: obs::OBS_SOURCE_VIDEO
                | obs::OBS_SOURCE_CUSTOM_DRAW
                | obs::OBS_SOURCE_DO_NOT_DUPLICATE,
            get_name: Some(get_name),
            create: Some(create),
            destroy: Some(destroy),
            get_width: Some(get_width),
            get_height: Some(get_height),
            get_defaults: Some(get_defaults),
            get_properties: Some(get_properties),
            update: Some(update),
            activate: None,
            deactivate: None,
            show: Some(show),
            hide: Some(hide),
            video_tick: None,
            video_render: Some(video_render),
            unused: [std::ptr::null(); 20],
            icon_type: obs::OBS_ICON_TYPE_GAME_CAPTURE,
            _pad: 0,
        };
        // SAFETY: OBS copies `size` bytes of `info`; `id` is a static string.
        unsafe { obs::obs_register_source_s(&info, std::mem::size_of_val(&info)) };
        obs::log(LOG_INFO, "VRChat camera source loaded");
    });
}

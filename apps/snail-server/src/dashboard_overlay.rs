//! Host-side OpenVR dashboard overlay bridge (`dashboard.sock`) for integrating
//! third-party VR dashboard panels (starting with Standable VR UI) directly into
//! SnailXR's virtual monitor screen without touching `/dev/uinput`.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use snail_gpu::{DesktopCompose, ExportedDmaBufRgba, GpuDevice};
use snail_local_ipc::{
    DashboardClientMessage, DashboardIpcListener, DashboardIpcServerConn, DashboardOverlayInfo,
    DashboardServerMessage, OutputInfo, RegisterImageMsg, UploadRawImageMsg, DASHBOARD_BUTTON_LEFT,
    DASHBOARD_BUTTON_MIDDLE, DASHBOARD_BUTTON_RIGHT,
};
use snail_protocol::{HostKeyboardLayout, PointerButtonId};

use crate::desktop::{CaptureTargets, DesktopFrame, LayerRegisterOutcome};

/// Reserved virtual `Source::id` representing Standable's VR dashboard panel in `SourceList`.
/// Far above Linux DRM CRTC IDs so it never collides with real monitors.
pub const STANDABLE_SOURCE_ID: u32 = 0x5354_414E;
/// Display name sent in `SourceList` for Standable's VR dashboard panel.
pub const STANDABLE_SOURCE_NAME: &str = "Standable";
/// Default virtual canvas dimensions before Standable submits its first overlay frame.
pub const STANDABLE_DEFAULT_SIZE: (u32, u32) = (1280, 720);

/// Image ID namespace for imported dashboard DMA-BUFs (distinct from KMS `0x4000...` and SHM `0x4800...`).
const DASHBOARD_DMABUF_IMAGE_BASE: u64 = 0x5000_0000_0000_0000;
/// Image ID namespace for double-buffered dashboard RGBA8 upload slots.
const DASHBOARD_SHM_IMAGE_BASE: u64 = 0x5800_0000_0000_0000;
/// DRM FourCC matching `vk::Format::R8G8B8A8_UNORM` in `snail-gpu`.
const DRM_FORMAT_ABGR8888: u32 = u32::from_le_bytes(*b"AB24");

const MAX_OUTGOING_EVENTS: usize = 128;
const MAX_DRAIN_PER_POLL: usize = 32;
const MAX_DASHBOARD_CLIENTS: usize = 4;

/// Shared lock-free/short-lock hub connecting the network thread (pointer/scroll/keyboard),
/// `StandableBridge` (launch/quit lifecycle), and `frame_host` (`DashboardOverlayHost`).
#[derive(Debug)]
pub struct DashboardOverlayHub {
    outgoing: Mutex<VecDeque<DashboardServerMessage>>,
    last_uv: Mutex<(f32, f32)>,
    keyboard_layout: Mutex<HostKeyboardLayout>,
    pending_dead_accent: Mutex<Option<&'static str>>,
    shift_held: AtomicBool,
    altgr_held: AtomicBool,
    caps_lock: AtomicBool,
    connected: AtomicBool,
    standable_launch_requested: AtomicBool,
    extent: Mutex<Option<(u32, u32)>>,
}

impl Default for DashboardOverlayHub {
    fn default() -> Self {
        Self {
            outgoing: Mutex::new(VecDeque::new()),
            last_uv: Mutex::new((0.0, 0.0)),
            keyboard_layout: Mutex::new(HostKeyboardLayout::Us),
            pending_dead_accent: Mutex::new(None),
            shift_held: AtomicBool::new(false),
            altgr_held: AtomicBool::new(false),
            caps_lock: AtomicBool::new(false),
            connected: AtomicBool::new(false),
            standable_launch_requested: AtomicBool::new(false),
            extent: Mutex::new(None),
        }
    }
}

impl DashboardOverlayHub {
    pub fn new() -> Self {
        Self::default()
    }

    /// True while a dashboard overlay client (e.g. Standable) is connected on `dashboard.sock`.
    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Acquire)
    }

    fn set_connected(&self, connected: bool) {
        self.connected.store(connected, Ordering::Release);
    }

    /// Latest known panel resolution reported by the dashboard client, or `None`.
    pub fn overlay_extent(&self) -> Option<(u32, u32)> {
        *self.extent.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn set_overlay_extent(&self, extent: Option<(u32, u32)>) {
        *self.extent.lock().unwrap_or_else(|p| p.into_inner()) = extent;
    }

    /// Asks `StandableBridge` to launch Standable UI if it is not running yet.
    pub fn request_standable_launch(&self) {
        self.standable_launch_requested
            .store(true, Ordering::Release);
    }

    /// Consumes a pending Standable UI launch request.
    pub fn take_standable_launch_request(&self) -> bool {
        self.standable_launch_requested
            .swap(false, Ordering::AcqRel)
    }

    fn push_event(&self, msg: DashboardServerMessage) {
        let mut q = self.outgoing.lock().unwrap_or_else(|p| p.into_inner());
        if q.len() >= MAX_OUTGOING_EVENTS {
            // Drop stale pointer motion first so clicks and quit requests survive bursts.
            if let Some(pos) = q
                .iter()
                .position(|m| matches!(m, DashboardServerMessage::PointerMove { .. }))
            {
                q.remove(pos);
            } else {
                q.pop_front();
            }
        }
        q.push_back(msg);
    }

    fn drain_events(&self, out: &mut Vec<DashboardServerMessage>) {
        let mut q = self.outgoing.lock().unwrap_or_else(|p| p.into_inner());
        out.extend(q.drain(..));
    }

    pub fn push_pointer_motion(&self, u: f32, v: f32) {
        let u = u.clamp(0.0, 1.0);
        let v = v.clamp(0.0, 1.0);
        *self.last_uv.lock().unwrap_or_else(|p| p.into_inner()) = (u, v);
        self.push_event(DashboardServerMessage::PointerMove {
            overlay_id: 0,
            u,
            v,
        });
    }

    pub fn push_pointer_button(&self, button: PointerButtonId, pressed: bool) {
        let (u, v) = *self.last_uv.lock().unwrap_or_else(|p| p.into_inner());
        let code = match button {
            PointerButtonId::Left => DASHBOARD_BUTTON_LEFT,
            PointerButtonId::Right => DASHBOARD_BUTTON_RIGHT,
            PointerButtonId::Middle => DASHBOARD_BUTTON_MIDDLE,
        };
        self.push_event(DashboardServerMessage::PointerButton {
            overlay_id: 0,
            button: code,
            pressed,
            u,
            v,
        });
    }

    pub fn push_pointer_scroll(&self, dx: f32, dy: f32) {
        if !dx.is_finite() || !dy.is_finite() {
            return;
        }
        self.push_event(DashboardServerMessage::PointerScroll {
            overlay_id: 0,
            dx,
            dy,
        });
    }

    /// Updates the active Quest virtual keyboard layout (`Us`, `Es`, `Latam`)
    /// so dashboard UTF-8 character translation matches the headset keycaps.
    pub fn set_keyboard_layout(&self, layout: HostKeyboardLayout) {
        *self
            .keyboard_layout
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = layout;
        *self
            .pending_dead_accent
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = None;
    }

    /// Clears sticky modifier flags when a modifier key-up occurs outside Standable.
    pub fn release_modifier(&self, key_code: u16) {
        match key_code {
            42 | 54 => self.shift_held.store(false, Ordering::Release),
            100 => self.altgr_held.store(false, Ordering::Release),
            _ => {}
        }
    }

    fn push_utf8_input(&self, text: &str) {
        if text.is_empty() {
            return;
        }
        // OpenVR `VREvent_Keyboard_t::cNewInput[8]` carries at most 7 UTF-8 bytes + NUL.
        let mut buf = [0_u8; 8];
        let mut len = 0usize;
        for ch in text.chars() {
            let mut enc = [0_u8; 4];
            let s = ch.encode_utf8(&mut enc).as_bytes();
            if len + s.len() > 7 {
                self.push_event(DashboardServerMessage::KeyboardInput {
                    overlay_id: 0,
                    len: len as u8,
                    bytes: buf,
                });
                buf = [0_u8; 8];
                len = 0;
            }
            buf[len..len + s.len()].copy_from_slice(s);
            len += s.len();
        }
        if len > 0 {
            self.push_event(DashboardServerMessage::KeyboardInput {
                overlay_id: 0,
                len: len as u8,
                bytes: buf,
            });
        }
    }

    /// Translates a Linux evdev key event from SnailXR's virtual keyboard into an
    /// OpenVR `VREvent_KeyboardCharInput` packet for the focused dashboard overlay.
    pub fn push_key_event(&self, key_code: u16, pressed: bool) {
        // Track LeftShift (42), RightShift (54), RightAlt/AltGr (100), and CapsLock (58).
        match key_code {
            42 | 54 => {
                self.shift_held.store(pressed, Ordering::Release);
                return;
            }
            100 => {
                self.altgr_held.store(pressed, Ordering::Release);
                return;
            }
            58 => {
                if pressed {
                    self.caps_lock.fetch_xor(true, Ordering::AcqRel);
                }
                return;
            }
            _ => {}
        }
        if !pressed {
            return;
        }
        match key_code {
            14 => {
                // KEY_BACKSPACE: cancel pending dead accent first, otherwise send 0x08.
                if self
                    .pending_dead_accent
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .take()
                    .is_some()
                {
                    return;
                }
                self.push_utf8_input("\x08");
                return;
            }
            28 => {
                // KEY_ENTER: emit only `\r` via `VREvent_KeyboardCharInput` (Standable also maps
                // `VREvent_KeyboardDone` to Enter, so sending both would press Enter twice).
                *self
                    .pending_dead_accent
                    .lock()
                    .unwrap_or_else(|p| p.into_inner()) = None;
                self.push_utf8_input("\r");
                return;
            }
            15 => {
                *self
                    .pending_dead_accent
                    .lock()
                    .unwrap_or_else(|p| p.into_inner()) = None;
                self.push_utf8_input("\t");
                return;
            }
            57 => {
                if let Some(accent) = self
                    .pending_dead_accent
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .take()
                {
                    self.push_utf8_input(accent);
                } else {
                    self.push_utf8_input(" ");
                }
                return;
            }
            _ => {}
        }

        let layout = *self
            .keyboard_layout
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let shift = self.shift_held.load(Ordering::Acquire);
        let altgr = layout != HostKeyboardLayout::Us && self.altgr_held.load(Ordering::Acquire);
        let letters_upper = shift ^ self.caps_lock.load(Ordering::Acquire);

        let Some(ch_str) = evdev_to_utf8(layout, key_code, shift, letters_upper, altgr) else {
            return;
        };

        let mut dead = self
            .pending_dead_accent
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if is_dead_key(layout, key_code, altgr) && dead.is_none() {
            *dead = Some(ch_str);
            return;
        }
        let pending = dead.take();
        drop(dead);

        match pending {
            None => self.push_utf8_input(ch_str),
            Some(accent) => {
                if let Some(composed) = compose_dead_accent(accent, ch_str) {
                    self.push_utf8_input(composed);
                } else {
                    self.push_utf8_input(accent);
                    self.push_utf8_input(ch_str);
                }
            }
        }
    }

    /// Sends `VREvent_Quit` to connected dashboard clients so Standable exits cleanly.
    pub fn request_quit(&self) {
        self.push_event(DashboardServerMessage::RequestQuit);
    }
}

/// Mirrors Quest's XKB `es` / `latam` symbol tables (`[plain, Shift, AltGr]`).
fn spanish_symbols(layout: HostKeyboardLayout, code: u16) -> Option<[&'static str; 3]> {
    let latam = match layout {
        HostKeyboardLayout::Us => return None,
        HostKeyboardLayout::Es => false,
        HostKeyboardLayout::Latam => true,
    };
    let pick = |es: [&'static str; 3], la: [&'static str; 3]| if latam { la } else { es };
    Some(match code {
        41 => pick(["º", "ª", "\\"], ["|", "°", "¬"]), // KEY_GRAVE
        2 => ["1", "!", "|"],
        3 => ["2", "\"", "@"],
        4 => pick(["3", "·", "#"], ["3", "#", "·"]),
        5 => ["4", "$", "~"],
        6 => ["5", "%", "½"],
        7 => ["6", "&", "¬"],
        8 => ["7", "/", "{"],
        9 => ["8", "(", "["],
        10 => ["9", ")", "]"],
        11 => ["0", "=", "}"],
        12 => ["'", "?", "\\"],                        // KEY_MINUS
        13 => pick(["¡", "¿", ""], ["¿", "¡", ""]),    // KEY_EQUAL
        16 => ["q", "Q", "@"],                         // KEY_Q
        18 => ["e", "E", "€"],                         // KEY_E
        26 => pick(["`", "^", "["], ["´", "¨", "¨"]),  // KEY_LEFTBRACE
        27 => pick(["+", "*", "]"], ["+", "*", "~"]),  // KEY_RIGHTBRACE
        39 => ["ñ", "Ñ", "~"],                         // KEY_SEMICOLON
        40 => pick(["´", "¨", "{"], ["{", "[", "^"]),  // KEY_APOSTROPHE
        43 => pick(["ç", "Ç", "}"], ["}", "]", "`"]),  // KEY_BACKSLASH
        86 => pick(["<", ">", "|"], ["<", ">", "\\"]), // KEY_102ND
        51 => [",", ";", ""],                          // KEY_COMMA
        52 => [".", ":", ""],                          // KEY_DOT
        53 => ["-", "_", ""],                          // KEY_SLASH
        _ => return None,
    })
}

fn is_dead_key(layout: HostKeyboardLayout, code: u16, altgr: bool) -> bool {
    match layout {
        HostKeyboardLayout::Us => false,
        HostKeyboardLayout::Es => !altgr && matches!(code, 26 | 40),
        HostKeyboardLayout::Latam => code == 26 || (altgr && matches!(code, 40 | 43)),
    }
}

fn compose_dead_accent(accent: &str, letter: &str) -> Option<&'static str> {
    const LETTERS: &str = "aeiouAEIOU";
    let accented: [&'static str; 10] = match accent {
        "´" => ["á", "é", "í", "ó", "ú", "Á", "É", "Í", "Ó", "Ú"],
        "¨" => ["ä", "ë", "ï", "ö", "ü", "Ä", "Ë", "Ï", "Ö", "Ü"],
        "`" => ["à", "è", "ì", "ò", "ù", "À", "È", "Ì", "Ò", "Ù"],
        "^" => ["â", "ê", "î", "ô", "û", "Â", "Ê", "Î", "Ô", "Û"],
        _ => return None,
    };
    let mut chars = letter.chars();
    let (first, None) = (chars.next()?, chars.next()) else {
        return None;
    };
    LETTERS.find(first).map(|index| accented[index])
}

fn evdev_to_utf8(
    layout: HostKeyboardLayout,
    code: u16,
    shift: bool,
    letters_upper: bool,
    altgr: bool,
) -> Option<&'static str> {
    if let Some([plain, shifted, third]) = spanish_symbols(layout, code) {
        if altgr && !third.is_empty() {
            return Some(third);
        }
        let upper = if matches!(code, 16 | 18 | 39) || (code == 43 && plain == "ç") {
            letters_upper
        } else {
            shift
        };
        return Some(if upper { shifted } else { plain });
    }

    let letter = match code {
        16 => ("q", "Q"),
        17 => ("w", "W"),
        18 => ("e", "E"),
        19 => ("r", "R"),
        20 => ("t", "T"),
        21 => ("y", "Y"),
        22 => ("u", "U"),
        23 => ("i", "I"),
        24 => ("o", "O"),
        25 => ("p", "P"),
        30 => ("a", "A"),
        31 => ("s", "S"),
        32 => ("d", "D"),
        33 => ("f", "F"),
        34 => ("g", "G"),
        35 => ("h", "H"),
        36 => ("j", "J"),
        37 => ("k", "K"),
        38 => ("l", "L"),
        44 => ("z", "Z"),
        45 => ("x", "X"),
        46 => ("c", "C"),
        47 => ("v", "V"),
        48 => ("b", "B"),
        49 => ("n", "N"),
        50 => ("m", "M"),
        _ => {
            let sym = match code {
                2 => ("1", "!"),
                3 => ("2", "@"),
                4 => ("3", "#"),
                5 => ("4", "$"),
                6 => ("5", "%"),
                7 => ("6", "^"),
                8 => ("7", "&"),
                9 => ("8", "*"),
                10 => ("9", "("),
                11 => ("0", ")"),
                12 => ("-", "_"),
                13 => ("=", "+"),
                26 => ("[", "{"),
                27 => ("]", "}"),
                39 => (";", ":"),
                40 => ("'", "\""),
                41 => ("`", "~"),
                43 => ("\\", "|"),
                51 => (",", "<"),
                52 => (".", ">"),
                53 => ("/", "?"),
                86 => ("<", ">"),
                _ => return None,
            };
            return Some(if shift { sym.1 } else { sym.0 });
        }
    };
    Some(if letters_upper { letter.1 } else { letter.0 })
}

struct CachedDmabuf {
    msg: RegisterImageMsg,
    fd: OwnedFd,
}

struct DashboardShmPool {
    width: u32,
    height: u32,
    slots: [ExportedDmaBufRgba; 2],
    next_slot: usize,
    registered: bool,
}

impl DashboardShmPool {
    fn create(gpu: &GpuDevice, width: u32, height: u32) -> Result<Self, String> {
        let s0 = ExportedDmaBufRgba::create_host_upload_for_drm_format(
            gpu,
            width,
            height,
            DRM_FORMAT_ABGR8888,
        )
        .map_err(|e| format!("dashboard SHM slot 0: {e}"))?;
        let s1 = ExportedDmaBufRgba::create_host_upload_for_drm_format(
            gpu,
            width,
            height,
            DRM_FORMAT_ABGR8888,
        )
        .map_err(|e| format!("dashboard SHM slot 1: {e}"))?;
        Ok(Self {
            width,
            height,
            slots: [s0, s1],
            next_slot: 0,
            registered: false,
        })
    }

    fn matches(&self, width: u32, height: u32) -> bool {
        self.width == width && self.height == height
    }

    fn slot_image_id(slot: usize) -> u64 {
        DASHBOARD_SHM_IMAGE_BASE + slot as u64
    }

    fn ensure_registered(
        &mut self,
        session: &mut CaptureTargets<'_>,
    ) -> Result<Option<String>, String> {
        if self.registered {
            return Ok(None);
        }
        let mut layer_err = None;
        for (idx, slot) in self.slots.iter().enumerate() {
            let (msg, fd) = slot
                .export_dmabuf(Self::slot_image_id(idx))
                .map_err(|e| format!("dashboard SHM export {idx}: {e}"))?;
            if let LayerRegisterOutcome::LayerFailed(err) = session.register(&msg, fd)? {
                layer_err = Some(err);
            }
        }
        self.registered = true;
        Ok(layer_err)
    }

    fn unregister_all(&mut self, session: &mut CaptureTargets<'_>) {
        if self.registered {
            session.unregister_batch(&[Self::slot_image_id(0), Self::slot_image_id(1)]);
            self.registered = false;
        }
    }

    fn upload_rgba(&mut self, pixels: &[u8]) -> Result<u64, String> {
        let idx = self.next_slot;
        self.next_slot = (self.next_slot + 1) % self.slots.len();
        let stride = (self.width as usize) * 4;
        self.slots[idx]
            .write_strided_pixels(pixels, stride)
            .map_err(|e| format!("dashboard SHM write: {e}"))?;
        Ok(Self::slot_image_id(idx))
    }
}

struct ConnectedDashboard {
    conn: DashboardIpcServerConn,
    overlays: HashMap<u64, DashboardOverlayInfo>,
    dmabufs: HashMap<u64, CachedDmabuf>,
    last_raw_image_id: Option<u64>,
    last_visibility_sent: Option<bool>,
}

impl ConnectedDashboard {
    fn is_standable(&self) -> bool {
        self.overlays.values().any(|ov| {
            ov.key.to_ascii_lowercase().contains("standable")
                || ov.name.to_ascii_lowercase().contains("standable")
        })
    }

    fn primary_overlay_id(&self) -> Option<u64> {
        self.overlays
            .values()
            .find(|ov| {
                ov.key.to_ascii_lowercase().contains("standable")
                    || ov.name.to_ascii_lowercase().contains("standable")
            })
            .or_else(|| self.overlays.values().next())
            .map(|ov| ov.overlay_id)
    }

    fn primary_extent(&self) -> Option<(u32, u32)> {
        let id = self.primary_overlay_id()?;
        let ov = self.overlays.get(&id)?;
        (ov.width > 0 && ov.height > 0).then_some((ov.width, ov.height))
    }
}

/// Frame-host resident dashboard IPC receiver and frame producer.
pub struct DashboardOverlayHost {
    listener: Option<DashboardIpcListener>,
    socket_path: PathBuf,
    hub: Arc<DashboardOverlayHub>,
    clients: Vec<ConnectedDashboard>,
    shm_pool: Option<DashboardShmPool>,
    latest_frame: Option<DesktopFrame>,
    has_live_frame: bool,
    placeholder_uploaded: bool,
    layer_import_failed: Option<String>,
    next_bind_retry: Instant,
    event_scratch: Vec<DashboardServerMessage>,
    raw_scratch: Vec<u8>,
}

impl DashboardOverlayHost {
    pub fn new(socket_path: PathBuf, hub: Arc<DashboardOverlayHub>) -> Self {
        let listener = match DashboardIpcListener::bind(&socket_path) {
            Ok(l) => {
                eprintln!(
                    "snail-server: dashboard overlay IPC listening on {}",
                    socket_path.display()
                );
                Some(l)
            }
            Err(err) => {
                eprintln!(
                    "snail-server: dashboard overlay IPC unavailable ({}): {err}",
                    socket_path.display()
                );
                None
            }
        };
        Self {
            listener,
            socket_path,
            hub,
            clients: Vec::new(),
            shm_pool: None,
            latest_frame: None,
            has_live_frame: false,
            placeholder_uploaded: false,
            layer_import_failed: None,
            next_bind_retry: Instant::now() + Duration::from_secs(3),
            event_scratch: Vec::with_capacity(32),
            raw_scratch: Vec::new(),
        }
    }

    pub fn take_layer_import_failed(&mut self) -> Option<String> {
        self.layer_import_failed.take()
    }

    pub fn take_frame(&mut self) -> Option<DesktopFrame> {
        self.latest_frame.take()
    }

    pub fn output_info(&self) -> OutputInfo {
        let (width, height) = self.current_extent();
        OutputInfo {
            crtc_id: STANDABLE_SOURCE_ID,
            width,
            height,
            refresh_millihz: 60_000,
            active: true,
            name: STANDABLE_SOURCE_NAME.to_owned(),
        }
    }

    pub fn current_extent(&self) -> (u32, u32) {
        self.active_client_index()
            .and_then(|idx| self.clients[idx].primary_extent())
            .unwrap_or(STANDABLE_DEFAULT_SIZE)
    }

    fn active_client_index(&self) -> Option<usize> {
        self.clients
            .iter()
            .position(ConnectedDashboard::is_standable)
            .or_else(|| {
                self.clients
                    .iter()
                    .position(|c| !c.overlays.is_empty())
                    .or_else(|| (!self.clients.is_empty()).then_some(0))
            })
    }

    /// Re-registers imported DMA-BUFs and resets SHM pool registration after a
    /// new encoder joins `CaptureTargets` (e.g. when `LayerEncoder` opens).
    pub fn restart(&mut self, session: &mut CaptureTargets<'_>) {
        if let Some(pool) = self.shm_pool.as_mut() {
            pool.unregister_all(session);
        }
        self.placeholder_uploaded = false;
        let Some(idx) = self.active_client_index() else {
            return;
        };
        let to_reg: Vec<(RegisterImageMsg, OwnedFd)> = self.clients[idx]
            .dmabufs
            .values()
            .filter_map(|c| c.fd.try_clone().ok().map(|fd| (c.msg, fd)))
            .collect();
        for (mut msg, fd) in to_reg {
            msg.image_id |= DASHBOARD_DMABUF_IMAGE_BASE;
            if let Ok(LayerRegisterOutcome::LayerFailed(err)) = session.register(&msg, fd) {
                self.layer_import_failed = Some(err);
            }
        }
    }

    /// Polls `dashboard.sock`, synchronizes Standable visibility, imports frames,
    /// and forwards queued pointer/scroll/keyboard/quit events.
    pub fn poll(
        &mut self,
        gpu: &GpuDevice,
        session: &mut CaptureTargets<'_>,
        showing_standable: bool,
    ) {
        if self.listener.is_none() && Instant::now() >= self.next_bind_retry {
            self.next_bind_retry = Instant::now() + Duration::from_secs(3);
            if let Ok(l) = DashboardIpcListener::bind(&self.socket_path) {
                self.listener = Some(l);
            }
        }

        // Accept new dashboard connections.
        if let Some(listener) = self.listener.as_ref() {
            for _ in 0..4 {
                match listener.accept() {
                    Ok(conn) => {
                        if self.clients.len() >= MAX_DASHBOARD_CLIENTS {
                            self.clients.remove(0);
                        }
                        self.clients.push(ConnectedDashboard {
                            conn,
                            overlays: HashMap::new(),
                            dmabufs: HashMap::new(),
                            last_raw_image_id: None,
                            last_visibility_sent: None,
                        });
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => break,
                }
            }
        }

        // Drain incoming messages from every connected client.
        let mut dropped_indices = Vec::new();
        for idx in 0..self.clients.len() {
            for _ in 0..MAX_DRAIN_PER_POLL {
                let recv = self.clients[idx].conn.recv_message(true);
                match recv {
                    Ok(Some(msg)) => {
                        self.handle_client_message(idx, gpu, session, showing_standable, msg);
                    }
                    Ok(None) => {
                        dropped_indices.push(idx);
                        break;
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        dropped_indices.push(idx);
                        break;
                    }
                }
            }
        }
        for idx in dropped_indices.into_iter().rev() {
            let removed = self.clients.remove(idx);
            let ids: Vec<u64> = removed
                .dmabufs
                .keys()
                .map(|id| DASHBOARD_DMABUF_IMAGE_BASE | *id)
                .collect();
            if !ids.is_empty() {
                session.unregister_batch(&ids);
            }
            if self.clients.is_empty() {
                self.has_live_frame = false;
                self.placeholder_uploaded = false;
            }
        }

        let active_idx = self.active_client_index();
        self.hub.set_connected(active_idx.is_some());
        self.hub
            .set_overlay_extent(active_idx.and_then(|i| self.clients[i].primary_extent()));

        // Push visibility changes to the active dashboard client (and hide others).
        for (idx, client) in self.clients.iter_mut().enumerate() {
            let want_vis = showing_standable && Some(idx) == active_idx;
            if client.last_visibility_sent != Some(want_vis) {
                if let Some(overlay_id) = client.primary_overlay_id() {
                    if client
                        .conn
                        .send_message(
                            DashboardServerMessage::SetVisibility {
                                overlay_id,
                                visible: want_vis,
                                active: want_vis,
                            },
                            true,
                        )
                        .is_ok()
                    {
                        client.last_visibility_sent = Some(want_vis);
                    }
                }
            }
        }

        // Drain queued pointer / scroll / keyboard / quit events from the hub.
        self.event_scratch.clear();
        self.hub.drain_events(&mut self.event_scratch);
        if !self.event_scratch.is_empty() {
            for &ev in &self.event_scratch {
                match ev {
                    DashboardServerMessage::RequestQuit => {
                        for client in &self.clients {
                            let _ = client.conn.send_message(ev, true);
                        }
                    }
                    other => {
                        if let Some(idx) = active_idx {
                            let overlay_id = self.clients[idx].primary_overlay_id().unwrap_or(0);
                            let targeted = with_overlay_id(other, overlay_id);
                            let _ = self.clients[idx].conn.send_message(targeted, true);
                        }
                    }
                }
            }
        }

        // While Standable is selected on Quest but has not delivered its first frame yet,
        // paint a clean dark-glass loading card once so the virtual monitor transitions smoothly.
        if showing_standable && !self.has_live_frame && !self.placeholder_uploaded {
            self.upload_loading_placeholder(gpu, session);
        }
        if !showing_standable {
            self.placeholder_uploaded = false;
            self.latest_frame = None;
        }
    }

    fn handle_client_message(
        &mut self,
        idx: usize,
        gpu: &GpuDevice,
        session: &mut CaptureTargets<'_>,
        showing_standable: bool,
        msg: DashboardClientMessage,
    ) {
        match msg {
            DashboardClientMessage::RegisterDashboard(info) => {
                let id = info.overlay_id;
                eprintln!(
                    "snail-server: dashboard overlay registered key={:?} name={:?} {}x{}",
                    info.key, info.name, info.width, info.height
                );
                self.clients[idx].overlays.insert(id, info);
                // Force a visibility sync right after registration.
                self.clients[idx].last_visibility_sent = None;
            }
            DashboardClientMessage::RegisterImage { msg, dmabuf_fd } => {
                let local_id = msg.image_id;
                let server_id = DASHBOARD_DMABUF_IMAGE_BASE | local_id;
                let mut reg_msg = msg;
                reg_msg.image_id = server_id;
                if let Ok(cached_fd) = dmabuf_fd.try_clone() {
                    self.clients[idx]
                        .dmabufs
                        .insert(local_id, CachedDmabuf { msg, fd: cached_fd });
                }
                if let Ok(LayerRegisterOutcome::LayerFailed(err)) =
                    session.register(&reg_msg, dmabuf_fd)
                {
                    self.layer_import_failed = Some(err);
                }
            }
            DashboardClientMessage::UnregisterImage(unreg) => {
                self.clients[idx].dmabufs.remove(&unreg.image_id);
                session.unregister(DASHBOARD_DMABUF_IMAGE_BASE | unreg.image_id);
            }
            DashboardClientMessage::UploadRawImage { msg, rgba_fd } => {
                if let Some(uploaded_id) = self.upload_raw_memfd(gpu, session, msg, rgba_fd) {
                    self.clients[idx].last_raw_image_id = Some(uploaded_id);
                }
            }
            DashboardClientMessage::SubmitFrame {
                msg,
                acquire_sync_fd: _,
            } => {
                if let Some(ov) = self.clients[idx].overlays.get_mut(&msg.overlay_id) {
                    ov.width = msg.width;
                    ov.height = msg.height;
                }
                let is_active_client = self.active_client_index() == Some(idx);
                if !is_active_client || !showing_standable {
                    return;
                }
                let server_image_id = if self.clients[idx].dmabufs.contains_key(&msg.image_id) {
                    Some(DASHBOARD_DMABUF_IMAGE_BASE | msg.image_id)
                } else {
                    self.clients[idx].last_raw_image_id
                };
                let Some(image_id) = server_image_id else {
                    return;
                };
                self.has_live_frame = true;
                self.placeholder_uploaded = false;
                self.latest_frame = Some(DesktopFrame {
                    compose: DesktopCompose {
                        image_id,
                        source_uv: sanitize_uv(msg.uv_bounds),
                        cursor: None,
                    },
                });
            }
            DashboardClientMessage::UnregisterDashboard { overlay_id } => {
                self.clients[idx].overlays.remove(&overlay_id);
                if self.clients[idx].overlays.is_empty() {
                    self.has_live_frame = false;
                }
            }
        }
    }

    fn upload_raw_memfd(
        &mut self,
        gpu: &GpuDevice,
        session: &mut CaptureTargets<'_>,
        msg: UploadRawImageMsg,
        rgba_fd: OwnedFd,
    ) -> Option<u64> {
        let len = usize::try_from(msg.mem_size).ok()?;
        let mut file = File::from(rgba_fd);
        file.seek(SeekFrom::Start(0)).ok()?;
        self.raw_scratch.resize(len, 0);
        file.read_exact(&mut self.raw_scratch).ok()?;

        self.ensure_shm_pool(gpu, session, msg.width, msg.height)?;
        let pool = self.shm_pool.as_mut()?;
        pool.upload_rgba(&self.raw_scratch).ok()
    }

    fn ensure_shm_pool(
        &mut self,
        gpu: &GpuDevice,
        session: &mut CaptureTargets<'_>,
        width: u32,
        height: u32,
    ) -> Option<()> {
        let recreate = self
            .shm_pool
            .as_ref()
            .is_none_or(|p| !p.matches(width, height));
        if recreate {
            if let Some(mut old) = self.shm_pool.take() {
                old.unregister_all(session);
            }
            match DashboardShmPool::create(gpu, width, height) {
                Ok(pool) => self.shm_pool = Some(pool),
                Err(err) => {
                    eprintln!("snail-server: dashboard SHM pool creation failed: {err}");
                    return None;
                }
            }
        }
        let pool = self.shm_pool.as_mut()?;
        match pool.ensure_registered(session) {
            Ok(Some(layer_err)) => self.layer_import_failed = Some(layer_err),
            Ok(None) => {}
            Err(err) => {
                eprintln!("snail-server: dashboard SHM registration failed: {err}");
                return None;
            }
        }
        Some(())
    }

    fn upload_loading_placeholder(&mut self, gpu: &GpuDevice, session: &mut CaptureTargets<'_>) {
        let (w, h) = self.current_extent();
        if self.ensure_shm_pool(gpu, session, w, h).is_none() {
            return;
        }
        let pixels = build_standable_placeholder_rgba(w, h);
        if let Some(pool) = self.shm_pool.as_mut() {
            if let Ok(image_id) = pool.upload_rgba(&pixels) {
                self.placeholder_uploaded = true;
                self.latest_frame = Some(DesktopFrame {
                    compose: DesktopCompose {
                        image_id,
                        source_uv: [0.0, 0.0, 1.0, 1.0],
                        cursor: None,
                    },
                });
            }
        }
    }
}

fn with_overlay_id(msg: DashboardServerMessage, overlay_id: u64) -> DashboardServerMessage {
    match msg {
        DashboardServerMessage::PointerMove { u, v, .. } => {
            DashboardServerMessage::PointerMove { overlay_id, u, v }
        }
        DashboardServerMessage::PointerButton {
            button,
            pressed,
            u,
            v,
            ..
        } => DashboardServerMessage::PointerButton {
            overlay_id,
            button,
            pressed,
            u,
            v,
        },
        DashboardServerMessage::PointerScroll { dx, dy, .. } => {
            DashboardServerMessage::PointerScroll { overlay_id, dx, dy }
        }
        DashboardServerMessage::KeyboardInput { len, bytes, .. } => {
            DashboardServerMessage::KeyboardInput {
                overlay_id,
                len,
                bytes,
            }
        }
        DashboardServerMessage::KeyboardDone { .. } => {
            DashboardServerMessage::KeyboardDone { overlay_id }
        }
        other => other,
    }
}

fn sanitize_uv(uv: [f32; 4]) -> [f32; 4] {
    if uv.iter().all(|v| v.is_finite())
        && (uv[2] - uv[0]).abs() > 1e-4
        && (uv[3] - uv[1]).abs() > 1e-4
    {
        uv
    } else {
        [0.0, 0.0, 1.0, 1.0]
    }
}

/// Renders a sleek dark-glass placeholder card with Standable's centered blue/green/white
/// emblem while Standable's UI is launching and preparing its first frame.
fn build_standable_placeholder_rgba(width: u32, height: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let mut out = vec![0_u8; w * h * 4];
    let cx = w as f32 * 0.5;
    let cy = h as f32 * 0.5;
    let logo_sz = (w.min(h) as f32 * 0.24).clamp(96.0, 220.0);

    for y in 0..h {
        let ny = (y as f32 - cy) / (h as f32 * 0.5);
        for x in 0..w {
            let nx = (x as f32 - cx) / (w as f32 * 0.5);
            let r2 = (nx * nx + ny * ny).min(1.5);
            // Subtle dark radial vignette matching visionOS dark glass.
            let lift = (1.0 - r2 * 0.45).clamp(0.0, 1.0);
            let mut r = 15.0 + lift * 12.0;
            let mut g = 17.0 + lift * 14.0;
            let mut b = 22.0 + lift * 18.0;

            let lx = (x as f32 - (cx - logo_sz * 0.5)) / logo_sz;
            let ly = (y as f32 - (cy - logo_sz * 0.5)) / logo_sz;
            if (-0.1..=1.1).contains(&lx) && (-0.1..=1.1).contains(&ly) {
                let [lr, lg, lb, la] = sample_standable_logo(lx, ly);
                if la > 0.001 {
                    let inv = 1.0 - la;
                    r = r * inv + lr * la;
                    g = g * inv + lg * la;
                    b = b * inv + lb * la;
                }
            }
            let off = (y * w + x) * 4;
            out[off] = r.round().clamp(0.0, 255.0) as u8;
            out[off + 1] = g.round().clamp(0.0, 255.0) as u8;
            out[off + 2] = b.round().clamp(0.0, 255.0) as u8;
            out[off + 3] = 255;
        }
    }
    out
}

fn seg_dist(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let vx = bx - ax;
    let vy = by - ay;
    let wx = px - ax;
    let wy = py - ay;
    let c1 = vx * wx + vy * wy;
    let c2 = vx * vx + vy * vy;
    let t = if c2 > 1e-6 {
        (c1 / c2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (px - (ax + vx * t)).hypot(py - (ay + vy * t))
}

fn standable_sdf(x: f32, y: f32) -> f32 {
    let head = (x - 0.74).hypot(y - 0.24) - 0.145;
    let arm_l = seg_dist(x, y, 0.34, 0.21, 0.56, 0.43) - 0.095;
    let leg_l = seg_dist(x, y, 0.54, 0.46, 0.21, 0.79) - 0.095;
    let leg_r = seg_dist(x, y, 0.56, 0.44, 0.80, 0.68) - 0.095;
    let stem = (x - 0.525).abs().max((y - 0.76).abs() - 0.15) - 0.09;
    let body = arm_l.min(leg_l).min(leg_r).min(stem);
    head.min(body)
}

fn sample_standable_logo(x: f32, y: f32) -> [f32; 4] {
    let d_blue = standable_sdf(x + 0.025, y + 0.015) - 0.028;
    let d_green = standable_sdf(x - 0.025, y - 0.025) - 0.028;
    let d_fill = standable_sdf(x, y);
    let aa = 0.014;
    let cov = |d: f32| ((aa - d) / (2.0 * aa)).clamp(0.0, 1.0);

    let mut col = [0.0_f32; 4];
    for (c, a) in [
        ([34.0, 166.0, 22.0], cov(d_green)),
        ([24.0, 128.0, 214.0], cov(d_blue)),
        ([236.0, 238.0, 242.0], cov(d_fill)),
    ] {
        if a > 0.0 {
            let out_a = a + col[3] * (1.0 - a);
            if out_a > 1e-5 {
                for ch in 0..3 {
                    col[ch] = (c[ch] * a + col[ch] * col[3] * (1.0 - a)) / out_a;
                }
                col[3] = out_a;
            }
        }
    }
    col
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hub_queues_pointer_scroll_keyboard_and_quit_events() {
        let hub = DashboardOverlayHub::new();
        hub.push_pointer_motion(0.25, 0.75);
        hub.push_pointer_button(PointerButtonId::Left, true);
        hub.push_pointer_scroll(0.0, -1.0);
        hub.push_key_event(42, true); // LeftShift
        hub.push_key_event(30, true); // 'A'
        hub.push_key_event(42, false);
        hub.push_key_event(28, true); // Enter
        hub.request_quit();

        let mut drained = Vec::new();
        hub.drain_events(&mut drained);
        assert_eq!(drained.len(), 6);
        assert!(matches!(
            drained[0],
            DashboardServerMessage::PointerMove { u, v, .. } if (u - 0.25).abs() < 1e-5 && (v - 0.75).abs() < 1e-5
        ));
        assert!(matches!(
            drained[1],
            DashboardServerMessage::PointerButton {
                button: DASHBOARD_BUTTON_LEFT,
                pressed: true,
                ..
            }
        ));
        assert!(matches!(
            drained[2],
            DashboardServerMessage::PointerScroll { dy, .. } if (dy + 1.0).abs() < 1e-5
        ));
        assert!(matches!(
            drained[3],
            DashboardServerMessage::KeyboardInput { len: 1, bytes, .. } if bytes[0] == b'A'
        ));
        assert!(matches!(
            drained[4],
            DashboardServerMessage::KeyboardInput { len: 1, bytes, .. } if bytes[0] == b'\r'
        ));
        assert!(matches!(drained[5], DashboardServerMessage::RequestQuit));
    }

    #[test]
    fn hub_translates_spanish_latam_dead_keys_capslock_and_altgr() {
        let hub = DashboardOverlayHub::new();
        hub.set_keyboard_layout(HostKeyboardLayout::Es);
        hub.push_key_event(39, true); // ñ
        hub.push_key_event(40, true); // ´ dead key (Es)
        hub.push_key_event(30, true); // a -> á
        hub.push_key_event(58, true); // CapsLock ON
        hub.push_key_event(39, true); // Ñ
        hub.push_key_event(58, true); // CapsLock OFF
        hub.push_key_event(100, true); // AltGr down
        hub.push_key_event(18, true); // €
        hub.push_key_event(100, false); // AltGr up
        hub.push_key_event(40, true); // ´ dead key
        hub.push_key_event(14, true); // Backspace cancels dead key
        hub.push_key_event(14, true); // Backspace emits 0x08

        let mut drained = Vec::new();
        hub.drain_events(&mut drained);
        let texts: Vec<String> = drained
            .into_iter()
            .filter_map(|m| match m {
                DashboardServerMessage::KeyboardInput { len, bytes, .. } => {
                    Some(String::from_utf8(bytes[..usize::from(len)].to_vec()).unwrap())
                }
                _ => None,
            })
            .collect();
        assert_eq!(texts, vec!["ñ", "á", "Ñ", "€", "\x08"]);

        hub.set_keyboard_layout(HostKeyboardLayout::Latam);
        hub.push_key_event(13, true); // ¿
        hub.push_key_event(100, true); // AltGr
        hub.push_key_event(16, true); // @
        hub.push_key_event(100, false);
        hub.push_key_event(26, true); // ´ dead key (Latam)
        hub.push_key_event(18, true); // e -> é
        let mut drained_la = Vec::new();
        hub.drain_events(&mut drained_la);
        let texts_la: Vec<String> = drained_la
            .into_iter()
            .filter_map(|m| match m {
                DashboardServerMessage::KeyboardInput { len, bytes, .. } => {
                    Some(String::from_utf8(bytes[..usize::from(len)].to_vec()).unwrap())
                }
                _ => None,
            })
            .collect();
        assert_eq!(texts_la, vec!["¿", "@", "é"]);
    }

    #[test]
    fn placeholder_logo_renders_nonzero_colored_pixels_at_center() {
        let px = build_standable_placeholder_rgba(320, 180);
        assert_eq!(px.len(), 320 * 180 * 4);
        let center_off = (90 * 320 + 160) * 4;
        assert_eq!(px[center_off + 3], 255);
        assert!(px[center_off] > 100, "expected bright center logo pixel");
    }
}

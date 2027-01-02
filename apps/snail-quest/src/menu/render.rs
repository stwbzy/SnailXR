//! Menu rendering thread.
//!
//! A full repaint of the 1280×800 panel takes a few milliseconds of CPU, too
//! much for the XR thread. This thread owns the `snail_ui::Panel`, runs the
//! screen for every pointer change the XR thread sends, and publishes a new
//! [`OverlayImage`] only when pixels changed. The XR thread never waits for
//! it: it reads the latest image with `try_lock` and uploads it when its
//! revision moved.
//!
//! It also paints the stick-hold progress ring, keeps the model in step with
//! the network worker, LAN discovery and the PC's settings, sends the user's
//! setting edits, switches PCs and saves menu preferences.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use snail_openxr_client::{DisplayRefresh, OverlayImage};
use snail_protocol::{SettingId, SettingValue};
use snail_ui::{
    Appearance, Canvas, Color, FontCategory, Fonts, FrameOutcome, Panel, Point, PointerInput, Theme,
};

use super::battery::BatterySource;
use super::clock::LocalTime;
use super::model::{
    rates, BodyCountdown, ConnectRequest, GamesModel, MenuModel, ScreenActions, StatsSample,
    StatsView, Tab,
};
use super::rocio::{self, AtlasLayout, Bubble};
use super::screen::{self, MenuStatus};
use crate::connection::{ConnectionPhase, ConnectionStatusHandle, ServerTargetHandle};
use crate::discovery::DiscoveryHandle;
use crate::network::VideoHandoff;
use crate::pairing::{PairingHandle, PairingPhase};
use crate::remote_settings::{RemoteSettingsHandle, UpdateRefused};
use crate::settings::{self, AutoConnect, MenuHold, Optics, QuestSettings, WatchSettings};
use crate::sleep::{SleepOrders, Sleeper};

pub(crate) const PANEL_WIDTH: u32 = 1280;
pub(crate) const PANEL_HEIGHT: u32 = 800;
pub(crate) const RING_SIZE: u32 = 128;
/// Distinct fills of the progress ring (bounds ring repaints per hold).
pub(crate) const RING_STEPS: u16 = 48;
/// Pointer inputs kept while the thread is busy; older ones are merged.
const MAX_QUEUED_POINTER_INPUTS: usize = 64;
/// How long a session over the USB cable may be gone before the headset goes
/// back to the same PC over Wi-Fi.
const CABLE_FALLBACK_AFTER: Duration = Duration::from_secs(5);
/// How often the menu thread re-checks the worker, discovery and the PC's
/// settings (four cheap atomic loads).
const STATUS_POLL: Duration = Duration::from_millis(250);
/// Time between the frames of a flow or a fade in the lens (HUD-9): the
/// headset shows the menu at 72-120 Hz.
const ANIMATION_STEP: Duration = Duration::from_millis(11);
/// How often the stats are sampled: Pulso's numbers and one sample of its
/// latency wave (2 Hz, plan HUD-5). Sampled while the menu is closed too,
/// so the wave is full when Pulso opens; only an open Stats page repaints.
const STATS_INTERVAL: Duration = Duration::from_millis(500);
/// How often the menu logs what its repaints cost, while it repaints.
const PAINT_LOG_INTERVAL: Duration = Duration::from_secs(10);

/// Something the user did in the menu that the XR thread acts on.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum MenuEvent {
    Close,
    HoldChanged(MenuHold),
    /// Switch the headset to this refresh rate.
    RefreshRate(f32),
    /// New desktop screen size or shape (UX-11).
    DesktopLayout(snail_openxr_client::DesktopLayout),
    /// How the headset composes the PC's picture changed (NQ-1a).
    Compositor(crate::settings::CompositorSettings),
    /// Put the desktop screen in front of the head again.
    DesktopRecenter,
    /// Open or close the in-VR virtual desktop overlay from the menu.
    ToggleVrDesktop,
    /// Show or hide the virtual keyboard anchored below the desktop screen.
    ToggleKeyboard,
    /// Another appearance was picked (BUB-8); the menu's own atlas brings it
    /// to the «Gota» layer, the watch face is repainted with it.
    Appearance(Appearance),
    /// The watch selectors of Settings changed (BUB-8).
    Watch(WatchSettings),
    /// «Reduce motion» of Settings changed (HUD-8).
    ReduceMotion(bool),
    /// Interface haptics (`menu_haptics`) toggled in Settings.
    Haptics(bool),
    /// The workspace dock (`workspace_dock`) toggled in Desktop (WS-3).
    WorkspaceDock(bool),
    /// The panel with the last VR games (`games_on_connect`) toggled.
    GamesOnConnect(bool),
    /// «Controller guide» was pressed in System.
    ControllerTour,
    /// Hover-to-switch (`workspace_dock_dwell`) toggled in Desktop.
    WorkspaceDockDwell(bool),
    /// Gamepad Mode («Modo mando») toggled in Desktop.
    GamepadMode(bool),
    /// Dwell typing switch and delay (ms) changed in the menu.
    KeyboardDwell(bool, u16),
    /// Backdrop glass blur (`false` = Sin blur, `true` = Con blur) changed.
    GlassBlur(bool),
    /// The VR brightness slider moved (brightness plan); sent on every step
    /// so the world dims while it is dragged.
    Brightness(crate::settings::Brightness),
    /// How much of the room shows over the game changed.
    Passthrough(crate::settings::PassthroughSettings),
    /// The UI language selector in Settings changed; propagates hot to XR surfaces.
    Language(snail_ui::Language),
    /// The controller in use answers a gesture on the «Arpa» menu.
    Touch(super::arpa::Touch),
    /// The row in use, for the stroke behind it.
    ArpaRow(Option<f32>),
    /// «Drag space» was switched in the menu.
    SpaceDrag(bool),
    /// «Zen mode» was switched in Headset settings.
    ZenMode(bool),
    /// The body source was picked by hand: not worth a notice.
    BodySource(u8),
    /// Brightness of sleep mode in percent; `None` gives the user's back.
    SleepBrightness(Option<u8>),
    /// The alarm started or stopped ringing: the menu shows it by itself.
    AlarmRinging(bool),
    /// Sleep mode phase (`Awake`, `FadingIn`, `Asleep`, `Ringing`, `Waking`).
    SleepPhase(snail_sleep::SleepPhase),
    /// Connected host PC display name (or IP fallback), `None` when disconnected.
    HostName(Option<String>),
}

/// The live state the menu shows and drives. `None` when the network worker
/// could not start.
#[derive(Clone)]
pub(crate) struct MenuLinks {
    pub connection: ConnectionStatusHandle,
    pub remote: RemoteSettingsHandle,
    pub target: ServerTargetHandle,
    pub discovery: Option<DiscoveryHandle>,
    pub video: Option<VideoHandoff>,
    pub desktop: Option<crate::desktop::DesktopHandle>,
    pub overlay_ex: Option<crate::overlay_ex::OverlayExHandle>,
    pub pairing: Option<PairingHandle>,
}

/// What the renderer needs to know at startup.
pub(crate) struct RendererSetup {
    pub settings: QuestSettings,
    /// Where to save preferences; `None` when the settings file was rejected
    /// (saving would overwrite the user's file with defaults).
    pub settings_dir: Option<PathBuf>,
    pub links: Option<MenuLinks>,
    /// Open the menu on the first focused frame (no PC to connect to yet).
    pub open_at_start: bool,
    /// Headset battery reader for the watch (BUB-7); `None` without
    /// Android. The XR side takes it before this thread starts.
    pub battery: Option<BatterySource>,
}

/// Saved in-VR desktop and virtual keyboard preferences.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct VrDesktopPrefs {
    pub opacity: u8,
    pub curved: bool,
    pub locked: bool,
    pub keyboard_layout: crate::settings::KeyboardLayout,
    pub keyboard_full: bool,
    pub dwell: bool,
    pub dwell_ms: u16,
}

#[derive(Default)]
struct Inbox {
    pointer: Vec<PointerInput>,
    visible: bool,
    ring_step: Option<u16>,
    keyboard_state: Option<super::keyboard::KeyboardVisualState>,
    keyboard_bubble_state: Option<super::keyboard::KeyboardBubbleVisualState>,
    toolbar_state: Option<super::desktop_toolbar::ToolbarState>,
    toolbar_atlas_state: Option<super::desktop_toolbar::ToolbarAtlasState>,
    toast_item: Option<crate::overlay_ex::VrNotificationItem>,
    brightness_override: Option<(crate::settings::Brightness, bool)>,
    passthrough_override: Option<(crate::settings::PassthroughSettings, bool)>,
    vr_desktop_prefs: Option<VrDesktopPrefs>,
    display_refresh: Option<DisplayRefresh>,
    /// «Rocío» layout on or off (plan B), from the XR thread.
    rocio: Option<bool>,
    /// The active drop whose screen the lens shows.
    bubble: Option<Bubble>,
    /// The «Space drag» switch of the Streamers bubble (MB-2), to persist.
    space_drag: Option<bool>,
    /// The controller guide taught the workspace dwell: keep it on.
    workspace_dock_dwell: Option<bool>,
    /// The controller guide came up: it is not offered again.
    tour_seen: bool,
    /// Zen mode took the screen: the PC may go almost still (`zen` plan).
    zen_rest: Option<bool>,
    /// The scene whose sky the zen layer shows (`None`: free the cube).
    zen_scene: Option<Option<crate::settings::ZenScene>>,
    zen_bubble: Option<super::zen_art::BubbleState>,
    /// The workspace dock's picture (`WORKSPACES_V1`).
    workspace_dock: Option<super::workspace_dock::DockPaint>,
    /// The game launcher's picture (`GAME_LAUNCHER_V1`).
    games: Option<super::game_launcher::Face>,
    /// The scene the user picked, to keep for the next session.
    zen_saved_scene: Option<crate::settings::ZenScene>,
    /// Buttons pressed while the «Arpa» menu is open.
    commands: super::arpa::Commands,
    /// Watch/Control Center sleep mode toggle requested from the XR thread.
    sleep_toggle: bool,
    /// Live GPU cost in microseconds of backdrop glass blur.
    glass_blur_gpu_us: Option<u32>,
    /// Glass look in use (setting && blur source), from the XR thread.
    glass_blur_live: Option<bool>,
    gamepad_mode: Option<bool>,
    /// The depth sensor can draw the wireframe room.
    room_depth: Option<bool>,
    dirty: bool,
    shutdown: bool,
}

#[derive(Default)]
struct Outbox {
    panel: Option<Arc<OverlayImage>>,
    ring: Option<(u16, Arc<OverlayImage>)>,
    keyboard: Option<Arc<OverlayImage>>,
    keyboard_bubble: Option<Arc<OverlayImage>>,
    toolbar: Option<Arc<OverlayImage>>,
    toolbar_atlas: Option<ToolbarAtlas>,
    toast: Option<Arc<OverlayImage>>,
    zen_bubble: Option<Arc<OverlayImage>>,
    workspace_dock: Option<Arc<OverlayImage>>,
    games: Option<GamesImage>,
    atlas: Option<RocioAtlas>,
}

/// Static atlas of the GPU `GOO_TOOLBAR` layer and its sprite layout.
#[derive(Clone)]
pub(crate) struct ToolbarAtlas {
    pub image: Arc<OverlayImage>,
    pub layout: super::desktop_toolbar::ToolbarAtlasLayout,
}

/// The game launcher as painted, with what it shows: the XR thread crops and
/// aims at this one, never at one still being painted.
#[derive(Clone)]
pub(crate) struct GamesImage {
    pub image: Arc<OverlayImage>,
    pub face: Arc<super::game_launcher::Face>,
}

/// Atlas of the «Gota» layer (drop icons and hover labels) and where each
/// picture is in it.
#[derive(Clone)]
pub(crate) struct RocioAtlas {
    pub image: Arc<OverlayImage>,
    pub layout: AtlasLayout,
    /// Appearance the atlas was painted in: the «Gota» layer switches to it
    /// (with the wave) when this atlas arrives, so drops and icons agree.
    pub appearance: Appearance,
    /// Language of the labels; the «Streamers» bubble follows it.
    pub language: snail_ui::Language,
}

struct Shared {
    inbox: Mutex<Inbox>,
    wake: Condvar,
    outbox: Mutex<Outbox>,
    atlas_revision: AtomicU64,
    toolbar_atlas_revision: AtomicU64,
    /// The zen scene last painted, left here by its own painting thread.
    zen_scenery: Arc<Mutex<ZenMailbox>>,
}

/// Where the zen painter leaves its work. `wanted` names the painting that
/// still matters; an older one finishing late is thrown away.
#[derive(Default)]
struct ZenMailbox {
    wanted: u64,
    scenery: Option<Arc<super::zen_art::ZenScenery>>,
}

struct ZenPaintJob {
    mailbox: Arc<Mutex<ZenMailbox>>,
    scene: crate::settings::ZenScene,
    appearance: Appearance,
    revision: u64,
}

struct ZenPainterWorker {
    pending: Mutex<Option<ZenPaintJob>>,
    wake: Condvar,
}

fn zen_painter_worker() -> &'static ZenPainterWorker {
    static WORKER: std::sync::OnceLock<ZenPainterWorker> = std::sync::OnceLock::new();
    WORKER.get_or_init(|| {
        let state = ZenPainterWorker {
            pending: Mutex::new(None),
            wake: Condvar::new(),
        };
        if let Err(error) = std::thread::Builder::new()
            .name("snailxr-zen-paint".to_owned())
            .spawn(zen_painter_loop)
        {
            log::warn!("SnailXR zen: cannot start the painter: {error}");
        }
        state
    })
}

fn zen_painter_loop() {
    let worker = zen_painter_worker();
    loop {
        let job = {
            let mut guard = lock(&worker.pending);
            loop {
                if let Some(job) = guard.take() {
                    break job;
                }
                guard = worker.wake.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
        };
        // Skip work that was already superseded before starting.
        if lock(&job.mailbox).wanted != job.revision {
            continue;
        }
        let painted = super::zen_art::paint_scenery(job.scene, job.appearance, job.revision);
        let mut mailbox = lock(&job.mailbox);
        if mailbox.wanted == job.revision {
            mailbox.scenery = Some(Arc::new(painted));
        }
    }
}

fn enqueue_zen_paint(
    mailbox: Arc<Mutex<ZenMailbox>>,
    scene: crate::settings::ZenScene,
    appearance: Appearance,
    revision: u64,
) {
    let worker = zen_painter_worker();
    *lock(&worker.pending) = Some(ZenPaintJob {
        mailbox,
        scene,
        appearance,
        revision,
    });
    worker.wake.notify_one();
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// XR-thread handle of the rendering thread.
pub(crate) struct MenuRenderer {
    shared: Arc<Shared>,
    events: Receiver<MenuEvent>,
    thread: Option<JoinHandle<()>>,
}

impl MenuRenderer {
    pub(crate) fn spawn(setup: RendererSetup) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            inbox: Mutex::new(Inbox {
                dirty: true,
                ..Inbox::default()
            }),
            wake: Condvar::new(),
            outbox: Mutex::new(Outbox::default()),
            atlas_revision: AtomicU64::new(0),
            toolbar_atlas_revision: AtomicU64::new(0),
            zen_scenery: Arc::default(),
        });
        let (sender, events) = mpsc::channel();
        let thread_shared = shared.clone();
        let thread = std::thread::Builder::new()
            .name("snailxr-menu".to_owned())
            .spawn(move || run(&thread_shared, &sender, setup))?;
        Ok(Self {
            shared,
            events,
            thread: Some(thread),
        })
    }

    fn send(&self, update: impl FnOnce(&mut Inbox)) {
        let mut inbox = lock(&self.shared.inbox);
        update(&mut inbox);
        inbox.dirty = true;
        drop(inbox);
        self.shared.wake.notify_one();
    }

    pub(crate) fn set_visible(&self, visible: bool) {
        self.send(|inbox| inbox.visible = visible);
    }

    pub(crate) fn send_pointer(&self, input: PointerInput) {
        self.send(|inbox| {
            inbox.pointer.push(input);
            if inbox.pointer.len() > MAX_QUEUED_POINTER_INPUTS {
                inbox.pointer = coalesce(&inbox.pointer);
                if inbox.pointer.len() > MAX_QUEUED_POINTER_INPUTS {
                    // Pathological press/release spam: keep the newest.
                    let excess = inbox.pointer.len() - MAX_QUEUED_POINTER_INPUTS;
                    inbox.pointer.drain(..excess);
                }
            }
        });
    }

    /// Headset refresh rates as the XR loop sees them.
    pub(crate) fn set_display_refresh(&self, refresh: DisplayRefresh) {
        self.send(|inbox| inbox.display_refresh = Some(refresh));
    }

    /// Lays the menu out as the «Rocío» lens, or as the UX-9 panel (plan B).
    pub(crate) fn set_rocio(&self, rocio: bool) {
        self.send(|inbox| inbox.rocio = Some(rocio));
    }

    /// Persists the «Space drag» switch (`space_drag=` in the settings file).
    pub(crate) fn set_space_drag(&self, on: bool) {
        self.send(|inbox| inbox.space_drag = Some(on));
    }

    /// Keeps the workspace dwell on or off (`workspace_dock_dwell=`).
    pub(crate) fn set_workspace_dock_dwell(&self, on: bool) {
        self.send(|inbox| inbox.workspace_dock_dwell = Some(on));
    }

    /// The controller guide is not offered again by itself.
    pub(crate) fn set_tour_seen(&self) {
        self.send(|inbox| inbox.tour_seen = true);
    }

    /// Zen mode is on or off: while on, the PC game is asked for the lowest
    /// frame rate and scale, since nothing of it is on view.
    pub(crate) fn set_zen_rest(&self, on: bool) {
        self.send(|inbox| inbox.zen_rest = Some(on));
    }

    /// The scene to have painted as a sky (`None` frees it).
    pub(crate) fn set_zen_scene(&self, scene: Option<crate::settings::ZenScene>) {
        self.send(|inbox| inbox.zen_scene = Some(scene));
    }

    /// Keeps the scene picked in zen mode (`zen_scene=` in the settings file).
    pub(crate) fn set_zen_saved_scene(&self, scene: crate::settings::ZenScene) {
        self.send(|inbox| inbox.zen_saved_scene = Some(scene));
    }

    pub(crate) fn set_zen_bubble(&self, state: super::zen_art::BubbleState) {
        self.send(|inbox| inbox.zen_bubble = Some(state));
    }

    pub(crate) fn set_games(&self, face: super::game_launcher::Face) {
        self.send(|inbox| inbox.games = Some(face));
    }

    /// The launcher's picture, when newer than `revision`.
    pub(crate) fn games_image_since(&self, revision: u64) -> Option<GamesImage> {
        let outbox = self.shared.outbox.try_lock().ok()?;
        let games = outbox.games.as_ref()?;
        (games.image.revision > revision).then(|| games.clone())
    }

    pub(crate) fn set_workspace_dock(&self, state: super::workspace_dock::DockPaint) {
        self.send(|inbox| inbox.workspace_dock = Some(state));
    }

    /// Shows the screen of `bubble` in the lens.
    pub(crate) fn select_bubble(&self, bubble: Bubble) {
        self.send(|inbox| inbox.bubble = Some(bubble));
    }

    /// What a button of the controllers does in the «Arpa» menu.
    pub(crate) fn command(&self, commands: super::arpa::Commands) {
        self.send(|inbox| {
            inbox.commands.undo |= commands.undo;
            inbox.commands.next_color |= commands.next_color;
            inbox.commands.dismiss |= commands.dismiss;
            inbox.commands.section = commands.section.or(inbox.commands.section);
        });
    }

    /// Latest atlas of the «Gota» layer only if its revision is greater than
    /// `seen` (lock-free fast path on idle XR frames).
    pub(crate) fn atlas_since(&self, seen: u64) -> Option<RocioAtlas> {
        if self.shared.atlas_revision.load(Ordering::Acquire) <= seen {
            return None;
        }
        self.shared.outbox.try_lock().ok()?.atlas.clone()
    }

    pub(crate) fn request_ring(&self, step: Option<u16>) {
        self.send(|inbox| inbox.ring_step = step);
    }

    pub(crate) fn request_keyboard(&self, state: super::keyboard::KeyboardVisualState) {
        self.send(|inbox| inbox.keyboard_state = Some(state));
    }

    pub(crate) fn request_keyboard_bubble(
        &self,
        state: super::keyboard::KeyboardBubbleVisualState,
    ) {
        self.send(|inbox| inbox.keyboard_bubble_state = Some(state));
    }

    pub(crate) fn request_toolbar(&self, state: super::desktop_toolbar::ToolbarState) {
        self.send(|inbox| inbox.toolbar_state = Some(state));
    }

    pub(crate) fn request_toolbar_atlas(&self, state: super::desktop_toolbar::ToolbarAtlasState) {
        self.send(|inbox| inbox.toolbar_atlas_state = Some(state));
    }

    pub(crate) fn toolbar_atlas_since(&self, seen: u64) -> Option<ToolbarAtlas> {
        if self.shared.toolbar_atlas_revision.load(Ordering::Acquire) <= seen {
            return None;
        }
        self.shared.outbox.try_lock().ok()?.toolbar_atlas.clone()
    }

    pub(crate) fn request_toast(&self, item: crate::overlay_ex::VrNotificationItem) {
        self.send(|inbox| inbox.toast_item = Some(item));
    }

    pub(crate) fn set_brightness(&self, brightness: crate::settings::Brightness, commit: bool) {
        self.send(|inbox| inbox.brightness_override = Some((brightness, commit)));
    }

    pub(crate) fn set_passthrough(
        &self,
        passthrough: crate::settings::PassthroughSettings,
        commit: bool,
    ) {
        self.send(|inbox| inbox.passthrough_override = Some((passthrough, commit)));
    }

    pub(crate) fn toggle_sleep(&self) {
        self.send(|inbox| inbox.sleep_toggle = true);
    }

    pub(crate) fn set_glass_blur_gpu_us(&self, us: u32) {
        self.send(|inbox| inbox.glass_blur_gpu_us = Some(us));
    }

    pub(crate) fn set_glass_blur_live(&self, live: bool) {
        self.send(|inbox| inbox.glass_blur_live = Some(live));
    }

    pub(crate) fn set_gamepad_mode(&self, on: bool) {
        self.send(|inbox| inbox.gamepad_mode = Some(on));
    }

    pub(crate) fn set_room_depth(&self, available: bool) {
        self.send(|inbox| inbox.room_depth = Some(available));
    }

    pub(crate) fn save_vr_desktop_prefs(&self, prefs: VrDesktopPrefs) {
        self.send(|inbox| {
            inbox.vr_desktop_prefs = Some(VrDesktopPrefs {
                opacity: prefs.opacity.clamp(25, 100),
                ..prefs
            });
        });
    }

    pub(crate) fn try_event(&self) -> Option<MenuEvent> {
        self.events.try_recv().ok()
    }

    /// Latest panel image; `None` when the thread is publishing right now.
    pub(crate) fn panel_image(&self) -> Option<Arc<OverlayImage>> {
        self.shared.outbox.try_lock().ok()?.panel.clone()
    }

    pub(crate) fn ring_image(&self) -> Option<(u16, Arc<OverlayImage>)> {
        self.shared.outbox.try_lock().ok()?.ring.clone()
    }

    pub(crate) fn keyboard_image(&self) -> Option<Arc<OverlayImage>> {
        self.shared.outbox.try_lock().ok()?.keyboard.clone()
    }

    pub(crate) fn keyboard_bubble_image(&self) -> Option<Arc<OverlayImage>> {
        self.shared.outbox.try_lock().ok()?.keyboard_bubble.clone()
    }

    pub(crate) fn toolbar_image(&self) -> Option<Arc<OverlayImage>> {
        self.shared.outbox.try_lock().ok()?.toolbar.clone()
    }

    pub(crate) fn zen_bubble_image(&self) -> Option<Arc<OverlayImage>> {
        self.shared.outbox.try_lock().ok()?.zen_bubble.clone()
    }

    /// The scene last painted for [`Self::set_zen_scene`] (it may still be
    /// the previous scene or appearance while the new one is painted).
    pub(crate) fn zen_scenery(&self) -> Option<Arc<super::zen_art::ZenScenery>> {
        self.shared.zen_scenery.try_lock().ok()?.scenery.clone()
    }

    pub(crate) fn workspace_dock_image(&self) -> Option<Arc<OverlayImage>> {
        self.shared.outbox.try_lock().ok()?.workspace_dock.clone()
    }

    pub(crate) fn toast_image(&self) -> Option<Arc<OverlayImage>> {
        self.shared.outbox.try_lock().ok()?.toast.clone()
    }
}

impl Drop for MenuRenderer {
    fn drop(&mut self) {
        self.send(|inbox| inbox.shutdown = true);
        if let Some(thread) = self.thread.take() {
            if thread.join().is_err() {
                log::error!("SnailXR menu thread panicked");
            }
        }
    }
}

/// Shrinks a backlog of inputs without losing what widgets react to: each run
/// with the same trigger state keeps its first input (where a press or
/// release happened) and its last one (where the pointer is now), with the
/// scroll of the run added up.
pub(crate) fn coalesce(inputs: &[PointerInput]) -> Vec<PointerInput> {
    let mut merged: Vec<PointerInput> = Vec::with_capacity(inputs.len().min(8));
    let mut run_start = 0;
    for input in inputs {
        let same_run = merged
            .last()
            .is_some_and(|last| last.primary == input.primary);
        if !same_run {
            run_start = merged.len();
            merged.push(*input);
        } else if merged.len() - 1 == run_start {
            merged.push(*input);
        } else {
            let last = merged.last_mut().expect("run has two entries");
            last.position = input.position;
            last.scroll += input.scroll;
        }
    }
    merged
}

/// Revision for a sky cube and its scenery. One count for everybody who paints
/// them: they share swapchains, which only take newer revisions.
pub(crate) fn next_sky_revision() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_add(1, Ordering::Relaxed) + 1
}
/// Publishes `pixels` as the next image in `slot`, reusing the previous
/// buffer when the XR thread no longer holds it.
fn next_image(previous: Option<Arc<OverlayImage>>, canvas: &Canvas, revision: u64) -> OverlayImage {
    let mut rgba = previous
        .and_then(|image| Arc::try_unwrap(image).ok())
        .map(|image| image.rgba)
        .unwrap_or_default();
    rgba.clear();
    rgba.extend_from_slice(canvas.as_bytes());
    let bounds = canvas.bounds();
    OverlayImage {
        width: bounds.w as u32,
        height: bounds.h as u32,
        revision,
        rgba,
    }
}

/// Paints the stick-hold ring: a dark disc, a track, the fill and a stick glyph.
pub(crate) struct RingPainter {
    canvas: Canvas,
    theme: Theme,
}

impl RingPainter {
    pub(crate) fn new() -> Result<Self, snail_ui::FontError> {
        Ok(Self {
            canvas: Canvas::new(RING_SIZE, RING_SIZE),
            theme: Theme::default(),
        })
    }

    /// The ring in the colors of `appearance` (its digits stay in Noto).
    pub(crate) fn set_appearance(&mut self, appearance: Appearance) {
        self.theme = appearance.theme();
    }

    pub(crate) fn paint(&mut self, step: u16) -> &Canvas {
        let size = RING_SIZE as f32;
        let center = Point::new(size * 0.5, size * 0.5);
        let fill = f32::from(step.min(RING_STEPS)) / f32::from(RING_STEPS);
        self.canvas.clear(Color::TRANSPARENT);
        self.canvas
            .fill_circle(center, size * 0.47, self.theme.background);
        self.canvas.stroke_arc(
            center,
            size * 0.36,
            size * 0.09,
            0.0,
            1.0,
            self.theme.border,
        );
        self.canvas.stroke_arc(
            center,
            size * 0.36,
            size * 0.09,
            0.0,
            fill,
            self.theme.accent,
        );
        // A thumbstick seen from above: its cap inside the dish.
        self.canvas
            .stroke_arc(center, size * 0.16, size * 0.045, 0.0, 1.0, self.theme.text);
        self.canvas
            .fill_circle(center, size * 0.085, self.theme.text);
        &self.canvas
    }
}

/// The menu thread's view of the live handles.
struct Live {
    links: MenuLinks,
    connection_revision: Option<u64>,
    remote_revision: Option<u64>,
    discovery_revision: Option<u64>,
    desktop_revision: Option<u64>,
    games_revision: Option<u64>,
    game_icons: super::game_launcher::IconCache,
    pairing_revision: Option<u64>,
    started: Instant,
    previous_sample: Option<StatsSample>,
    next_stats: Instant,
}

impl Live {
    fn new(links: MenuLinks) -> Self {
        let now = Instant::now();
        Self {
            links,
            connection_revision: None,
            remote_revision: None,
            discovery_revision: None,
            desktop_revision: None,
            games_revision: None,
            game_icons: super::game_launcher::IconCache::default(),
            pairing_revision: None,
            started: now,
            previous_sample: None,
            next_stats: now,
        }
    }

    /// True when any handle moved since the last [`Self::refresh`].
    fn moved(&self) -> bool {
        Some(self.links.connection.revision()) != self.connection_revision
            || Some(self.links.remote.revision()) != self.remote_revision
            || self
                .links
                .discovery
                .as_ref()
                .is_some_and(|discovery| Some(discovery.revision()) != self.discovery_revision)
            || self.links.desktop.as_ref().is_some_and(|desktop| {
                Some(desktop.view().revision) != self.desktop_revision
                    || Some(desktop.games().revision()) != self.games_revision
            })
            || self
                .links
                .pairing
                .as_ref()
                .is_some_and(|pairing| Some(pairing.revision()) != self.pairing_revision)
    }

    /// Copies what changed into `model`. Returns whether anything did.
    fn refresh(&mut self, model: &mut MenuModel) -> bool {
        let mut changed = false;
        let revision = self.links.connection.revision();
        if Some(revision) != self.connection_revision {
            self.connection_revision = Some(revision);
            model.status = MenuStatus::Connection(self.links.connection.snapshot());
            changed = true;
        }
        let revision = self.links.remote.revision();
        if Some(revision) != self.remote_revision {
            self.remote_revision = Some(revision);
            model.remote.settings = self.links.remote.snapshot();
            if !model.remote.settings.available {
                model.remote.discard_edits();
            }
            changed = true;
        }
        if let Some(discovery) = &self.links.discovery {
            let revision = discovery.revision();
            if Some(revision) != self.discovery_revision {
                self.discovery_revision = Some(revision);
                model.connect.servers = discovery.servers();
                changed = true;
            }
        }
        if let Some(desktop) = &self.links.desktop {
            let view = desktop.view();
            if Some(view.revision) != self.desktop_revision {
                self.desktop_revision = Some(view.revision);
                model.desktop.view = view;
                changed = true;
            }
            let shown = self.games_revision.unwrap_or(u64::MAX);
            if let Some(view) = desktop.games().view_since(shown) {
                self.games_revision = Some(view.revision);
                let side = super::arpa::GAME_ICON_SIDE;
                let icons = view.games.iter();
                model.games = GamesModel {
                    icons: icons.map(|game| self.game_icons.get(game, side)).collect(),
                    view,
                };
                changed = true;
            }
        }
        if let Some(pairing) = &self.links.pairing {
            let revision = pairing.revision();
            if Some(revision) != self.pairing_revision {
                self.pairing_revision = Some(revision);
                changed |= model.pairing.update(pairing.view());
            }
        }
        changed
    }

    /// True when the stats are due for a sample.
    fn stats_due(&self, now: Instant) -> bool {
        self.links.video.is_some() && now >= self.next_stats
    }

    /// Samples the video counters, once per interval unless `force`d (a
    /// page just opened). Scheduled samples also feed the latency history.
    /// Returns the previous numbers when it sampled.
    fn sample_stats(&mut self, model: &mut MenuModel, force: bool) -> Option<StatsView> {
        let now = Instant::now();
        if !force && now < self.next_stats {
            return None;
        }
        let at_seconds = now.duration_since(self.started).as_secs_f64();
        if force
            && self
                .previous_sample
                .is_some_and(|previous| at_seconds - previous.at_seconds < 0.2)
        {
            return None;
        }
        self.next_stats = now + STATS_INTERVAL;
        let video = self.links.video.as_ref()?;
        model.av1_decode_supported = video.av1_available();
        let report = video.report();
        let sample = StatsSample {
            at_seconds,
            presented: report.presentation_selected,
            late_drops: report.presentation_late_drops,
        };
        let (frames_per_second, late_frames) = self
            .previous_sample
            .map_or((None, 0), |previous| rates(previous, sample));
        self.previous_sample = Some(sample);
        let resolution = video.negotiated_geometry();
        let milliseconds = |nanoseconds: i64| nanoseconds as f32 / 1e6;
        let host_telem = self.links.overlay_ex.as_ref().map(|ex| ex.telemetry());
        let battery = self
            .links
            .overlay_ex
            .as_ref()
            .and_then(|ex| ex.headset_battery());
        let stages = report.e2e_latency.stage_latencies_ms();
        let stats = StatsView {
            resolution,
            codec: resolution
                .and(video.negotiated_codec())
                .map(|codec| match codec {
                    snail_codec::VideoCodec::Avc => "H.264",
                    snail_codec::VideoCodec::Hevc => "HEVC",
                    snail_codec::VideoCodec::Av1 => "AV1",
                }),
            ten_bit: video.negotiated_color_depth() == snail_protocol::ColorDepth::Bit10,
            frames_per_second: frames_per_second.filter(|_| resolution.is_some()),
            latency_ms: report
                .e2e_latency
                .pose_age_at_present
                .map(|summary| (milliseconds(summary.p50_ns), milliseconds(summary.p95_ns))),
            late_frames,
            round_trip_ms: report.e2e_latency.rtt_ns.map(|ns| ns as f32 / 1e6),
            render_ms: host_telem.as_ref().and_then(|t| t.render_ms()),
            encode_ms: host_telem.as_ref().and_then(|t| t.encode_ms()),
            decode_ms: stages.decode_ms,
            effective_bitrate_mbps: host_telem.as_ref().and_then(|t| t.effective_bitrate_mbps()),
            dropped_frames: report.presentation_late_drops,
            battery_pct: battery.map(|(pct, _)| pct),
            battery_charging: battery.is_some_and(|(_, chg)| chg),
        };
        if !force {
            let p50 = stats.latency_ms.map(|(p50, _)| p50);
            model
                .latency_history
                .push(p50.filter(|_| stats.resolution.is_some()));
            if let Some(arpa) = model.arpa.as_mut() {
                arpa.sample(&stats);
            }
        }
        Some(std::mem::replace(&mut model.stats, stats))
    }
}

/// How long to wait before asking a PC again for what it did not do.
const NIGHT_RETRY: Duration = Duration::from_secs(5);

/// Sleep mode on the menu thread.
struct Night {
    sleeper: Sleeper,
    orders: SleepOrders,
    ask_pc_after: Option<Instant>,
    /// Zen mode is on: the night's scale and cap, or the lowest ones.
    zen_rest: bool,
}

/// Scale and frame cap the PC runs the game at while zen mode covers it:
/// the lowest it accepts (a real pause needs a protocol flag).
const ZEN_REST_SCALE_PERCENT: u32 = 25;
const ZEN_REST_FPS_CAP: u32 = snail_sleep::MIN_FPS_CAP as u32;

impl Night {
    /// What the PC is asked for: the night's own orders, and below them
    /// zen's rest where the night asks for nothing.
    fn pc_wants(&self) -> (u32, u32) {
        let (scale, cap) = (self.orders.scale_percent, self.orders.fps_cap);
        if self.zen_rest {
            (
                if scale == 0 {
                    ZEN_REST_SCALE_PERCENT
                } else {
                    scale.min(ZEN_REST_SCALE_PERCENT)
                },
                if cap == 0 {
                    ZEN_REST_FPS_CAP
                } else {
                    cap.min(ZEN_REST_FPS_CAP)
                },
            )
        } else {
            (scale, cap)
        }
    }
}

/// What the menu's repaints cost, logged every [`PAINT_LOG_INTERVAL`]
/// while it repaints: the number to check on the headset (HUD-5).
#[derive(Default)]
struct PaintClock {
    full: (u32, Duration),
    region: (u32, Duration),
    since: Option<Instant>,
}

impl PaintClock {
    fn record(&mut self, outcome: FrameOutcome, elapsed: Duration) {
        if !outcome.repainted {
            return;
        }
        let slot = if outcome.partial {
            &mut self.region
        } else {
            &mut self.full
        };
        slot.0 += 1;
        slot.1 += elapsed;
        let since = *self.since.get_or_insert_with(Instant::now);
        if since.elapsed() >= PAINT_LOG_INTERVAL {
            let mean = |(count, total): (u32, Duration)| {
                total.as_secs_f64() * 1e3 / f64::from(count.max(1))
            };
            log::info!(
                "SnailXR menu paint: {} full ({:.2} ms), {} by region ({:.2} ms)",
                self.full.0,
                mean(self.full),
                self.region.0,
                mean(self.region)
            );
            *self = Self::default();
        }
    }
}

fn optics_index(optics: Optics) -> usize {
    match optics {
        Optics::Nominal => 0,
        Optics::Headset => 1,
    }
}

fn initial_model(setup: &RendererSetup) -> MenuModel {
    let settings = &setup.settings;
    let mut model = MenuModel {
        status: if setup.settings_dir.is_none() {
            MenuStatus::SettingsRejected
        } else {
            MenuStatus::NotConfigured
        },
        language: settings.language,
        language_auto: settings.language_auto,
        system_language: settings::system_language(),
        hold_seconds: settings.menu_hold.seconds(),
        optics: optics_index(settings.optics),
        startup_optics: optics_index(settings.optics),
        ..MenuModel::default()
    };
    model.connect.autoconnect = settings.autoconnect == AutoConnect::On;
    model.connect.remembered = settings.server;
    model.connect.remembered_id = settings.server_id;
    model.connect.target = setup.links.as_ref().and_then(|links| links.target.get().1);
    model.desktop.layout = settings.desktop.layout();
    model.set_appearance(shown_appearance(settings));
    model.reduce_motion = settings.reduce_motion;
    model.glass_blur = settings.glass_blur;
    // Solid until the XR thread reports a blur source.
    model.glass_blur_live = false;
    model.haptics = settings.menu_haptics;
    model.workspace_dock = settings.workspace_dock;
    model.games_on_connect = settings.games_on_connect;
    model.workspace_dock_dwell = settings.workspace_dock_dwell;
    model.space_drag = settings.space_drag;
    model.zen_enabled = settings.zen.enabled;
    model.keyboard_dwell = settings.keyboard_dwell;
    model.keyboard_dwell_ms = settings.keyboard_dwell_ms;
    if settings.menu == settings::MenuKind::Arpa {
        model.arpa = Some(Box::default());
    } else {
        // The previous menu only has these two; half of its texts would stay in English.
        let written = |language: &snail_ui::Language| super::model::LANGUAGES.contains(language);
        model.language = Some(model.language).filter(written).unwrap_or_default();
        model.system_language = model.system_language.filter(written);
    }
    model.brightness = settings.brightness.percent();
    model.passthrough = settings.passthrough;
    model.compositor = settings.compositor;
    model.sleep = settings.sleep;
    model.night.wall = LocalTime::now().wall_clock();
    model.pico_body = crate::meta_body::on_pico();
    model.with_watch(settings.watch)
}

/// Everything the render thread does about one interact pass's actions
/// besides repainting.
struct Effects<'a> {
    events: &'a Sender<MenuEvent>,
    links: Option<&'a MenuLinks>,
    settings: &'a mut QuestSettings,
    settings_dir: Option<&'a std::path::Path>,
}

impl Effects<'_> {
    fn connect(&mut self, model: &mut MenuModel, request: ConnectRequest) {
        let Some(links) = self.links else {
            return;
        };
        let same_pc = model.connect.remembered == Some(request.endpoints);
        let server_id = request
            .server_id
            .or(model.connect.remembered_id.filter(|_| same_pc));
        if links.target.set_with_id(Some(request.endpoints), server_id) {
            model.pairing.view.phase = PairingPhase::NotApplicable;
            model.pairing.view.stored = false;
            model.pairing.code.clear();
            model.pairing.confirm_forget = false;
        }
        // Picking a PC brings its pairing request back.
        model.pairing.dismissed = false;
        model.connect.target = Some(request.endpoints);
        model.connect.remembered = Some(request.endpoints);
        model.connect.remembered_id = server_id;
        self.settings.server = Some(request.endpoints);
        self.settings.server_id = server_id;
        log::info!("SnailXR menu: connecting to {}", request.endpoints.control);
        self.save();
    }

    /// The remembered PC answered from a new address: follow it, unless a
    /// session with the old address is up. A PC on the cable is at another
    /// address than its Wi-Fi one by design, so it is only left after
    /// [`CABLE_FALLBACK_AFTER`] without a session. Returns whether it moved.
    fn follow_moved_server(&mut self, model: &mut MenuModel, now: Instant) -> bool {
        let established = matches!(
            &model.status,
            MenuStatus::Connection(status) if matches!(
                status.phase,
                ConnectionPhase::SyncingClock
                    | ConnectionPhase::WaitingForStream
                    | ConnectionPhase::Streaming
            )
        );
        let on_cable = model
            .connect
            .remembered
            .is_some_and(|endpoints| endpoints.control.ip().is_loopback());
        // Typing the pairing code is not a broken cable.
        let waits_for_user = on_cable && model.pairing.view.phase.needs_attention();
        if established || waits_for_user || !on_cable {
            model.connect.cable_down = None;
        }
        let Some(moved) = model.connect.moved_remembered_server().cloned() else {
            return false;
        };
        let aimed_at_old =
            model.connect.target.is_some() && model.connect.target == model.connect.remembered;
        if established || waits_for_user || !aimed_at_old {
            return false;
        }
        if on_cable {
            let since = *model.connect.cable_down.get_or_insert(now);
            if now.saturating_duration_since(since) < CABLE_FALLBACK_AFTER {
                return false;
            }
        }
        log::info!(
            "SnailXR menu: \"{}\" moved to {}; following it",
            moved.name,
            moved.endpoints.control
        );
        self.connect(
            model,
            ConnectRequest {
                endpoints: moved.endpoints,
                server_id: Some(moved.server_id),
            },
        );
        true
    }

    fn apply(&mut self, model: &mut MenuModel, actions: ScreenActions) -> bool {
        let mut save = false;
        if actions.close {
            let _ = self.events.send(MenuEvent::Close);
        }
        if let Some(request) = actions.connect {
            self.connect(model, request);
        }
        if let Some(command) = actions.pairing {
            if let Some(pairing) = self.links.and_then(|links| links.pairing.as_ref()) {
                // Never the code itself: `Debug` redacts it.
                log::info!("SnailXR menu: pairing {command:?}");
                pairing.send(command);
                // The optimistic state, before the next press is taken.
                model.pairing.update(pairing.view());
            }
        }
        if actions.tab_changed && model.current_tab() == Tab::Stream {
            // Fresh values (and ranges) whenever the page is opened.
            if let Some(links) = self.links {
                links.remote.request_refresh();
            }
        }
        if actions.disconnect {
            if let Some(links) = self.links {
                if links.target.set(None) {
                    model.pairing.view.phase = PairingPhase::NotApplicable;
                    model.pairing.view.stored = false;
                    model.pairing.code.clear();
                    model.pairing.confirm_forget = false;
                }
                log::info!("SnailXR menu: disconnected");
            }
            model.connect.target = None;
        }
        if actions.autoconnect_changed {
            self.settings.autoconnect = if model.connect.autoconnect {
                AutoConnect::On
            } else {
                AutoConnect::Off
            };
            save = true;
        }
        if let Some(hz) = actions.refresh_hz {
            let _ = self.events.send(MenuEvent::RefreshRate(hz));
            let rounded = hz.round() as u16;
            self.settings.refresh_hz = Some(rounded);
            // The PC encodes at the headset's rate when it can.
            model
                .remote
                .edit(SettingId::REFRESH_HZ, SettingValue::U32(u32::from(rounded)));
            save = true;
        }
        if actions.optics_changed {
            self.settings.optics = if model.optics == 0 {
                Optics::Nominal
            } else {
                Optics::Headset
            };
            save = true;
        }
        if actions.language_changed {
            self.settings.language = model.language;
            self.settings.language_auto = model.language_auto;
            let _ = self.events.send(MenuEvent::Language(model.ui_language()));
            save = true;
        }
        if let Some(source_id) = actions.desktop_source {
            if let Some(desktop) = self.links.and_then(|links| links.desktop.as_ref()) {
                if desktop.select(source_id) {
                    log::info!("SnailXR menu: show monitor {source_id}");
                }
            }
        }
        if actions.desktop_layout_changed {
            let layout = model.desktop.layout.clamped();
            model.desktop.layout = layout;
            let _ = self.events.send(MenuEvent::DesktopLayout(layout));
            self.settings.desktop = crate::settings::DesktopScreen::from_layout(layout);
            save = true;
        }
        if actions.compositor_changed {
            self.settings.compositor = model.compositor;
            let _ = self.events.send(MenuEvent::Compositor(model.compositor));
            save = true;
        }
        if actions.controller_tour {
            let _ = self.events.send(MenuEvent::ControllerTour);
        }
        if actions.desktop_recenter {
            let _ = self.events.send(MenuEvent::DesktopRecenter);
        }
        if actions.toggle_vr_desktop {
            let _ = self.events.send(MenuEvent::ToggleVrDesktop);
        }
        if actions.toggle_keyboard {
            let _ = self.events.send(MenuEvent::ToggleKeyboard);
        }
        if actions.appearance_changed {
            let appearance = model.appearance();
            log::info!("SnailXR menu: appearance {}", appearance.key());
            self.settings.appearance = appearance;
            let _ = self.events.send(MenuEvent::Appearance(appearance));
            save = true;
        }
        if actions.watch_changed {
            self.settings.watch = model.watch();
            let _ = self.events.send(MenuEvent::Watch(self.settings.watch));
            save = true;
        }
        if actions.motion_changed {
            self.settings.reduce_motion = model.reduce_motion;
            let _ = self
                .events
                .send(MenuEvent::ReduceMotion(model.reduce_motion));
            save = true;
        }
        if actions.glass_blur_changed {
            self.settings.glass_blur = model.glass_blur;
            let _ = self.events.send(MenuEvent::GlassBlur(model.glass_blur));
            save = true;
        }
        if actions.brightness_changed {
            self.settings.brightness = model.brightness();
            let _ = self
                .events
                .send(MenuEvent::Brightness(self.settings.brightness));
            // Saved once the trigger dragging the slider is released.
            model.brightness_unsaved = true;
        }
        if actions.passthrough_changed {
            self.settings.passthrough = model.passthrough;
            let _ = self.events.send(MenuEvent::Passthrough(model.passthrough));
            // Like the brightness: saved once the trigger is let go.
            model.passthrough_unsaved = true;
        }
        if actions.sleep_changed {
            self.settings.sleep = model.sleep;
            // Like the brightness: saved once the trigger is let go.
            model.sleep_unsaved = true;
        }
        if actions.body_cancel {
            model.body_countdown = None;
        } else if actions.body_calibrate && model.body_countdown.is_none() {
            model.body_countdown = Some(BodyCountdown::start(Instant::now()));
        }
        if let Some(request) = actions.body_request {
            self.request_body(model, request);
        }
        if actions.meta_body_reset {
            self.reset_meta_body();
        }
        if let Some(request) = actions.tracking {
            self.request_tracking(model, request);
        }
        if actions.save_clip {
            self.save_clip(model);
        }
        if let Some(source) = actions.source_picked {
            let _ = self.events.send(MenuEvent::BodySource(source));
        }
        if let Some(touch) = actions.touch.filter(|_| model.haptics) {
            let _ = self.events.send(MenuEvent::Touch(touch));
        }
        if actions.haptics_changed {
            self.settings.menu_haptics = model.haptics;
            let _ = self.events.send(MenuEvent::Haptics(model.haptics));
            save = true;
        }
        if actions.workspace_dock_changed {
            self.settings.workspace_dock = model.workspace_dock;
            let _ = self
                .events
                .send(MenuEvent::WorkspaceDock(model.workspace_dock));
            save = true;
        }
        if actions.games_on_connect_changed {
            self.settings.games_on_connect = model.games_on_connect;
            let _ = self
                .events
                .send(MenuEvent::GamesOnConnect(model.games_on_connect));
            save = true;
        }
        if let Some(app_id) = actions.launch_game {
            let desktop = self.links.and_then(|links| links.desktop.as_ref());
            if desktop.is_some_and(|desktop| desktop.games().launch(app_id)) {
                log::info!("SnailXR menu: opening game {app_id}");
            }
        }
        if actions.workspace_dock_dwell_changed {
            self.settings.workspace_dock_dwell = model.workspace_dock_dwell;
            let _ = self
                .events
                .send(MenuEvent::WorkspaceDockDwell(model.workspace_dock_dwell));
            save = true;
        }
        if actions.gamepad_mode_changed {
            let _ = self.events.send(MenuEvent::GamepadMode(model.gamepad_mode));
        }
        if actions.dwell_changed {
            self.settings.keyboard_dwell = model.keyboard_dwell;
            self.settings.keyboard_dwell_ms = model.keyboard_dwell_ms;
            let _ = self.events.send(MenuEvent::KeyboardDwell(
                model.keyboard_dwell,
                model.keyboard_dwell_ms,
            ));
            save = true;
        }
        if actions.space_drag_changed {
            self.settings.space_drag = model.space_drag;
            let _ = self.events.send(MenuEvent::SpaceDrag(model.space_drag));
            save = true;
        }
        if actions.zen_enabled_changed {
            self.settings.zen.enabled = model.zen_enabled;
            let _ = self.events.send(MenuEvent::ZenMode(model.zen_enabled));
            save = true;
        }
        if actions.hold_changed {
            self.settings.menu_hold = model.menu_hold();
            let _ = self
                .events
                .send(MenuEvent::HoldChanged(self.settings.menu_hold));
            save = true;
        }
        if save {
            if model.brightness_unsaved {
                model.brightness_unsaved = false;
                log::info!(
                    "SnailXR menu: brightness {} %",
                    self.settings.brightness.percent()
                );
            }
            self.save();
        }
        actions.language_changed
    }

    /// Saves the brightness once the trigger dragging its slider is
    /// released, instead of writing the file on every step.
    fn save_brightness(&mut self, model: &mut MenuModel, trigger_held: bool) {
        if model.passthrough_unsaved && !trigger_held {
            model.passthrough_unsaved = false;
            log::info!(
                "SnailXR menu: room mix {} %",
                self.settings.passthrough.mix_percent
            );
            self.save();
        }
        if model.sleep_unsaved && !trigger_held {
            model.sleep_unsaved = false;
            log::info!("SnailXR menu: sleep mode {:?}", self.settings.sleep);
            self.save();
        }
        if model.brightness_unsaved && !trigger_held {
            model.brightness_unsaved = false;
            log::info!(
                "SnailXR menu: brightness {} %",
                self.settings.brightness.percent()
            );
            self.save();
        }
    }

    /// Puts the night into effect: the XR loop dims and shows the alarm, and
    /// the PC slows the game down.
    fn follow_night(&self, model: &mut MenuModel, night: &mut Night, orders: SleepOrders) {
        if night.orders.brightness_percent != orders.brightness_percent {
            let _ = self
                .events
                .send(MenuEvent::SleepBrightness(orders.brightness_percent));
        }
        if night.orders.ringing != orders.ringing {
            let _ = self.events.send(MenuEvent::AlarmRinging(orders.ringing));
        }
        if night.orders != orders {
            night.ask_pc_after = None;
        }
        night.orders = orders;
        self.ask_pc_for_the_night(model, night, Instant::now());
    }

    /// Asks the PC for the scale and the cap it does not have yet. The PC
    /// forgets them with the session, so this is what puts them back when it
    /// returns in the middle of the night.
    fn ask_pc_for_the_night(&self, model: &mut MenuModel, night: &mut Night, now: Instant) {
        if night.ask_pc_after.is_some_and(|after| now < after) {
            return;
        }
        let (scale_percent, fps_cap) = night.pc_wants();
        let wanted = [
            (SettingId::SLEEP_SCALE_PERCENT, scale_percent),
            (SettingId::SLEEP_FPS_CAP, fps_cap),
        ];
        for (id, value) in wanted {
            let value = SettingValue::U32(value);
            if model.remote.value(id).is_some_and(|now| now != value) {
                model.remote.edit(id, value);
                // A PC that refuses is not asked all night long.
                night.ask_pc_after = Some(now + NIGHT_RETRY);
            }
        }
    }

    /// Asks the PC for a body request (protocol v0.16).
    fn request_body(&self, model: &mut MenuModel, request: snail_protocol::BodyRequest) {
        let Some(links) = self.links else {
            return;
        };
        match links.remote.request_body(request) {
            Ok(()) => log::info!("SnailXR menu: body {request:?}"),
            Err(refused) => log::warn!("SnailXR menu: body {request:?} not sent: {refused:?}"),
        }
        // Show the request as in flight right away.
        model.remote.settings = links.remote.snapshot();
    }

    /// Tells the headset's Meta body tracker to forget its calibration.
    fn reset_meta_body(&self) {
        if let Some(video) = self.links.and_then(|links| links.video.as_ref()) {
            video.meta_body().request_reset();
            log::info!("SnailXR menu: Meta body calibration reset");
        }
    }

    /// Asks something of the PC's trackers (protocol v0.17).
    fn request_tracking(&self, model: &mut MenuModel, request: snail_protocol::TrackingRequest) {
        let Some(links) = self.links else {
            return;
        };
        match links.remote.request_tracking(request) {
            Ok(()) => log::info!("SnailXR menu: tracking {request:?}"),
            Err(refused) => log::warn!("SnailXR menu: tracking {request:?} not sent: {refused:?}"),
        }
        model.remote.settings = links.remote.snapshot();
    }

    /// Saves the last moments of play on the PC.
    fn save_clip(&self, model: &mut MenuModel) {
        let Some(links) = self.links else {
            return;
        };
        match links.remote.request_clip_save() {
            Ok(request) => {
                if let Some(arpa) = model.arpa.as_mut() {
                    arpa.clip_request = Some(request);
                }
                log::info!("SnailXR menu: clip requested");
            }
            Err(refused) => log::warn!("SnailXR menu: clip not requested: {refused:?}"),
        }
        model.remote.settings = links.remote.snapshot();
    }

    /// Advances the calibration countdown; at zero the calibration is
    /// requested. Returns whether the page changed.
    fn tick_body_countdown(&self, model: &mut MenuModel) -> bool {
        let mut changed = false;
        if let Some(links) = self.links {
            if links.remote.expire_stale_body() {
                model.remote.settings = links.remote.snapshot();
                changed = true;
            }
        }
        let Some(mut countdown) = model.body_countdown else {
            return changed;
        };
        let body_off = model
            .remote
            .value(SettingId::BODY_TRACKING)
            .is_some_and(|v| v == snail_protocol::SettingValue::Enum(0));
        if !model.remote.settings.body.available || body_off {
            model.body_countdown = None;
            return true;
        }
        let left = countdown.seconds_left(Instant::now());
        if left == 0 {
            model.body_countdown = None;
            self.request_body(model, snail_protocol::BodyRequest::Calibrate);
            return true;
        }
        if left == countdown.shown {
            return changed;
        }
        countdown.shown = left;
        model.body_countdown = Some(countdown);
        true
    }

    /// Sends the edits made so far, unless the trigger is still held (a
    /// slider being dragged) or the previous update is unanswered.
    fn flush_edits(&mut self, model: &mut MenuModel, trigger_held: bool) -> bool {
        let Some(links) = self.links else {
            model.remote.discard_edits();
            return false;
        };
        if trigger_held || !model.remote.has_edits() || model.remote.settings.pending.is_some() {
            return false;
        }
        let edits = model.remote.take_edits();
        if edits.is_empty() {
            return true;
        }
        match links.remote.request_update(&edits) {
            Ok(request) => log::info!("SnailXR menu: settings update #{request}: {edits:?}"),
            Err(UpdateRefused::Busy) => model.remote.restore_edits(edits),
            Err(refused) => log::warn!("SnailXR menu: settings update not sent: {refused:?}"),
        }
        // Show the update as in flight right away (no flicker back).
        model.remote.settings = links.remote.snapshot();
        true
    }

    fn save(&self) {
        save(self.settings_dir, self.settings);
    }
}

/// The saved appearance as the menu shows it: «Arpa» has no light ones. The
/// file keeps what it says until another one is picked.
pub(crate) fn shown_appearance(settings: &QuestSettings) -> Appearance {
    match settings.menu {
        settings::MenuKind::Arpa => settings.appearance.in_arpa(),
        settings::MenuKind::Rocio => settings.appearance,
    }
}

/// Size of the panel of `menu` in pixels.
pub(crate) const fn panel_size(menu: settings::MenuKind) -> (u32, u32) {
    match menu {
        settings::MenuKind::Arpa => super::arpa::PANEL_PX,
        settings::MenuKind::Rocio => (PANEL_WIDTH, PANEL_HEIGHT),
    }
}

fn run(shared: &Shared, events: &Sender<MenuEvent>, setup: RendererSetup) {
    let mut appearance = shown_appearance(&setup.settings);
    let (panel_width, panel_height) = panel_size(setup.settings.menu);
    let (mut panel, mut ring, mut atlas_fonts, mut keyboard) = match (
        Panel::with_appearance(panel_width, panel_height, appearance),
        RingPainter::new(),
        Fonts::with_set(appearance.font_category().set()),
        super::keyboard::KeyboardPainter::new(appearance),
    ) {
        (Ok(panel), Ok(ring), Ok(fonts), Ok(keyboard)) => (panel, ring, fonts, keyboard),
        (Err(error), _, _, _)
        | (_, Err(error), _, _)
        | (_, _, Err(error), _)
        | (_, _, _, Err(error)) => {
            log::error!("SnailXR menu disabled: embedded fonts failed to load: {error}");
            return;
        }
    };
    let mut model = initial_model(&setup);
    if model.arpa.is_some() {
        // One voice for the whole menu, whatever the color.
        if let Err(error) = panel.set_font_category(FontCategory::Console) {
            log::error!("SnailXR menu keeps its fonts: {error}");
        }
        panel.set_region_repaint(true);
    }
    let mut arpa_row = None;
    let mut settings = setup.settings;
    let mut live = setup.links.clone().map(Live::new);
    panel.set_language(model.ui_language());
    atlas_fonts.set_language(model.ui_language());
    let mut atlas_revision = 0_u64;
    ring.set_appearance(appearance);
    let mut publish_atlas = |fonts: &mut Fonts, appearance, language| {
        let (canvas, layout) = rocio::paint_atlas(fonts, appearance, language);
        let previous = lock(&shared.outbox).atlas.take().map(|atlas| atlas.image);
        atlas_revision += 1;
        let image = Arc::new(next_image(previous, &canvas, atlas_revision));
        lock(&shared.outbox).atlas = Some(RocioAtlas {
            image,
            layout,
            appearance,
            language,
        });
        shared
            .atlas_revision
            .store(atlas_revision, Ordering::Release);
    };
    let mut atlas_needed = false;
    // Tab last shown by each drop, so a drop reopens where it was left.
    let mut drop_tabs = Bubble::ALL.map(|bubble| screen::tab_index(bubble.tabs()[0]));
    let mut last_pointer = PointerInput::default();
    let mut keyboard_bubble = super::keyboard::KeyboardBubblePainter::new(appearance);
    let mut paint_clock = PaintClock::default();
    let mut panel_revision = 0_u64;
    let mut ring_revision = 0_u64;
    let mut keyboard_revision = 1_u64;
    let mut keyboard_bubble_revision = 1_u64;
    let mut toolbar_revision = 1_u64;
    let mut toolbar_atlas_revision = 1_u64;
    let mut toast_revision = 0_u64;
    let mut zen_bubble_wanted = super::zen_art::BubbleState::default();
    let mut painted_zen_bubble: Option<(super::zen_art::BubbleState, Appearance)> = None;
    let mut zen_bubble_revision = 0_u64;
    let mut workspace_dock_revision = 0_u64;
    let mut games_revision = 0_u64;
    let mut game_icons = super::game_launcher::IconCache::default();
    let mut zen_scene_wanted: Option<crate::settings::ZenScene> = None;
    let mut painted_zen_sky: Option<(crate::settings::ZenScene, Appearance)> = None;
    let mut painted_ring = None;
    let mut painted_keyboard = super::keyboard::KeyboardVisualState {
        layout: setup.settings.keyboard_layout,
        language: model.ui_language(),
        glass_blur: setup.settings.glass_blur,
        ..super::keyboard::KeyboardVisualState::default()
    };
    let mut painted_keyboard_bubble = super::keyboard::KeyboardBubbleVisualState {
        language: model.ui_language(),
        glass_blur: setup.settings.glass_blur,
        ..super::keyboard::KeyboardBubbleVisualState::default()
    };
    let mut painted_toolbar = super::desktop_toolbar::ToolbarState {
        locked: settings.vr_desktop_locked,
        curved: settings.vr_desktop_curved,
        opacity_pct: settings.vr_desktop_opacity,
        appearance,
        language: model.ui_language(),
        glass_blur: settings.glass_blur,
        ..super::desktop_toolbar::ToolbarState::default()
    };
    let mut painted_toolbar_atlas = painted_toolbar.atlas_state();
    // Paint the initial keyboard, bubble, and toolbar images/atlases right away so they show without flicker.
    {
        let image = next_image(
            None,
            keyboard.paint(painted_keyboard.clone()),
            keyboard_revision,
        );
        let bubble_image = next_image(
            None,
            keyboard_bubble.paint(&mut atlas_fonts, painted_keyboard_bubble),
            keyboard_bubble_revision,
        );
        let toolbar_canvas = super::desktop_toolbar::paint(&mut atlas_fonts, &painted_toolbar);
        let toolbar_image = next_image(None, &toolbar_canvas, toolbar_revision);
        let (tb_atlas_canvas, tb_atlas_layout) =
            super::desktop_toolbar::paint_atlas(&mut atlas_fonts, &painted_toolbar_atlas);
        let tb_atlas_image = Arc::new(next_image(None, &tb_atlas_canvas, toolbar_atlas_revision));
        let mut outbox = lock(&shared.outbox);
        outbox.keyboard = Some(Arc::new(image));
        outbox.keyboard_bubble = Some(Arc::new(bubble_image));
        outbox.toolbar = Some(Arc::new(toolbar_image));
        outbox.toolbar_atlas = Some(ToolbarAtlas {
            image: tb_atlas_image,
            layout: tb_atlas_layout,
        });
        shared
            .toolbar_atlas_revision
            .store(toolbar_atlas_revision, Ordering::Release);
    }
    let mut night = Night {
        sleeper: Sleeper::new(&settings.sleep),
        orders: SleepOrders::default(),
        ask_pc_after: None,
        zen_rest: false,
    };
    // The first image is painted right away so the menu opens instantly.
    let mut paint_hidden = true;
    let mut was_visible = false;
    let mut last_sleep_phase = model.night.phase;
    let mut last_host_name: Option<String> = None;
    // Flows and fades of the lens run on this clock (HUD-9).
    let clock = Instant::now();
    loop {
        let (
            batch,
            visible,
            ring_step,
            keyboard_state,
            keyboard_bubble_state,
            toolbar_state,
            toolbar_atlas_state,
            toast_item,
            brightness_override,
            passthrough_override,
            vr_desktop_prefs,
            display_refresh,
            layout_rocio,
            bubble,
            space_drag,
            workspace_dock_dwell,
            tour_seen,
            zen_rest,
            zen_scene,
            zen_bubble_state,
            workspace_dock_state,
            games_face,
            zen_saved_scene,
            commands,
            sleep_toggle,
            glass_blur_gpu_us,
            glass_blur_live,
            gamepad_mode_in,
            room_depth,
        ) = {
            let mut inbox = lock(&shared.inbox);
            loop {
                if inbox.shutdown {
                    drop(inbox);
                    let mut effects = Effects {
                        events,
                        links: setup.links.as_ref(),
                        settings: &mut settings,
                        settings_dir: setup.settings_dir.as_deref(),
                    };
                    effects.save_brightness(&mut model, false);
                    return;
                }
                let stats_due = live
                    .as_ref()
                    .is_some_and(|live| live.stats_due(Instant::now()));
                let countdown_due = model.body_countdown.is_some_and(|countdown| {
                    countdown.seconds_left(Instant::now()) != countdown.shown
                });
                if inbox.dirty
                    || stats_due
                    || countdown_due
                    || night.sleeper.due(Instant::now())
                    || live.as_ref().is_some_and(Live::moved)
                {
                    break;
                }
                if panel.animating() && inbox.visible {
                    // A flow or a fade is under way: next step at the
                    // display's pace, input or not.
                    inbox = shared
                        .wake
                        .wait_timeout(inbox, ANIMATION_STEP)
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .0;
                    break;
                }
                inbox = if live.is_some() || night.sleeper.awaited() {
                    shared
                        .wake
                        .wait_timeout(inbox, STATUS_POLL)
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .0
                } else {
                    shared
                        .wake
                        .wait(inbox)
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                };
                if model.remote.has_edits() && !inbox.dirty {
                    // Edits wait for the previous update: poll, do not spin.
                    break;
                }
            }
            inbox.dirty = false;
            (
                std::mem::take(&mut inbox.pointer),
                inbox.visible,
                inbox.ring_step,
                inbox.keyboard_state.take(),
                inbox.keyboard_bubble_state.take(),
                inbox.toolbar_state.take(),
                inbox.toolbar_atlas_state.take(),
                inbox.toast_item.take(),
                inbox.brightness_override.take(),
                inbox.passthrough_override.take(),
                inbox.vr_desktop_prefs.take(),
                inbox.display_refresh.take(),
                inbox.rocio.take(),
                inbox.bubble.take(),
                inbox.space_drag.take(),
                inbox.workspace_dock_dwell.take(),
                std::mem::take(&mut inbox.tour_seen),
                inbox.zen_rest.take(),
                inbox.zen_scene.take(),
                inbox.zen_bubble.take(),
                inbox.workspace_dock.take(),
                inbox.games.take(),
                inbox.zen_saved_scene.take(),
                std::mem::take(&mut inbox.commands),
                std::mem::take(&mut inbox.sleep_toggle),
                inbox.glass_blur_gpu_us.take(),
                inbox.glass_blur_live.take(),
                inbox.gamepad_mode.take(),
                inbox.room_depth.take(),
            )
        };

        if let Some(step) = ring_step.filter(|step| painted_ring != Some(*step)) {
            let previous = lock(&shared.outbox).ring.take().map(|(_, image)| image);
            ring_revision += 1;
            let image = next_image(previous, ring.paint(step), ring_revision);
            lock(&shared.outbox).ring = Some((step, Arc::new(image)));
            painted_ring = Some(step);
        }

        if let Some(state) = keyboard_state.filter(|state| *state != painted_keyboard) {
            let previous = lock(&shared.outbox).keyboard.take();
            keyboard_revision += 1;
            let image = next_image(previous, keyboard.paint(state.clone()), keyboard_revision);
            lock(&shared.outbox).keyboard = Some(Arc::new(image));
            painted_keyboard = state;
        }

        if let Some(state) = toolbar_state.filter(|state| *state != painted_toolbar) {
            let previous = lock(&shared.outbox).toolbar.take();
            toolbar_revision += 1;
            let canvas = super::desktop_toolbar::paint(&mut atlas_fonts, &state);
            let image = next_image(previous, &canvas, toolbar_revision);
            lock(&shared.outbox).toolbar = Some(Arc::new(image));
            painted_toolbar = state;
        }

        if let Some(state) = toolbar_atlas_state.filter(|state| *state != painted_toolbar_atlas) {
            let previous = lock(&shared.outbox)
                .toolbar_atlas
                .take()
                .map(|atlas| atlas.image);
            toolbar_atlas_revision += 1;
            let (canvas, layout) = super::desktop_toolbar::paint_atlas(&mut atlas_fonts, &state);
            let image = Arc::new(next_image(previous, &canvas, toolbar_atlas_revision));
            lock(&shared.outbox).toolbar_atlas = Some(ToolbarAtlas { image, layout });
            shared
                .toolbar_atlas_revision
                .store(toolbar_atlas_revision, Ordering::Release);
            painted_toolbar_atlas = state;
        }

        if let Some(state) = zen_bubble_state {
            zen_bubble_wanted = state;
        }
        if painted_zen_bubble != Some((zen_bubble_wanted, appearance)) {
            zen_bubble_revision += 1;
            let image =
                super::zen_art::paint_bubble(appearance, zen_bubble_wanted, zen_bubble_revision);
            lock(&shared.outbox).zen_bubble = Some(Arc::new(image));
            painted_zen_bubble = Some((zen_bubble_wanted, appearance));
        }
        if let Some(scene) = zen_scene {
            zen_scene_wanted = scene;
        }
        let sky_key = zen_scene_wanted.map(|scene| (scene, appearance));
        if painted_zen_sky != sky_key {
            // A whole scene takes about a second on the headset: it is painted
            // on a single serialized worker thread so the menu keeps answering
            // meanwhile and rapid appearance/scene switches coalesce instead of
            // spawning concurrent 30+ MB paint jobs.
            let revision = next_sky_revision();
            {
                let mut mailbox = lock(&shared.zen_scenery);
                mailbox.wanted = revision;
                if sky_key.is_none() {
                    mailbox.scenery = None;
                }
            }
            if let Some((scene, appearance)) = sky_key {
                enqueue_zen_paint(shared.zen_scenery.clone(), scene, appearance, revision);
            }
            painted_zen_sky = sky_key;
        }

        if let Some(state) = workspace_dock_state {
            let previous = lock(&shared.outbox).workspace_dock.take();
            workspace_dock_revision += 1;
            let canvas = super::workspace_dock::paint(
                &mut atlas_fonts,
                &state,
                model.glass_blur && model.glass_blur_live,
            );
            let image = next_image(previous, &canvas, workspace_dock_revision);
            lock(&shared.outbox).workspace_dock = Some(Arc::new(image));
        }

        if let Some(face) = games_face {
            let previous = lock(&shared.outbox).games.take();
            games_revision += 1;
            let canvas = super::game_launcher::paint(&mut atlas_fonts, &mut game_icons, &face);
            let image = next_image(previous.map(|games| games.image), &canvas, games_revision);
            lock(&shared.outbox).games = Some(GamesImage {
                image: Arc::new(image),
                face: Arc::new(face),
            });
        }

        if let Some(item) = toast_item {
            let previous = lock(&shared.outbox).toast.take();
            toast_revision += 1;
            let canvas = super::toast::paint_vision(
                &mut atlas_fonts,
                &item,
                model.glass_blur && model.glass_blur_live,
                model.ui_language(),
            );
            let image = next_image(previous, &canvas, toast_revision);
            lock(&shared.outbox).toast = Some(Arc::new(image));
        }

        if let Some(state) = keyboard_bubble_state.filter(|state| *state != painted_keyboard_bubble)
        {
            let previous = lock(&shared.outbox).keyboard_bubble.take();
            keyboard_bubble_revision += 1;
            let image = next_image(
                previous,
                keyboard_bubble.paint(&mut atlas_fonts, state),
                keyboard_bubble_revision,
            );
            lock(&shared.outbox).keyboard_bubble = Some(Arc::new(image));
            painted_keyboard_bubble = state;
        }

        let mut effects = Effects {
            events,
            links: setup.links.as_ref(),
            settings: &mut settings,
            settings_dir: setup.settings_dir.as_deref(),
        };
        let mut model_changed = false;
        if let Some((brightness, commit)) = brightness_override {
            let pct = brightness.percent();
            let changed =
                (model.brightness - pct).abs() > 0.1 || effects.settings.brightness != brightness;
            if (model.brightness - pct).abs() > 0.1 {
                model.brightness = pct;
                model_changed = true;
            }
            effects.settings.brightness = brightness;
            if changed {
                model.brightness_unsaved = true;
            }
            if commit {
                model.brightness_unsaved = true;
                effects.save_brightness(&mut model, false);
            }
        }
        if let Some((passthrough, commit)) = passthrough_override {
            let changed =
                model.passthrough != passthrough || effects.settings.passthrough != passthrough;
            if model.passthrough != passthrough {
                model.passthrough = passthrough;
                model_changed = true;
            }
            effects.settings.passthrough = passthrough;
            if changed {
                model.passthrough_unsaved = true;
            }
            if commit {
                model.passthrough_unsaved = true;
                effects.save_brightness(&mut model, false);
            }
        }
        if let Some(VrDesktopPrefs {
            opacity,
            curved,
            locked,
            keyboard_layout,
            keyboard_full,
            dwell,
            dwell_ms,
        }) = vr_desktop_prefs
        {
            let opacity = opacity.clamp(25, 100);
            if effects.settings.vr_desktop_opacity != opacity
                || effects.settings.vr_desktop_curved != curved
                || effects.settings.vr_desktop_locked != locked
                || effects.settings.keyboard_layout != keyboard_layout
                || effects.settings.keyboard_full != keyboard_full
                || effects.settings.keyboard_dwell != dwell
                || effects.settings.keyboard_dwell_ms != dwell_ms
            {
                effects.settings.vr_desktop_opacity = opacity;
                effects.settings.vr_desktop_curved = curved;
                effects.settings.vr_desktop_locked = locked;
                effects.settings.keyboard_layout = keyboard_layout;
                effects.settings.keyboard_full = keyboard_full;
                effects.settings.keyboard_dwell = dwell;
                effects.settings.keyboard_dwell_ms = dwell_ms;
                if model.keyboard_dwell != dwell || model.keyboard_dwell_ms != dwell_ms {
                    model.keyboard_dwell = dwell;
                    model.keyboard_dwell_ms = dwell_ms;
                    model_changed = true;
                }
                effects.save();
            }
        }
        if let Some(on) = zen_rest.filter(|on| *on != night.zen_rest) {
            night.zen_rest = on;
            night.ask_pc_after = None;
            log::info!(
                "SnailXR zen: PC game {}",
                if on { "at rest" } else { "back to normal" }
            );
            effects.ask_pc_for_the_night(&mut model, &mut night, Instant::now());
        }
        if let Some(on) = space_drag.filter(|on| *on != effects.settings.space_drag) {
            effects.settings.space_drag = on;
            model.space_drag = on;
            log::info!("SnailXR menu: space drag {}", if on { "on" } else { "off" });
            effects.save();
        }
        if let Some(on) =
            workspace_dock_dwell.filter(|on| *on != effects.settings.workspace_dock_dwell)
        {
            effects.settings.workspace_dock_dwell = on;
            model.workspace_dock_dwell = on;
            model_changed = true;
            effects.save();
        }
        if tour_seen && std::mem::take(&mut effects.settings.controller_tour_pending) {
            effects.save();
        }
        if let Some(scene) = zen_saved_scene.filter(|scene| *scene != effects.settings.zen.scene) {
            effects.settings.zen.scene = scene;
            log::info!("SnailXR menu: zen scene {}", scene.name());
            effects.save();
        }
        if let Some(refresh) = display_refresh.filter(|refresh| *refresh != model.display_refresh) {
            model.display_refresh = refresh;
            model_changed = true;
        }
        if let Some(live) = glass_blur_live.filter(|live| *live != model.glass_blur_live) {
            model.glass_blur_live = live;
            model_changed = true;
        }
        if let Some(on) = gamepad_mode_in.filter(|on| *on != model.gamepad_mode) {
            model.gamepad_mode = on;
            model_changed = true;
        }
        if let Some(available) = room_depth.filter(|available| *available != model.room_depth) {
            model.room_depth = available;
            model_changed = true;
        }
        if let Some(us) = glass_blur_gpu_us {
            let new_centi = us / 10;
            let old_centi = model.glass_blur_gpu_us / 10;
            if new_centi != old_centi || (us == 0) != (model.glass_blur_gpu_us == 0) {
                model.glass_blur_gpu_us = us;
                model_changed = true;
            }
        }
        if let Some(live) = live.as_mut() {
            model_changed |= live.refresh(&mut model);
            model_changed |= effects.follow_moved_server(&mut model, Instant::now());
            if let Some(before) = live.sample_stats(&mut model, false) {
                // Only the open Stats page shows these; when it is in
                // view, repaint just what changed (Pulso's wave moves on
                // every sample).
                let regions = (visible && !model_changed && model.arpa.is_none())
                    .then(|| {
                        let bounds = panel.canvas().bounds();
                        screen::stats_live_regions(panel.theme(), bounds, &model, &before)
                    })
                    .flatten();
                match regions {
                    Some(regions) => {
                        for region in regions {
                            panel.invalidate_region(region);
                        }
                    }
                    None => {
                        let pc_rtt_changed = model.rocio
                            && matches!(model.current_tab(), Tab::Connect | Tab::Connection)
                            && model.stats.round_trip_ms.map(|ms| format!("{ms:.1}"))
                                != before.round_trip_ms.map(|ms| format!("{ms:.1}"));
                        // The 10-bit row says what the stream carries.
                        let depth_changed = (model.stats.ten_bit, model.stats.codec)
                            != (before.ten_bit, before.codec);
                        model_changed |=
                            model.current_tab() == Tab::Stats || pc_rtt_changed || depth_changed;
                    }
                }
            }
        }
        model_changed |= effects.tick_body_countdown(&mut model);
        model.night.wall = LocalTime::now().wall_clock();
        if sleep_toggle {
            let now = Instant::now();
            let wall = model.night.wall;
            night.sleeper.configure(&model.sleep, now, wall);
            night.sleeper.toggle(now, wall, model.brightness);
            let orders = night.sleeper.tick(now, wall, &mut model.night);
            effects.follow_night(&mut model, &mut night, orders);
            model_changed = true;
        }
        if night.sleeper.due(Instant::now()) {
            let wall = model.night.wall;
            let orders = night.sleeper.tick(Instant::now(), wall, &mut model.night);
            effects.follow_night(&mut model, &mut night, orders);
        } else {
            effects.ask_pc_for_the_night(&mut model, &mut night, Instant::now());
        }
        // Here and after the actions: a closed menu does not get that far, and
        // the night goes on with it closed.
        if model.night.phase != last_sleep_phase {
            last_sleep_phase = model.night.phase;
            let _ = events.send(MenuEvent::SleepPhase(last_sleep_phase));
        }
        model_changed |= effects.flush_edits(&mut model, last_pointer.primary);
        effects.save_brightness(&mut model, last_pointer.primary);
        if let Some(rocio) = layout_rocio.filter(|rocio| *rocio != model.rocio) {
            model.rocio = rocio;
            model_changed = true;
            paint_hidden = true;
            if rocio && shared.atlas_revision.load(Ordering::Relaxed) == 0 {
                atlas_needed = true;
            }
        }
        if was_visible && !visible {
            panel.cancel_fade();
        }
        if let Some(arpa) = model.arpa.as_mut() {
            if visible && !was_visible {
                arpa.opened();
            }
            if commands.any() {
                arpa.commands = commands;
                paint_hidden = true;
            }
        }
        was_visible = visible;
        if let Some(bubble) = bubble {
            let shown = Bubble::of_tab(model.current_tab());
            if shown != bubble {
                panel.cancel_fade();
                drop_tabs[shown.index()] = model.tab;
                model.tab = if bubble == Bubble::Pc {
                    screen::tab_index(Tab::Connect)
                } else {
                    drop_tabs[bubble.index()]
                };
                model.connect.manual = None;
                model_changed = true;
                // Painted while the lens hides it, ready when it comes back.
                paint_hidden = true;
                match model.current_tab() {
                    Tab::Stats => {
                        if let Some(live) = live.as_mut() {
                            live.sample_stats(&mut model, true);
                        }
                    }
                    Tab::Stream => {
                        if let Some(links) = effects.links {
                            links.remote.request_refresh();
                        }
                    }
                    _ => {}
                }
            } else if bubble == Bubble::Pc
                && (model.current_tab() != Tab::Connect || model.connect.manual.is_some())
            {
                panel.cancel_fade();
                model.tab = screen::tab_index(Tab::Connect);
                model.connect.manual = None;
                model_changed = true;
                paint_hidden = true;
            }
        }
        // «Arpa» finds by itself what changed.
        if model_changed && model.arpa.is_none() {
            panel.invalidate();
        }

        // Hidden menus still apply queued pointer input: the reset sent on
        // close must clear hover/press before the next opening shows it.
        if !(visible || paint_hidden || !batch.is_empty()) {
            continue;
        }
        paint_hidden = false;
        let mut inputs = coalesce(&batch);
        if inputs.is_empty() {
            inputs.push(PointerInput {
                scroll: 0.0,
                ..last_pointer
            });
        }
        let mut repainted = false;
        panel.set_reduce_motion(model.reduce_motion);
        for input in inputs {
            let mut actions = ScreenActions::default();
            let started = Instant::now();
            panel.set_time(clock.elapsed().as_secs_f64());
            let outcome = panel.frame(input, |ui| screen::build(ui, &mut model, &mut actions));
            paint_clock.record(outcome, started.elapsed());
            repainted |= outcome.repainted;
            last_pointer = input;
            if actions.tab_changed && model.current_tab() == Tab::Stats {
                if let Some(live) = live.as_mut() {
                    live.sample_stats(&mut model, true);
                }
            }
            if actions.appearance_changed && model.appearance() != appearance {
                let next = model.appearance();
                match (
                    panel.set_appearance(next),
                    Fonts::with_set(next.font_category().set()),
                    super::keyboard::KeyboardPainter::new(next),
                ) {
                    (Ok(()), Ok(fonts), Ok(painter)) => {
                        appearance = next;
                        atlas_fonts = fonts;
                        atlas_fonts.set_language(model.ui_language());
                        keyboard = painter;
                        keyboard_bubble.set_appearance(next);
                        ring.set_appearance(next);
                        painted_ring = None;
                        let mut outbox = lock(&shared.outbox);
                        outbox.ring = None;
                        let previous = outbox.keyboard.take();
                        let previous_bubble = outbox.keyboard_bubble.take();
                        drop(outbox);
                        keyboard_revision += 1;
                        let image = next_image(
                            previous,
                            keyboard.paint(painted_keyboard.clone()),
                            keyboard_revision,
                        );
                        keyboard_bubble_revision += 1;
                        let bubble_image = next_image(
                            previous_bubble,
                            keyboard_bubble.paint(&mut atlas_fonts, painted_keyboard_bubble),
                            keyboard_bubble_revision,
                        );
                        painted_toolbar.appearance = next;
                        painted_toolbar_atlas.appearance = next;
                        toolbar_revision += 1;
                        toolbar_atlas_revision += 1;
                        let (prev_tb, prev_tb_atlas) = {
                            let mut outbox = lock(&shared.outbox);
                            (
                                outbox.toolbar.take(),
                                outbox.toolbar_atlas.take().map(|a| a.image),
                            )
                        };
                        let tb_canvas =
                            super::desktop_toolbar::paint(&mut atlas_fonts, &painted_toolbar);
                        let tb_image = next_image(prev_tb, &tb_canvas, toolbar_revision);
                        let (tb_atlas_canvas, tb_atlas_layout) =
                            super::desktop_toolbar::paint_atlas(
                                &mut atlas_fonts,
                                &painted_toolbar_atlas,
                            );
                        let tb_atlas_image = Arc::new(next_image(
                            prev_tb_atlas,
                            &tb_atlas_canvas,
                            toolbar_atlas_revision,
                        ));
                        let mut outbox = lock(&shared.outbox);
                        outbox.keyboard = Some(Arc::new(image));
                        outbox.keyboard_bubble = Some(Arc::new(bubble_image));
                        outbox.toolbar = Some(Arc::new(tb_image));
                        outbox.toolbar_atlas = Some(ToolbarAtlas {
                            image: tb_atlas_image,
                            layout: tb_atlas_layout,
                        });
                        shared
                            .toolbar_atlas_revision
                            .store(toolbar_atlas_revision, Ordering::Release);
                        atlas_needed = true;
                    }
                    (Err(error), _, _) | (_, Err(error), _) | (_, _, Err(error)) => {
                        log::error!("SnailXR menu: appearance {} failed: {error}", next.key());
                        let _ = panel.set_appearance(appearance);
                        model.set_appearance(appearance);
                        actions.appearance_changed = false;
                    }
                }
            }
            let relabel = effects.apply(&mut model, actions);
            let (now, wall) = (Instant::now(), model.night.wall);
            let night_changed = actions.sleep_changed
                || actions.sleep_toggle
                || actions.alarm_snooze
                || actions.alarm_dismiss
                || actions.alarm_test;
            if night_changed {
                let sleeper = &mut night.sleeper;
                sleeper.configure(&model.sleep, now, wall);
                if actions.sleep_toggle {
                    sleeper.toggle(now, wall, model.brightness);
                }
                if actions.alarm_snooze {
                    sleeper.snooze(now);
                }
                if actions.alarm_dismiss {
                    sleeper.dismiss(now);
                }
                if actions.alarm_test {
                    sleeper.test_sound(now);
                }
                let orders = sleeper.tick(now, wall, &mut model.night);
                effects.follow_night(&mut model, &mut night, orders);
            }
            let external_change = actions.connect.is_some()
                || actions.disconnect
                || actions.pairing.is_some()
                || actions.refresh_hz.is_some()
                || (actions.tab_changed && model.current_tab() == Tab::Stats)
                || actions.body_calibrate
                || actions.body_cancel
                || actions.body_request.is_some()
                || actions.meta_body_reset
                || night_changed;
            let follow_up =
                relabel || actions.appearance_changed || external_change || actions.tab_changed;
            if relabel {
                let lang = model.ui_language();
                panel.set_language(lang);
                atlas_fonts.set_language(lang);
                painted_toolbar.language = lang;
                painted_toolbar_atlas.language = lang;
                painted_keyboard.language = lang;
                painted_keyboard_bubble.language = lang;
                let (prev_kb, prev_tb, prev_tb_atlas, prev_bubble) = {
                    let mut outbox = lock(&shared.outbox);
                    (
                        outbox.keyboard.take(),
                        outbox.toolbar.take(),
                        outbox.toolbar_atlas.take().map(|a| a.image),
                        outbox.keyboard_bubble.take(),
                    )
                };
                keyboard_revision += 1;
                let kb_image = next_image(
                    prev_kb,
                    keyboard.paint(painted_keyboard.clone()),
                    keyboard_revision,
                );
                toolbar_revision += 1;
                let tb_canvas = super::desktop_toolbar::paint(&mut atlas_fonts, &painted_toolbar);
                let tb_image = next_image(prev_tb, &tb_canvas, toolbar_revision);
                toolbar_atlas_revision += 1;
                let (tb_atlas_canvas, tb_atlas_layout) =
                    super::desktop_toolbar::paint_atlas(&mut atlas_fonts, &painted_toolbar_atlas);
                let tb_atlas_image = Arc::new(next_image(
                    prev_tb_atlas,
                    &tb_atlas_canvas,
                    toolbar_atlas_revision,
                ));
                keyboard_bubble_revision += 1;
                let bubble_image = next_image(
                    prev_bubble,
                    keyboard_bubble.paint(&mut atlas_fonts, painted_keyboard_bubble),
                    keyboard_bubble_revision,
                );
                let mut outbox = lock(&shared.outbox);
                outbox.keyboard = Some(Arc::new(kb_image));
                outbox.toolbar = Some(Arc::new(tb_image));
                outbox.toolbar_atlas = Some(ToolbarAtlas {
                    image: tb_atlas_image,
                    layout: tb_atlas_layout,
                });
                outbox.keyboard_bubble = Some(Arc::new(bubble_image));
                shared
                    .toolbar_atlas_revision
                    .store(toolbar_atlas_revision, Ordering::Release);
                if model.rocio {
                    atlas_needed = true;
                }
            }
            if follow_up {
                if external_change && model.arpa.is_none() {
                    panel.invalidate();
                }
                // Show the effect of the action (new language, new target…).
                let started = Instant::now();
                panel.set_time(clock.elapsed().as_secs_f64());
                let outcome = panel.frame(input, |ui| {
                    screen::build(ui, &mut model, &mut ScreenActions::default())
                });
                paint_clock.record(outcome, started.elapsed());
                repainted |= outcome.repainted;
            }
        }
        if effects.flush_edits(&mut model, last_pointer.primary) {
            if model.arpa.is_none() {
                panel.invalidate();
            }
            let started = Instant::now();
            panel.set_time(clock.elapsed().as_secs_f64());
            let outcome = panel.frame(last_pointer, |ui| {
                screen::build(ui, &mut model, &mut ScreenActions::default())
            });
            paint_clock.record(outcome, started.elapsed());
            repainted |= outcome.repainted;
        }
        effects.save_brightness(&mut model, last_pointer.primary);
        if model.night.phase != last_sleep_phase {
            last_sleep_phase = model.night.phase;
            let _ = events.send(MenuEvent::SleepPhase(last_sleep_phase));
        }
        let host_name = screen::established(&model.status)
            .then_some(model.connect.target)
            .flatten()
            .map(|endpoints| {
                model.connect.name_of(endpoints).map_or_else(
                    || endpoints.control.ip().to_string(),
                    std::borrow::ToOwned::to_owned,
                )
            });
        if host_name != last_host_name {
            last_host_name = host_name.clone();
            let _ = events.send(MenuEvent::HostName(host_name));
        }
        if let Some(arpa) = &model.arpa {
            let row = arpa.row_in_use_y();
            if arpa_row != Some(row) {
                arpa_row = Some(row);
                let _ = events.send(MenuEvent::ArpaRow(row));
            }
        }
        if repainted {
            let previous = lock(&shared.outbox).panel.take();
            panel_revision += 1;
            let image = next_image(previous, panel.canvas(), panel_revision);
            lock(&shared.outbox).panel = Some(Arc::new(image));
        }
        if atlas_needed && model.rocio {
            atlas_needed = false;
            publish_atlas(&mut atlas_fonts, appearance, model.ui_language());
        }
    }
}

fn save(directory: Option<&std::path::Path>, settings: &QuestSettings) {
    let Some(directory) = directory else {
        return;
    };
    match settings::save_settings(directory, settings) {
        Ok(path) => log::info!(
            "SnailXR menu saved preferences to {}: server={:?} autoconnect={:?} language={:?} menu_hold={}s refresh={:?} optics={:?} appearance={} watch={:?} reduce_motion={}",
            path.display(),
            settings.server.map(|server| server.control),
            settings.autoconnect,
            settings.language,
            settings.menu_hold.seconds(),
            settings.refresh_hz,
            settings.optics,
            settings.appearance.key(),
            settings.watch,
            settings.reduce_motion
        ),
        Err(error) => log::error!("SnailXR menu could not save preferences: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: f32, primary: bool, scroll: f32) -> PointerInput {
        PointerInput {
            position: Some(Point::new(x, 10.0)),
            primary,
            scroll,
        }
    }

    #[test]
    fn coalescing_keeps_every_press_and_release() {
        let inputs = [
            at(1.0, false, 0.5),
            at(2.0, false, 0.25),
            at(3.0, false, 0.25),
            at(4.0, true, 0.0),
            at(5.0, true, 0.0),
            at(6.0, true, 0.0),
            at(7.0, false, 0.0),
        ];
        let merged = coalesce(&inputs);
        assert_eq!(
            merged,
            [
                at(1.0, false, 0.5),
                at(3.0, false, 0.5),
                at(4.0, true, 0.0),
                at(6.0, true, 0.0),
                at(7.0, false, 0.0),
            ]
        );
        assert!(coalesce(&[]).is_empty());
        let single = [at(1.0, true, 0.0)];
        assert_eq!(coalesce(&single), single);
    }

    #[test]
    fn ring_fill_grows_with_the_step() {
        let mut painter = RingPainter::new().unwrap();
        let accent = Theme::default().accent;
        let accent_pixels = |painter: &mut RingPainter, step| {
            let premultiplied = accent.premultiplied();
            painter
                .paint(step)
                .pixels()
                .iter()
                .filter(|pixel| **pixel == premultiplied)
                .count()
        };
        let empty = accent_pixels(&mut painter, 0);
        let half = accent_pixels(&mut painter, RING_STEPS / 2);
        let full = accent_pixels(&mut painter, RING_STEPS);
        assert_eq!(empty, 0);
        assert!(half > 100 && full > half + half / 2, "{half} {full}");
        // Corners stay transparent so the ring floats over the scene.
        assert_eq!(painter.paint(RING_STEPS).pixel(0, 0), [0, 0, 0, 0]);
    }

    fn wait_for<T>(mut probe: impl FnMut() -> Option<T>) -> T {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(value) = probe() {
                return value;
            }
            assert!(std::time::Instant::now() < deadline, "timed out");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn effects_pick_monitors_and_keep_the_screen_shape() {
        let directory =
            std::env::temp_dir().join(format!("snailxr-menu-desk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let desktop = crate::desktop::DesktopHandle::default();
        desktop.begin_session(true);
        desktop.set_monitors(vec![crate::desktop::DesktopMonitor {
            id: 80,
            kind: snail_protocol::SourceKind::Monitor,
            name: "DP-1".into(),
            width: 1_920,
            height: 1_080,
            refresh_millihz: 144_000,
        }]);
        let links = MenuLinks {
            connection: ConnectionStatusHandle::new(None),
            remote: RemoteSettingsHandle::default(),
            target: ServerTargetHandle::new(None),
            discovery: None,
            video: None,
            desktop: Some(desktop.clone()),
            overlay_ex: None,
            pairing: None,
        };
        let mut live = Live::new(links.clone());
        let mut model = MenuModel::default();
        assert!(live.moved() && live.refresh(&mut model));
        assert_eq!(model.desktop.view.monitors.len(), 1);
        assert!(!live.moved());

        let (sender, events) = mpsc::channel();
        let mut settings = QuestSettings::default();
        let mut effects = Effects {
            events: &sender,
            links: Some(&links),
            settings: &mut settings,
            settings_dir: Some(&directory),
        };
        model.desktop.layout.distance_m = 2.04;
        model.desktop.layout.curved = false;
        effects.apply(
            &mut model,
            ScreenActions {
                desktop_source: Some(80),
                desktop_layout_changed: true,
                desktop_recenter: true,
                ..ScreenActions::default()
            },
        );
        assert_eq!(desktop.take_selection(), Some(80));
        let Ok(MenuEvent::DesktopLayout(layout)) = events.try_recv() else {
            panic!("layout event");
        };
        assert!(!layout.curved && (layout.distance_m - 2.04).abs() < 1e-6);
        assert_eq!(events.try_recv(), Ok(MenuEvent::DesktopRecenter));
        let saved = settings::load_settings(&directory).unwrap().parsed.settings;
        assert_eq!(saved.desktop.distance_dm, 20);
        assert!(!saved.desktop.curved);
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// The games of the PC reach the menu, and what is picked there the PC.
    #[test]
    fn a_game_picked_in_the_menu_is_asked_of_the_pc() {
        use snail_protocol::{GameAction, GameEntry, GameLaunchState, GameList, MAX_GAMES};
        let desktop = crate::desktop::DesktopHandle::default();
        let links = MenuLinks {
            connection: ConnectionStatusHandle::new(None),
            remote: RemoteSettingsHandle::default(),
            target: ServerTargetHandle::new(None),
            discovery: None,
            video: None,
            desktop: Some(desktop.clone()),
            overlay_ex: None,
            pairing: None,
        };
        let mut live = Live::new(links.clone());
        let mut model = MenuModel::default();
        live.refresh(&mut model);
        assert!(!live.moved());
        let mut entries = [GameEntry::default(); MAX_GAMES];
        entries[0] = GameEntry {
            app_id: 7,
            icon: 0,
            minutes_ago: 1,
            name: "Game",
        };
        desktop.games().begin_session(true);
        desktop.games().set_list(&GameList {
            sequence: snail_protocol::Sequence::new(1),
            vr_active: false,
            count: 1,
            entries,
        });
        assert!(live.moved() && live.refresh(&mut model) && !live.moved());
        assert_eq!(
            (model.games.view.games.len(), model.games.icons.len()),
            (1, 1)
        );

        let (sender, events) = mpsc::channel();
        let mut settings = QuestSettings::default();
        let mut effects = Effects {
            events: &sender,
            links: Some(&links),
            settings: &mut settings,
            settings_dir: None,
        };
        model.games_on_connect = false;
        let actions = ScreenActions {
            launch_game: Some(7),
            games_on_connect_changed: true,
            ..ScreenActions::default()
        };
        effects.apply(&mut model, actions);
        assert_eq!(desktop.games().take_request(), Some(GameAction::Launch(7)));
        assert_eq!(events.try_recv(), Ok(MenuEvent::GamesOnConnect(false)));
        assert!(!settings.games_on_connect);
        assert!(live.moved() && live.refresh(&mut model));
        assert_eq!(model.games.view.launch, GameLaunchState::Opening(7));
    }

    /// The PC slows down with the night, gets it again when it comes back in
    /// the middle of it, and is left as it was.
    #[test]
    fn the_night_is_asked_of_the_pc_until_it_has_it() {
        use crate::remote_settings::Outgoing;
        use snail_protocol::{
            Message, Sequence, SettingApply, SettingDescriptor, SettingRange, SettingsSnapshot,
            WireList,
        };
        let remote = RemoteSettingsHandle::default();
        let links = MenuLinks {
            connection: ConnectionStatusHandle::new(None),
            remote: remote.clone(),
            target: ServerTargetHandle::new(None),
            discovery: None,
            video: None,
            desktop: None,
            overlay_ex: None,
            pairing: None,
        };
        let mut live = Live::new(links.clone());
        let mut model = MenuModel::default();
        let (sender, events) = mpsc::channel();
        let mut settings = QuestSettings::default();
        let mut effects = Effects {
            events: &sender,
            links: Some(&links),
            settings: &mut settings,
            settings_dir: None,
        };
        let says = |revision: u32, scale: u32, cap: u32| {
            let one = |id, value, maximum| SettingDescriptor {
                id,
                value: SettingValue::U32(value),
                range: SettingRange::U32 {
                    minimum: 0,
                    maximum,
                    step: 1,
                },
                apply: SettingApply::Live,
            };
            let list = [
                one(SettingId::SLEEP_SCALE_PERCENT, scale, 100),
                one(SettingId::SLEEP_FPS_CAP, cap, 144),
            ];
            remote.receive(&Message::SettingsSnapshot(SettingsSnapshot {
                sequence: Sequence::new(revision),
                revision,
                settings: WireList::new(&list),
            }));
        };
        let mut sequence = 0;
        let mut asked = |effects: &mut Effects<'_>, model: &mut MenuModel| {
            effects.flush_edits(model, false);
            sequence += 1;
            match remote.take_outgoing(Sequence::new(sequence)) {
                Some(Outgoing::Update { changes, .. }) => changes
                    .iter()
                    .map(|change| (change.id.get(), change.value))
                    .collect::<Vec<_>>(),
                _ => Vec::new(),
            }
        };
        let mut night = Night {
            sleeper: Sleeper::new(&effects.settings.sleep),
            orders: SleepOrders::default(),
            ask_pc_after: None,
            zen_rest: false,
        };
        let asleep = SleepOrders {
            brightness_percent: Some(10),
            scale_percent: 30,
            fps_cap: 24,
            ringing: false,
        };
        let wanted = vec![(41, SettingValue::U32(30)), (42, SettingValue::U32(24))];

        // Without a PC the headset dims all the same.
        effects.follow_night(&mut model, &mut night, asleep);
        assert_eq!(events.try_recv(), Ok(MenuEvent::SleepBrightness(Some(10))));
        assert!(events.try_recv().is_err());
        assert!(asked(&mut effects, &mut model).is_empty());

        // It connects in the middle of the night.
        remote.begin_session(true);
        let _ = remote.take_outgoing(Sequence::new(900));
        says(1, 0, 0);
        live.refresh(&mut model);
        let now = Instant::now();
        effects.ask_pc_for_the_night(&mut model, &mut night, now);
        assert_eq!(asked(&mut effects, &mut model), wanted);
        remote.end_session();
        // The session falls: the PC forgot it and is asked again.
        remote.begin_session(true);
        let _ = remote.take_outgoing(Sequence::new(901));
        says(5, 0, 0);
        live.refresh(&mut model);
        effects.ask_pc_for_the_night(&mut model, &mut night, now);
        assert!(
            asked(&mut effects, &mut model).is_empty(),
            "not all the time"
        );
        effects.ask_pc_for_the_night(&mut model, &mut night, now + NIGHT_RETRY);
        assert_eq!(asked(&mut effects, &mut model), wanted);
        remote.end_session();
        remote.begin_session(true);
        let _ = remote.take_outgoing(Sequence::new(902));
        says(6, 30, 24);
        live.refresh(&mut model);
        effects.ask_pc_for_the_night(&mut model, &mut night, now + NIGHT_RETRY * 3);
        assert!(asked(&mut effects, &mut model).is_empty(), "it has it");

        // The alarm: at once, without waiting for the next try.
        let ringing = SleepOrders {
            brightness_percent: Some(12),
            ringing: true,
            ..SleepOrders::default()
        };
        effects.follow_night(&mut model, &mut night, ringing);
        assert_eq!(events.try_recv(), Ok(MenuEvent::SleepBrightness(Some(12))));
        assert_eq!(events.try_recv(), Ok(MenuEvent::AlarmRinging(true)));
        let back = vec![(41, SettingValue::U32(0)), (42, SettingValue::U32(0))];
        assert_eq!(asked(&mut effects, &mut model), back);
    }

    /// The thread itself: sleep on its page, dim and wake up.
    #[test]
    fn arpa_thread_sleeps_and_wakes_up() {
        use crate::menu::arpa::{self, Commands, Section};
        let renderer = MenuRenderer::spawn(RendererSetup {
            settings: QuestSettings::default(),
            settings_dir: None,
            links: None,
            open_at_start: false,
            battery: None,
        })
        .unwrap();
        wait_for(|| renderer.panel_image());
        renderer.set_visible(true);
        renderer.command(Commands {
            section: Some(Section::Settings),
            ..Commands::default()
        });
        let click = |point: Point| {
            for primary in [false, true, false] {
                renderer.send_pointer(PointerInput {
                    position: Some(point),
                    primary,
                    scroll: 0.0,
                });
            }
        };
        click(arpa::sleep_page());
        click(arpa::action_of_row(0));
        let brightness = || {
            wait_for(|| match renderer.try_event() {
                Some(MenuEvent::SleepBrightness(brightness)) => Some(brightness),
                _ => None,
            })
        };
        assert_eq!(brightness(), Some(100));
        // It goes on by itself, with the menu closed and nobody touching.
        renderer.set_visible(false);
        assert!(brightness().is_some_and(|percent| percent < 100));
        renderer.set_visible(true);
        click(arpa::action_of_row(0));
        wait_for(|| brightness().is_none().then_some(()));
    }

    /// The XR loop rests the hands by the phase, with the menu closed.
    #[test]
    fn the_sleep_phase_is_told_with_the_menu_closed() {
        use snail_sleep::SleepPhase;
        let renderer = MenuRenderer::spawn(RendererSetup {
            settings: QuestSettings::default(),
            settings_dir: None,
            links: None,
            open_at_start: false,
            battery: None,
        })
        .unwrap();
        wait_for(|| renderer.panel_image());
        let phase = |wanted: SleepPhase| {
            wait_for(|| match renderer.try_event() {
                Some(MenuEvent::SleepPhase(phase)) if phase == wanted => Some(()),
                _ => None,
            })
        };
        renderer.toggle_sleep();
        phase(SleepPhase::FadingIn);
        renderer.toggle_sleep();
        phase(SleepPhase::Waking);
        phase(SleepPhase::Awake);
    }

    #[test]
    fn effects_count_down_then_request_the_body_calibration() {
        use snail_protocol::{BodyRequest, Sequence};
        let remote = RemoteSettingsHandle::default();
        remote.begin_session(true);
        remote.begin_body_session(true);
        let links = MenuLinks {
            connection: ConnectionStatusHandle::new(None),
            remote: remote.clone(),
            target: ServerTargetHandle::new(None),
            discovery: None,
            video: None,
            desktop: None,
            overlay_ex: None,
            pairing: None,
        };
        let mut live = Live::new(links.clone());
        let mut model = MenuModel::default();
        live.refresh(&mut model);
        let (sender, _events) = mpsc::channel();
        let mut settings = QuestSettings::default();
        let mut effects = Effects {
            events: &sender,
            links: Some(&links),
            settings: &mut settings,
            settings_dir: None,
        };
        effects.apply(
            &mut model,
            ScreenActions {
                body_calibrate: true,
                ..ScreenActions::default()
            },
        );
        let countdown = model.body_countdown.expect("countdown started");
        assert_eq!(countdown.shown, 3);
        assert!(!effects.tick_body_countdown(&mut model), "same second");
        assert!(!remote.has_body_outgoing());

        // Cancel, start again, and let it run out.
        effects.apply(
            &mut model,
            ScreenActions {
                body_cancel: true,
                ..ScreenActions::default()
            },
        );
        assert_eq!(model.body_countdown, None);
        model.body_countdown = Some(BodyCountdown {
            until: Instant::now(),
            shown: 1,
        });
        assert!(effects.tick_body_countdown(&mut model));
        assert_eq!(model.body_countdown, None);
        let command = remote.take_body_outgoing(Sequence::new(1)).unwrap();
        assert_eq!(command.request, BodyRequest::Calibrate);
        assert!(model.remote.settings.body.pending.is_some());

        // Floor and feet go out at once (one at a time).
        effects.apply(
            &mut model,
            ScreenActions {
                body_request: Some(BodyRequest::ResetFeet),
                ..ScreenActions::default()
            },
        );
        assert!(
            !remote.has_body_outgoing(),
            "the calibration is still pending"
        );
    }

    #[test]
    fn brightness_is_sent_while_dragging_and_saved_once_released() {
        let directory =
            std::env::temp_dir().join(format!("snailxr-menu-bright-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let (sender, events) = mpsc::channel();
        let mut settings = QuestSettings::default();
        let mut effects = Effects {
            events: &sender,
            links: None,
            settings: &mut settings,
            settings_dir: Some(&directory),
        };
        let mut model = MenuModel::default();
        let moved = ScreenActions {
            brightness_changed: true,
            ..ScreenActions::default()
        };
        for percent in [85.0, 70.0, 55.0] {
            model.brightness = percent;
            effects.apply(&mut model, moved);
            effects.save_brightness(&mut model, true);
            assert_eq!(
                events.try_recv(),
                Ok(MenuEvent::Brightness(
                    crate::settings::Brightness::from_percent(percent).unwrap()
                ))
            );
        }
        // Nothing written while the trigger still drags the slider.
        assert!(!directory.join(settings::SETTINGS_FILE_NAME).exists());
        effects.save_brightness(&mut model, false);
        assert!(!model.brightness_unsaved);
        let saved = settings::load_settings(&directory).unwrap().parsed.settings;
        assert_eq!(saved.brightness.percent(), 55.0);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn thread_saves_brightness_on_release_reset_and_shutdown() {
        let directory =
            std::env::temp_dir().join(format!("snailxr-menu-bright-thread-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let settings_file = directory.join(settings::SETTINGS_FILE_NAME);
        let drag_to = Point::new(598.0, 182.0);
        let reset = Point::new(1026.0, 260.0);

        let renderer = MenuRenderer::spawn(RendererSetup {
            settings: QuestSettings::with_rocio(),
            settings_dir: Some(directory.clone()),
            links: None,
            open_at_start: false,
            battery: None,
        })
        .unwrap();
        let first = wait_for(|| renderer.panel_image());
        assert_eq!(first.revision, 1);
        renderer.set_rocio(true);
        renderer.set_visible(true);
        renderer.select_bubble(Bubble::Settings);
        wait_for(|| renderer.panel_image().filter(|img| img.revision > 1));

        // Open the Brightness sub-tab in the Settings lens header.
        // Middle of the three Settings sub-tabs (General, Brightness, Body).
        let brightness_tab = Some(Point::new(892.0, 94.0));
        for primary in [true, false] {
            renderer.send_pointer(PointerInput {
                position: brightness_tab,
                primary,
                scroll: 0.0,
            });
        }

        // Drag to 20 % with trigger held: event fires live, file is not written yet.
        renderer.send_pointer(PointerInput {
            position: Some(drag_to),
            primary: true,
            scroll: 0.0,
        });
        assert_eq!(
            wait_for(|| renderer.try_event()),
            MenuEvent::Brightness(crate::settings::Brightness::from_percent(20.0).unwrap())
        );
        assert!(!settings_file.exists());

        // Releasing the trigger flushes the save without needing another frame.
        renderer.send_pointer(PointerInput {
            position: Some(drag_to),
            primary: false,
            scroll: 0.0,
        });
        let saved = wait_for(|| {
            settings::load_settings(&directory)
                .ok()
                .map(|loaded| loaded.parsed.settings)
                .filter(|s| (s.brightness.percent() - 20.0).abs() < 1e-4)
        });
        assert_eq!(saved.brightness.percent(), 20.0);

        // Clicking Reset emits 100 % and saves without another frame.
        for primary in [true, false] {
            renderer.send_pointer(PointerInput {
                position: Some(reset),
                primary,
                scroll: 0.0,
            });
        }
        assert_eq!(
            wait_for(|| renderer.try_event()),
            MenuEvent::Brightness(crate::settings::Brightness::from_percent(100.0).unwrap())
        );
        let saved = wait_for(|| {
            settings::load_settings(&directory)
                .ok()
                .map(|loaded| loaded.parsed.settings)
                .filter(|s| (s.brightness.percent() - 100.0).abs() < 1e-4)
        });
        assert_eq!(saved.brightness.percent(), 100.0);

        // Shutting down the menu thread while dragging still persists the latest brightness.
        renderer.send_pointer(PointerInput {
            position: Some(drag_to),
            primary: true,
            scroll: 0.0,
        });
        assert_eq!(
            wait_for(|| renderer.try_event()),
            MenuEvent::Brightness(crate::settings::Brightness::from_percent(20.0).unwrap())
        );
        drop(renderer);
        let saved = settings::load_settings(&directory).unwrap().parsed.settings;
        assert_eq!(saved.brightness.percent(), 20.0);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn effects_switch_pcs_and_remember_them() {
        use crate::settings::ServerEndpoints;
        let directory =
            std::env::temp_dir().join(format!("snailxr-menu-fx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let links = MenuLinks {
            connection: ConnectionStatusHandle::new(None),
            remote: RemoteSettingsHandle::default(),
            target: ServerTargetHandle::new(None),
            discovery: None,
            video: None,
            desktop: None,
            overlay_ex: None,
            pairing: None,
        };
        let (sender, events) = mpsc::channel();
        let mut settings = QuestSettings::default();
        let mut model = MenuModel::default();
        let mut effects = Effects {
            events: &sender,
            links: Some(&links),
            settings: &mut settings,
            settings_dir: Some(&directory),
        };
        let desk = ServerEndpoints::with_default_ports("10.0.0.5".parse().unwrap());
        effects.apply(
            &mut model,
            ScreenActions {
                connect: Some(ConnectRequest {
                    endpoints: desk,
                    server_id: Some([3; 16]),
                }),
                refresh_hz: Some(90.0),
                ..ScreenActions::default()
            },
        );
        assert_eq!(links.target.get().1, Some(desk));
        assert_eq!(events.try_recv(), Ok(MenuEvent::RefreshRate(90.0)));
        let saved = settings::load_settings(&directory).unwrap().parsed.settings;
        assert_eq!(saved.server, Some(desk));
        assert_eq!(saved.server_id, Some([3; 16]));
        assert_eq!(saved.refresh_hz, Some(90));

        // Disconnect keeps the PC remembered; edits without a session are
        // dropped instead of waiting forever.
        effects.apply(
            &mut model,
            ScreenActions {
                disconnect: true,
                ..ScreenActions::default()
            },
        );
        assert_eq!(links.target.get().1, None);
        assert_eq!(model.connect.remembered, Some(desk));
        assert!(!model.remote.has_edits(), "REFRESH_HZ needs a PC snapshot");

        // The remembered PC answers from a new address while retrying.
        effects.connect(
            &mut model,
            ConnectRequest {
                endpoints: desk,
                server_id: None,
            },
        );
        assert_eq!(
            model.connect.remembered_id,
            Some([3; 16]),
            "same PC keeps its id"
        );
        let moved = ServerEndpoints::with_default_ports("10.0.0.9".parse().unwrap());
        model.connect.servers = vec![crate::discovery::DiscoveredServer {
            name: "desk".to_owned(),
            server_id: [3; 16],
            endpoints: moved,
            window: snail_protocol::ProtocolWindow::current(),
            protocol: Some(snail_protocol::ProtocolVersion::new(0, 7)),
            busy: false,
            last_seen: Instant::now(),
        }];
        assert!(effects.follow_moved_server(&mut model, Instant::now()));
        assert_eq!(links.target.get().1, Some(moved));
        assert_eq!(effects.settings.server, Some(moved));

        // On the cable the Wi-Fi address is not followed right away.
        let cable = model.connect.usb_request();
        assert_eq!(cable.server_id, Some([3; 16]));
        effects.connect(&mut model, cable);
        let start = Instant::now();
        assert!(!effects.follow_moved_server(&mut model, start));
        assert_eq!(links.target.get().1, Some(cable.endpoints));
        assert!(effects.follow_moved_server(&mut model, start + CABLE_FALLBACK_AFTER));
        assert_eq!(links.target.get().1, Some(moved));
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn arpa_thread_edits_undoes_and_saves() {
        use crate::menu::arpa::{self, Commands, Section};
        let directory = std::env::temp_dir().join(format!("snailxr-arpa-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let settings = QuestSettings {
            // Saved by the menu before: kept until another is picked.
            appearance: Appearance::PinkBubblegum,
            ..QuestSettings::default()
        };
        let renderer = MenuRenderer::spawn(RendererSetup {
            settings,
            settings_dir: Some(directory.clone()),
            links: None,
            open_at_start: false,
            battery: None,
        })
        .unwrap();
        let first = wait_for(|| renderer.panel_image());
        assert_eq!((first.width, first.height), arpa::PANEL_PX);
        assert_eq!(
            wait_for(|| renderer.try_event()),
            MenuEvent::ArpaRow(Some(arpa::row_y(0)))
        );
        renderer.set_visible(true);
        renderer.command(Commands {
            section: Some(Section::Settings),
            ..Commands::default()
        });
        // Row 0 is Glass Blur (`Sin blur` | `Con blur`); row 1 is MenuHold: one step down with `−`.
        let click = |point: Point| {
            for primary in [false, true, false] {
                renderer.send_pointer(PointerInput {
                    position: Some(point),
                    primary,
                    scroll: 0.0,
                });
            }
        };
        let saved = |check: &dyn Fn(&QuestSettings) -> bool| {
            wait_for(|| {
                let loaded = settings::load_settings(&directory).ok()?.parsed.settings;
                check(&loaded).then_some(loaded)
            })
        };
        click(arpa::minus_of_row(1));
        let event = wait_for(|| match renderer.try_event() {
            Some(MenuEvent::HoldChanged(hold)) => Some(hold.seconds()),
            _ => None,
        });
        assert_eq!(event, 0.5);
        let file = saved(&|settings| settings.menu_hold.seconds() == 0.5);
        assert_eq!(file.appearance, Appearance::PinkBubblegum);
        renderer.command(Commands {
            undo: true,
            ..Commands::default()
        });
        saved(&|settings| settings.menu_hold.seconds() == 1.0);
        // Under visionOS redesign, left-stick next_color does not cycle appearances.
        renderer.command(Commands {
            next_color: true,
            ..Commands::default()
        });
        // Row 0 toggles backdrop blur: Sin blur (false) -> Con blur (true).
        click(arpa::option_of_row(0, 1, 2));
        let blur_event = wait_for(|| match renderer.try_event() {
            Some(MenuEvent::GlassBlur(on)) => Some(on),
            _ => None,
        });
        assert!(blur_event);
        let file = saved(&|settings| settings.glass_blur);
        assert!(file.glass_blur);
        assert_eq!(file.appearance, Appearance::PinkBubblegum);
        drop(renderer);
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn thread_prerenders_reacts_and_saves_preferences() {
        let directory = std::env::temp_dir().join(format!("snailxr-menu-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let renderer = MenuRenderer::spawn(RendererSetup {
            settings: QuestSettings::with_rocio(),
            settings_dir: Some(directory.clone()),
            links: None,
            open_at_start: false,
            battery: None,
        })
        .unwrap();
        // Painted before the menu is ever shown.
        let first = wait_for(|| renderer.panel_image());
        assert_eq!(first.revision, 1);
        assert_eq!((first.width, first.height), (PANEL_WIDTH, PANEL_HEIGHT));
        assert_eq!(first.rgba.len(), (PANEL_WIDTH * PANEL_HEIGHT * 4) as usize);

        // Click the ✕: a Close event comes back.
        renderer.set_visible(true);
        let close = Some(Point::new(1280.0 - 24.0 - 32.0, 24.0 + 32.0));
        for primary in [true, false] {
            renderer.send_pointer(PointerInput {
                position: close,
                primary,
                scroll: 0.0,
            });
        }
        assert_eq!(wait_for(|| renderer.try_event()), MenuEvent::Close);
        assert!(wait_for(|| renderer.panel_image().filter(|i| i.revision > 1)).revision > 1);

        // Ring requests produce ring images tagged with their step.
        renderer.request_ring(Some(12));
        let (step, ring) = wait_for(|| renderer.ring_image());
        assert_eq!((step, ring.width, ring.height), (12, RING_SIZE, RING_SIZE));

        // Open General (last tab: sidebar rows of 64 px from y=112).
        let last_tab = (Tab::SIDEBAR - 1) as f32;
        let general = Some(Point::new(100.0, 112.0 + 64.0 * last_tab + 24.0));
        for primary in [true, false] {
            renderer.send_pointer(PointerInput {
                position: general,
                primary,
                scroll: 0.0,
            });
        }
        // Drag the hold slider to the far right: event + saved file.
        // Content starts at (288, 112), 968 px wide. The slider fills the
        // right half of the first row (label 40 + selector 56), bottom
        // aligned: y=125..208, its track in the lower half.
        let slider_y = 125.0 + 62.0;
        let start = Some(Point::new(1000.0, slider_y));
        let end = Some(Point::new(1250.0, slider_y));
        for (position, primary) in [(start, true), (end, true), (end, false)] {
            renderer.send_pointer(PointerInput {
                position,
                primary,
                scroll: 0.0,
            });
        }
        let hold = wait_for(|| match renderer.try_event() {
            Some(MenuEvent::HoldChanged(hold)) => Some(hold),
            _ => None,
        });
        assert!(hold.seconds() > 1.0, "{hold:?}");
        let saved = wait_for(|| {
            settings::load_settings(&directory)
                .ok()
                .filter(|loaded| loaded.parsed.settings.menu_hold.seconds() > 1.0)
        });
        assert_eq!(saved.parsed.settings.server, None);

        // Pick «Cream & bubbles» (third card of the picker at y=262..386)
        // and «Always» for the watch (first selector row, y=404..460).
        let click = |point: Point| {
            for primary in [true, false] {
                renderer.send_pointer(PointerInput {
                    position: Some(point),
                    primary,
                    scroll: 0.0,
                });
            }
        };
        let card = (968.0 - 12.0 * 3.0) / 4.0;
        click(Point::new(288.0 + (card + 12.0) * 2.0 + card * 0.5, 324.0));
        let appearance = wait_for(|| match renderer.try_event() {
            Some(MenuEvent::Appearance(appearance)) => Some(appearance),
            _ => None,
        });
        assert_eq!(appearance, Appearance::CreamBubbles);
        click(Point::new(288.0 + 300.0 + (968.0 - 300.0) * 0.5, 432.0));
        let watch = wait_for(|| match renderer.try_event() {
            Some(MenuEvent::Watch(watch)) => Some(watch),
            _ => None,
        });
        assert_eq!(watch.mode, settings::WatchMode::Always);
        let saved = wait_for(|| {
            settings::load_settings(&directory).ok().filter(|loaded| {
                loaded.parsed.settings.appearance == Appearance::CreamBubbles
                    && loaded.parsed.settings.watch.mode == settings::WatchMode::Always
            })
        });
        assert!(saved.parsed.settings.menu_hold.seconds() > 1.0);
        drop(renderer);
        std::fs::remove_dir_all(&directory).unwrap();
    }
}

//! In-headset menu (UX-8): a quad layer opened by holding right-controller B,
//! operated with a laser from either controller.
//!
//! Runs on the XR thread through [`snail_openxr_client::OverlayClient`] and
//! only does cheap work there: the B-hold gesture ([`hold`]), what the PC
//! receives ([`gate`]), ray casting ([`geometry`], [`pointer`]) and layer
//! poses. Pixels are produced by the menu thread ([`render`]) and uploaded by
//! the frame loop only when they change.
//!
//! With the GPU «Gota» layer (BUB-6) the menu is «Rocío» ([`rocio`]): liquid
//! drops next to a lens, and the panel is the lens screen. Without it (plan B)
//! the panel keeps the UX-9 sidebar layout.
//!
//! The controller watch (BUB-7, [`watch`]) is a second «Gota» layer over the
//! watch hand's controller, shown by looking at it and operated with the
//! other hand's laser.

mod aim_filter;
mod arpa;
mod battery;
mod click_hold;
mod clock;
mod desktop_toolbar;
mod finger_touch;
mod gate;
mod geometry;
mod goo_demo;
mod hand_gestures;
mod hold;
mod keyboard;
mod keyboard_presence;
mod menu_button;
mod model;
mod panel_drag;
mod pointer;
mod render;
mod rocio;
mod room_mix;
mod screen;
mod side;
mod side_face;
mod streamers_face;
mod theme_wave;
mod toast;
mod tracking;
mod tracking_face;
mod vision_keyboard;
mod vision_toolbar;
mod vision_watch;
mod watch;
mod watch_face;
mod workspace_dock;
mod zen;
mod zen_art;

use std::sync::Arc;

use snail_core::{touch_plus_buttons, ControllerId, HapticPulse, ReferenceSpaceGeneration};
use snail_openxr_client::{
    DesktopShape, DisplayRefresh, GlassBlurQuad, GooLayerSpec, GooQuad, GooUniforms, OverlayClient,
    OverlayFrameInput, OverlayFrameOutput, OverlayImage, OverlayLayerSpec, OverlayQuad,
    PassthroughRequest, RigidPose, SkyRequest, MAX_GLASS_BLUR_QUADS,
};
use snail_protocol::PointerButtonId;
use snail_ui::{Appearance, Canvas, Color, Point, PointerInput, Rect};

use crate::desktop::{DesktopHandle, DesktopOverlayUpdate};
use crate::network::VideoHandoff;
use crate::pairing::PairingHandle;
use crate::permission::{self, Permission};

use aim_filter::DesktopAimFilter;
use click_hold::{ClickInput, ClickStabilizer, CursorPoint};
use gate::{HandGate, InputGate};
use hold::{HoldGesture, HoldTiming};
use keyboard_presence::{KeyboardPresence, PresenceFrame};
use menu_button::{MenuButton, MenuButtonEvent, SpaceDragSignal};
use pointer::{LaserPointer, TriggerLatch, LEFT, RIGHT};
use render::{MenuEvent, MenuRenderer, RocioAtlas, RING_SIZE, RING_STEPS};
use rocio::{Bubble, Rocio, Target};
use side::{Side, SideBubbles, SideTarget};
use side_face::{SideAtlas, SideContent, SideFaceThread};
use streamers_face::{
    Control, ControlHit, SaveView, StatusView, StreamersContent, StreamersValues,
};

/// What a laser on the side layer points at, for the «Streamers» logic.
#[derive(Clone, Copy, Debug, PartialEq)]
enum StreamersTarget {
    /// A folded drop.
    Drop(Side),
    /// A control of the open «Streamers» panel.
    Control(ControlHit),
    /// An open panel, between controls.
    Panel,
    /// The open «Tracking» panel, on a control or between them.
    Tracking(Option<tracking_face::TrackingControl>),
}
use theme_wave::ThemeWave;
use watch::{Watch, WatchDrop};
use watch_face::{WatchAtlas, WatchFaceThread};

#[cfg_attr(not(target_os = "android"), allow(unused_imports))] // Built by android_main.
pub(crate) use battery::BatterySource;
#[cfg_attr(not(target_os = "android"), allow(unused_imports))] // Built by android_main.
pub(crate) use render::MenuLinks;
pub(crate) use render::RendererSetup as MenuSetup;

const PANEL: usize = 0;
const BEAM: usize = 1;
const CURSOR: usize = 2;
const RING: usize = 3;
const KEYBOARD: usize = 4;
const KEYBOARD_BUBBLE: usize = 5;
const BEAM_2: usize = 6;
const CURSOR_2: usize = 7;
const TOOLBAR: usize = 8;
const TOAST: usize = 9;
/// The zen-mode bubble beside the desktop screen (desktop mode only).
const ZEN_BUBBLE: usize = 10;
/// The workspace dock beside the desktop screen (`WORKSPACES_V1`).
const DOCK: usize = 11;
/// The strokes behind the «Arpa» menu, in the order of `snail_ui::Stroke::ALL`.
const STROKES: usize = 12;
/// Volume of the zen ambient sound; it stays under a game's voices.
const ZEN_AMBIENT_VOLUME_PERCENT: u8 = 35;

/// «Gota» layers: the Rocío menu, the watch, the «Streamers» bubble, then
/// the retractable desktop toolbar (or the `debug=goo` demo when enabled).
/// Left Menu (≡) button bit: owned by the overlay while it is supported.
const MENU: u16 = touch_plus_buttons::MENU as u16;
const BUTTON_B: u16 = touch_plus_buttons::B as u16;
const STICK_CLICK: u16 = touch_plus_buttons::THUMBSTICK_CLICK as u16;
const GOO_MENU: usize = 0;
const GOO_WATCH: usize = 1;
const GOO_SIDE: usize = 2;
const GOO_TOOLBAR: usize = 3;
const GOO_DEMO: usize = 3;
/// Automatically collapse Menú B back to Watch B after this many seconds without laser aim.
const WATCH_MENU_IDLE_CLOSE_S: f64 = 3.0;
/// The same for the menu floating free of a bare wrist.
const WATCH_FLOAT_IDLE_CLOSE_S: f64 = 8.0;
/// Right-stick flick that steps through the drops, and its re-arm.
const STICK_STEP: f32 = 0.7;
const STICK_REARM: f32 = 0.3;

/// Panel size in metres (1280×800 px, ~26 px per degree at 1.1 m).
const PANEL_SIZE: [f32; 2] = [1.0, 0.625];
const PANEL_DISTANCE: f32 = 1.1;
/// Panel centre below eye level, so it sits where the gaze rests.
const PANEL_DROP: f32 = 0.12;
const BEAM_WIDTH: f32 = 0.004;
/// Beam length when it misses the panel.
const BEAM_IDLE_LENGTH: f32 = 0.6;
const BEAM_PIXELS: [u32; 2] = [16, 256];
const CURSOR_SIZE: f32 = 0.024;
/// The cursor on the watch, seen from 35 cm instead of 1 m.
const WATCH_CURSOR_SIZE: f32 = 0.01;
const CURSOR_PIXELS: u32 = 64;
/// Cursor offset towards the viewer so it never hides behind the panel.
const CURSOR_LIFT: f32 = 0.002;
const RING_DIAMETER: f32 = 0.08;
/// Ring centre above the right controller's aim origin.
const RING_LIFT: f32 = 0.07;
/// Default in-VR desktop overlay width (metres) and placement.
const VR_DESKTOP_DEFAULT_WIDTH: f32 = 1.4;
const VR_DESKTOP_MIN_WIDTH: f32 = 0.5;
const VR_DESKTOP_MAX_WIDTH: f32 = 3.0;
const VR_DESKTOP_DEFAULT_DISTANCE: f32 = 1.35;
const VR_DESKTOP_DEFAULT_DROP: f32 = 0.08;
const VR_DESKTOP_MIN_DIST: f32 = 0.5;
const VR_DESKTOP_MAX_DIST: f32 = 3.5;
const VR_DESKTOP_MIN_HEAD_DIST: f32 = 0.35;
/// Widest a screen may be per metre from the head (about 77° of view). A big screen brought
/// close wraps around the head and its layer, toolbar and keyboard flicker in and out.
const VR_DESKTOP_MAX_WIDTH_PER_M: f32 = 1.6;

/// The nearest the head may be to a screen `width` metres wide.
fn vr_desktop_min_head_dist(width: f32) -> f32 {
    (width / VR_DESKTOP_MAX_WIDTH_PER_M).max(VR_DESKTOP_MIN_HEAD_DIST)
}
/// Grip hysteresis for grabbing and moving the in-VR desktop screen.
const GRAB_PRESS: f32 = 0.65;
const GRAB_RELEASE: f32 = 0.45;
const GRAB_DISTANCE_SPEED: f32 = 1.2;
const GRAB_RESIZE_SPEED: f32 = 0.9;
const GRAB_ROLL_SPEED: f32 = 1.6;

/// Watch laser trigger: press and release (like the menu laser).
const WATCH_PRESS: f32 = 0.6;
const WATCH_RELEASE: f32 = 0.4;

const ENTRY_MASK_TRIGGER: u8 = 0x01;
const ENTRY_MASK_RIGHT_CLICK: u8 = 0x02;
const ENTRY_MASK_MIDDLE_CLICK: u8 = 0x04;

#[derive(Clone, Copy, Debug)]
struct VrDesktopGrab {
    hand: usize,
    distance: f32,
    /// Grabbed point in screen-local metres (`z = 0` on the screen, `z != 0`
    /// when grabbed via the anchored virtual keyboard).
    local_offset: [f32; 3],
    /// Screen orientation relative to controller aim at grab start (for 6-DOF rotation).
    aim_to_screen_orient: [f32; 4],
    /// Snapshot of free 3D orientation mode when this grab began.
    free_rotate: bool,
    /// Grabbed by a bare hand (thumb to little finger): it only carries the
    /// screen, it never resizes, rolls or pushes it away.
    optical: bool,
}

/// The saved choices as the XR loop takes them.
fn compositor_prefs(
    settings: crate::settings::CompositorSettings,
) -> snail_openxr_client::CompositorPrefs {
    use snail_openxr_client::{CompositorFilter, CompositorPrefs, PanelColorSpace};
    CompositorPrefs {
        stream_sized: settings.stream_sized,
        dither: settings.dither,
        filter: CompositorFilter::ALL
            .get(usize::from(settings.filter))
            .copied()
            .unwrap_or_default(),
        color_space: PanelColorSpace::ALL
            .get(usize::from(settings.color_space))
            .copied()
            .unwrap_or_default(),
    }
}

/// Menu state machine and XR-thread side of the overlay.
pub(crate) struct MenuOverlay {
    timing: HoldTiming,
    hold: HoldGesture,
    /// Right B was held last frame (it only dismisses a ringing alarm now).
    b_was_held: bool,
    /// Desktop mode (right-stick tap): only the screen and keyboard are
    /// visible, VRChat is hidden and the avatar keeps its last valid pose.
    desktop_mode: bool,
    /// The screen was closed when desktop mode started, so leaving closes it.
    desktop_mode_opened_screen: bool,
    zen: zen::Zen,
    zen_state: ZenSync,
    /// A laser rests on the zen bubble (set while pointing, used by `frame_zen`).
    zen_hovered: bool,
    zen_ambient: snail_audio::AmbientPlayer,
    /// The zen scene behind an empty view (starting up, PC desktop only).
    zen_backdrop: zen::Backdrop,
    /// Where the zen scenery stands and how it moves.
    zen_stage: zen::Stage,
    menu_button: MenuButton,
    monitor_pinch: hand_gestures::MonitorPinch,
    /// Synthetic left-hand bits of the space drag (MB-2).
    space_drag: SpaceDragSignal,
    /// Drag was effective last frame (setting on and negotiated).
    space_drag_was_on: bool,
    gate: InputGate,
    pointer: LaserPointer,
    renderer: MenuRenderer,
    open: bool,
    panel_pose: RigidPose,
    panel_generation: Option<ReferenceSpaceGeneration>,
    panel_grab: Option<panel_drag::PanelGrab>,
    /// Where a released menu is still easing to.
    panel_settle: Option<RigidPose>,
    /// In-VR desktop screen overlay toggled by tapping the left Menu button (≡) or the watch.
    vr_desktop_open: bool,
    vr_desktop_pose: RigidPose,
    vr_desktop_size: [f32; 2],
    vr_desktop_generation: Option<ReferenceSpaceGeneration>,
    vr_desktop_session_gen: Option<u64>,
    vr_desktop_grab: Option<VrDesktopGrab>,
    prev_grip_pressed: [bool; 2],
    vr_was_aiming: [bool; 2],
    vr_entry_blocked_mask: [u8; 2],
    last_published_vr_overlay: Option<DesktopOverlayUpdate>,
    last_time_ns: Option<u64>,
    last_pointer: Option<PointerInput>,
    requested_ring: Option<u16>,
    beam: Arc<OverlayImage>,
    cursor: Arc<OverlayImage>,
    opens: u64,
    /// Refresh rate saved in the settings, requested once the runtime has
    /// reported what it supports.
    startup_refresh: Option<f32>,
    /// Last refresh state sent to the menu thread.
    reported_refresh: Option<DisplayRefresh>,
    /// Opens by itself once the headset pose is known.
    open_at_start: bool,
    /// Pairing state, followed to show the request without being asked.
    pairing: Option<PairingHandle>,
    /// Last pairing revision seen by `follow_pairing`.
    pairing_revision: u64,
    /// Last prompt of the pairing state seen, and whether it still waits to
    /// be shown.
    pairing_prompt: u64,
    pairing_pending: bool,
    /// Desktop screen size and shape, handed to the loop every frame.
    desktop_layout: snail_openxr_client::DesktopLayout,
    compositor: snail_openxr_client::CompositorPrefs,
    /// Shared video handoff updated with the runtime's real display refresh rate (`FX-4`).
    video: Option<VideoHandoff>,
    /// Shared desktop handle for forwarding desktop laser pointer events (`POINTER_V1`).
    desktop: Option<DesktopHandle>,
    desktop_left: bool,
    /// `debug=goo`: demo scene on a «Gota» layer (BUB-5).
    goo_demo: Option<goo_demo::GooDemo>,
    /// `debug=meta_body`: records the Meta body (MF-0).
    body_probe: Option<crate::meta_body_probe::MetaBodyProbe>,
    /// The «Arpa» menu's layers; `None` with the previous menu.
    arpa: Option<ArpaLayers>,
    /// The «Rocío» drops (BUB-6).
    rocio: Rocio,
    /// Layout last sent to the menu thread (`true` = Rocío).
    rocio_layout: Option<bool>,
    /// Drop whose screen the menu thread was asked to show.
    shown_bubble: Option<Bubble>,
    atlas: Option<RocioAtlas>,
    /// Uniforms drawn last, reused on the idle frames drawn at half rate.
    goo_uniforms: Option<GooUniforms>,
    goo_frames: u64,
    rocio_primary: bool,
    /// Drop picked with the stick, and whether a flick can step again.
    stick_focus: Option<Bubble>,
    stick_armed: bool,
    stick_click: bool,
    last_rocio_on_lens: bool,
    desktop_right: bool,
    desktop_middle: bool,
    /// Steady clicks on the desktop (plan `LASER_CLICK_HOLD_PLAN.md`) and the
    /// hand it is tracking.
    click: ClickStabilizer,
    click_hand: Option<usize>,
    /// The controller watch (BUB-7) and the thread painting its face.
    watch: Watch,
    watch_face: Option<WatchFaceThread>,
    /// Battery reader kept while the watch is off, for when Settings turn
    /// it on (BUB-8).
    watch_battery: Option<BatterySource>,
    watch_atlas: Option<WatchAtlas>,
    /// VR brightness of Settings (brightness plan): the world, the monitor
    /// and the keyboard; never this menu, the watch or the laser.
    brightness: crate::settings::Brightness,
    passthrough: crate::settings::PassthroughSettings,
    room_mix: room_mix::RoomMix,
    room_available: bool,
    room_windows: bool,
    /// The headset can measure the room with its depth sensor.
    room_depth: bool,
    /// What sleep mode does to it.
    sleep_dim: SleepDim,
    sleep_phase: snail_sleep::SleepPhase,
    sleep_hands: crate::sleep::SleepHands,
    alarm: AlarmShown,
    connected_host_name: Option<String>,
    live_latency_ms: Option<u16>,
    live_perf: watch_face::WatchPerfSnapshot,
    last_latency_sample_s: f64,
    mic_enabled: Option<bool>,
    mic_optimistic: Option<(bool, f64)>,
    /// Appearance picked in Settings (BUB-8), and the wave of each «Gota»
    /// layer towards it, started when its new atlas arrives.
    appearance: Appearance,
    menu_theme: ThemeWave,
    watch_theme: ThemeWave,
    /// Cached watch uniforms `(atlas_revision, uniforms)` reused while settled.
    watch_uniforms: Option<(u64, GooUniforms)>,
    /// The watch laser may press: its trigger was released on the watch.
    watch_armed: bool,
    watch_primary: bool,
    watch_menu_idle_since: Option<f64>,
    watch_bright_dragging: bool,
    watch_bright_last_pct: Option<u8>,
    watch_vol_dragging: bool,
    watch_vol_drag_last_pct: Option<u8>,
    watch_vol_press_y: Option<f32>,
    watch_vol_optimistic: Option<(u8, bool, f64)>,
    watch_vol_last_sent: Option<(u8, f64)>,
    watch_room_dragging: bool,
    watch_room_press_x: Option<f32>,
    watch_room_last_pct: Option<u8>,
    watch_inbox_scroll: f32,
    watch_inbox_gesture: Option<InboxGesture>,
    watch_inbox_swipe_spring: Option<(u32, snail_ui::motion::Spring)>,
    watch_inbox_swipe_haptic_fired: bool,
    /// A bare index finger touching the watch like a phone.
    watch_touch: [finger_touch::FingerTouch; 2],
    /// The hand working the floating menu: either may, the watch's own too.
    watch_hand: Option<usize>,
    /// Virtual keyboard anchored below the virtual desktop screen (`KEYBOARD_V1`).
    keyboard_presence: KeyboardPresence,
    keyboard: keyboard::KeyboardState,
    last_keyboard_visual: Option<keyboard::KeyboardVisualState>,
    last_keyboard_bubble_visual: Option<keyboard::KeyboardBubbleVisualState>,
    bubble_hovered_hand: [bool; 2],
    /// Independent per-hand trigger latches for two-handed typing and bubble taps.
    hand_triggers: [TriggerLatch; 2],
    /// Tracks transitions out of standalone desktop mode into VR apps.
    was_standalone_desktop: bool,
    /// Light smoothing of both lasers while a desktop screen is shown (plan
    /// `LASER_MOUSE_SMOOTHING_PLAN.md`).
    aim_filter: DesktopAimFilter,
    /// The «Streamers» bubble (RFC-0010): clips and the OBS mirror.
    streamers: StreamersUi,
    /// Shared host telemetry, notifications, and OSC chatbox (`OVERLAY_EX_V1`).
    overlay_ex: Option<crate::overlay_ex::OverlayExHandle>,
    /// Persistent / session preferences for the redesigned floating screen & toolbar.
    vr_desktop_anchor: desktop_toolbar::DesktopAnchorMode,
    vr_desktop_anchor_local: RigidPose,
    vr_desktop_free_orient: bool,
    vr_desktop_curved: bool,
    vr_desktop_opacity: u8,
    vr_desktop_locked: bool,
    toolbar_presence: desktop_toolbar::ToolbarPresence,
    toolbar_frame: desktop_toolbar::ToolbarPresenceFrame,
    toolbar_atlas: Option<render::ToolbarAtlas>,
    last_toolbar_atlas_state: Option<desktop_toolbar::ToolbarAtlasState>,
    toolbar_uniforms: Option<((u64, u8, u8, u8), GooUniforms)>,
    last_toolbar_state: Option<desktop_toolbar::ToolbarState>,
    toolbar_hovered: [Option<desktop_toolbar::ToolbarHover>; 2],
    toolbar_pressed: [Option<desktop_toolbar::ToolbarAction>; 2],
    /// Workspace dock beside the screen (`WORKSPACES_V1`).
    dock: workspace_dock::DockPresence,
    dock_frame: workspace_dock::DockFrame,
    /// Where the dock hangs this frame; `None` without a desktop screen.
    dock_placement: Option<workspace_dock::DockPlacement>,
    /// Card under each hand's laser last frame (for the sticky hit test).
    dock_hovered: [Option<u16>; 2],
    dock_painted: Option<workspace_dock::DockPaint>,
    dock_stepped_at: f64,
    toolbar_dragging_opacity: [bool; 2],
    toolbar_opacity_last_pct: [Option<u8>; 2],
    toast_ctrl: toast::ToastController,
    last_toast_rev: u64,
    toast_waiting_image: bool,
    share_vrc_sent_until: f64,
    ui_language: snail_ui::Language,
    /// Glass look in use: the setting, but only while there is something to
    /// blur behind the panels; otherwise they keep their solid look.
    glass_blur: bool,
    /// «Desenfoque de cristal» setting.
    glass_blur_setting: bool,
    /// Debounced `OverlayFrameInput::glass_blur_source`.
    glass_source: bool,
    /// When the raw source flag last disagreed with `glass_source`.
    glass_source_flip_s: Option<f64>,
    reduce_motion: bool,
    menu_haptics: bool,
    /// «Dock de workspaces» in Desktop (WS-3).
    workspace_dock_enabled: bool,
    panel_presence: snail_ui::motion::Spring,
    last_now_s: f64,
    last_blur_gpu_us: u32,
    last_blur_gpu_sent_s: f64,
}

const PANEL_OPEN_SPRING: snail_ui::motion::SpringParams =
    snail_ui::motion::SpringParams::new(3.4, 1.0);
const PANEL_CLOSE_SPRING: snail_ui::motion::SpringParams =
    snail_ui::motion::SpringParams::new(4.6, 1.0);
const PANEL_REDUCE_SPRING: snail_ui::motion::SpringParams =
    snail_ui::motion::SpringParams::new(6.8, 1.0);

/// How often the controllers call while the alarm rings.
const ALARM_PULSE_EVERY_S: f64 = 1.2;

/// The ringing alarm on the XR thread.
#[derive(Clone, Copy, Debug, Default)]
struct AlarmShown {
    ringing: bool,
    /// Not in front of the user yet.
    pending: bool,
    /// The menu was closed: it closes again with the alarm.
    opened_menu: bool,
    next_pulse: f64,
}

/// Brightness while sleep mode runs. The menu thread sends whole percents a
/// few times per second; here they become a smooth ramp.
#[derive(Clone, Copy, Debug, Default)]
struct SleepDim {
    target: Option<f32>,
    shown: Option<f32>,
}

impl SleepDim {
    /// Seconds to cover two thirds of a step.
    const TAU: f32 = 0.35;

    /// Percent to show now; `own` is the one the user set.
    fn advance(&mut self, own: f32, dt: f32) -> f32 {
        if self.target.is_none() && self.shown.is_none() {
            return own;
        }
        let target = self.target.unwrap_or(own);
        let from = self.shown.unwrap_or(own);
        let shown = from + (target - from) * (1.0 - (-dt.max(0.0) / Self::TAU).exp());
        let arrived = self.target.is_none() && (shown - own).abs() < 0.2;
        self.shown = (!arrived).then_some(shown);
        if arrived {
            own
        } else {
            shown
        }
    }
}

/// XR-thread side of the «Arpa» menu (plan `ARPA_MENU_PLAN.md`, §4).
struct ArpaLayers {
    stage: arpa::stage::Stage,
    strokes: arpa::strokes::Strokes,
    /// Where the head was when the panel was placed.
    eye: geometry::Vec3,
    /// Buttons held in the last frame: `A` or `X`, and the left stick.
    undo_held: bool,
    stick_held: bool,
}

#[derive(Clone, Copy, Debug)]
enum InboxGesture {
    Pending {
        start_x: f32,
        start_y: f32,
        start_scroll: f32,
        row_id: Option<u32>,
    },
    Scrolling {
        start_y: f32,
        start_scroll: f32,
    },
    Swiping {
        row_id: u32,
        start_x: f32,
        offset_x: f32,
    },
}

/// XR-thread state of the «Streamers» bubble and its link to the PC.
struct StreamersUi {
    /// The side drops (Streamers, Tracking) and their shared layer.
    bubble: SideBubbles,
    /// The «Tracking» drop's state.
    tracking: tracking::TrackingUi,
    face: Option<SideFaceThread>,
    atlas: Option<SideAtlas>,
    theme: ThemeWave,
    uniforms: Option<(u64, GooUniforms)>,
    goo_frames: u64,
    language: snail_ui::Language,
    remote: Option<crate::remote_settings::RemoteSettingsHandle>,
    seen_session_generation: u64,
    /// Remote revision last read, and what it said.
    seen_revision: u64,
    server: Option<StreamersValues>,
    codecs: u8,
    status: StatusView,
    available: bool,
    settings_available: bool,
    /// Values changed here and not yet confirmed by a snapshot.
    local: Option<StreamersValues>,
    last_update_request: Option<u32>,
    /// Changes waiting for the settings channel (one update at a time).
    queued: Vec<snail_protocol::SettingEntry>,
    save: SaveView,
    /// Request number of the save started here.
    save_request: Option<u32>,
    save_done_at: Option<f64>,
    hover: Option<Control>,
    help: bool,
    armed: bool,
    primary: bool,
    /// Hand and slider stop dragged with the trigger held, sent on release.
    dragging: Option<(usize, u8)>,
    shown: bool,
    /// Space drag switch (Quest-local setting, saved by the render thread).
    space_drag: bool,
    /// The session negotiated `SPACE_DRAG_V1`.
    space_drag_session: bool,
    /// The switch was flipped here and the setting still has to be saved.
    space_drag_changed: Option<bool>,
}

impl StreamersUi {
    fn new(
        remote: Option<crate::remote_settings::RemoteSettingsHandle>,
        appearance: Appearance,
        reduce_motion: bool,
        language: snail_ui::Language,
    ) -> Self {
        let face = remote.as_ref().and_then(|_| match SideFaceThread::spawn() {
            Ok(thread) => Some(thread),
            Err(error) => {
                log::error!("SnailXR streamers bubble disabled: {error}");
                None
            }
        });
        Self {
            bubble: SideBubbles::new(reduce_motion),
            tracking: tracking::TrackingUi::default(),
            face,
            atlas: None,
            theme: ThemeWave::new(appearance),
            uniforms: None,
            goo_frames: 0,
            language,
            remote,
            seen_session_generation: 0,
            seen_revision: u64::MAX,
            server: None,
            codecs: snail_protocol::ClipCodec::H264.bit(),
            status: StatusView::default(),
            available: false,
            settings_available: false,
            local: None,
            last_update_request: None,
            queued: Vec::new(),
            save: SaveView::Idle,
            save_request: None,
            save_done_at: None,
            hover: None,
            help: false,
            armed: false,
            primary: false,
            dragging: None,
            shown: false,
            space_drag: false,
            space_drag_session: false,
            space_drag_changed: None,
        }
    }

    /// Values shown: local edits over the PC's.
    fn values(&self) -> Option<StreamersValues> {
        self.local.or(self.server)
    }
}

/// What the «Streamers» bubble did this frame.
#[derive(Clone, Debug, Default)]
struct StreamersOutcome {
    /// Hand whose laser is on the bubble.
    claimed: Option<usize>,
    quad: Option<GooQuad>,
    beam: Option<OverlayQuad>,
    cursor: Option<OverlayQuad>,
}

/// Anchored keyboard and bubble poses computed from the current desktop screen.
#[derive(Clone, Copy, Debug)]
struct KeyboardAnchor {
    kbd_pose: RigidPose,
    kbd_size: [f32; 2],
    bubble_pose: RigidPose,
    bubble_diameter: f32,
}

impl KeyboardAnchor {
    fn below_desktop(shape: DesktopShape) -> Self {
        let (kbd_pose, kbd_size) =
            geometry::keyboard_below_desktop(shape, keyboard::KEYBOARD_ASPECT);
        let (bubble_pose, bubble_diameter) = geometry::keyboard_bubble_below_desktop(shape);
        Self {
            kbd_pose,
            kbd_size,
            bubble_pose,
            bubble_diameter,
        }
    }

    fn below_quad(pose: RigidPose, size: [f32; 2]) -> Self {
        let (kbd_pose, kbd_size) =
            geometry::keyboard_below_quad(pose, size, keyboard::KEYBOARD_ASPECT);
        let (bubble_pose, bubble_diameter) = geometry::keyboard_bubble_below_quad(pose, size);
        Self {
            kbd_pose,
            kbd_size,
            bubble_pose,
            bubble_diameter,
        }
    }

    fn rendered_keyboard(
        &self,
        k: keyboard_presence::KeyboardVisualTransform,
    ) -> (RigidPose, [f32; 2]) {
        let position =
            geometry::lerp_vec3(self.kbd_pose.position, self.bubble_pose.position, k.slide);
        (
            RigidPose {
                position,
                orientation: self.kbd_pose.orientation,
            },
            [self.kbd_size[0] * k.scale[0], self.kbd_size[1] * k.scale[1]],
        )
    }

    fn rendered_bubble(
        &self,
        b: keyboard_presence::BubbleVisualTransform,
    ) -> (RigidPose, [f32; 2], [f32; 2]) {
        let offset_world = geometry::rotate(
            self.bubble_pose.orientation,
            [b.float_offset[0], b.float_offset[1], 0.0],
        );
        let pose = RigidPose {
            position: geometry::add(self.bubble_pose.position, offset_world),
            orientation: self.bubble_pose.orientation,
        };
        let orb_m = (self.bubble_diameter * b.scale).max(1e-3);
        let px_to_m = orb_m / keyboard::KEYBOARD_BUBBLE_ORB_PX;
        let quad_size = [
            keyboard::KEYBOARD_BUBBLE_WIDTH as f32 * px_to_m,
            keyboard::KEYBOARD_BUBBLE_HEIGHT as f32 * px_to_m,
        ];
        let t = b.hover_morph.clamp(0.0, 1.0);
        let w_px = keyboard::KEYBOARD_BUBBLE_ORB_PX
            + (keyboard::KEYBOARD_BUBBLE_PILL_W_PX - keyboard::KEYBOARD_BUBBLE_ORB_PX) * t;
        let h_px = keyboard::KEYBOARD_BUBBLE_ORB_PX
            + (keyboard::KEYBOARD_BUBBLE_PILL_H_PX - keyboard::KEYBOARD_BUBBLE_ORB_PX) * t;
        let pad = if b.hovered { 0.012 } else { 0.0 };
        let hit_size = [w_px * px_to_m + pad, h_px * px_to_m + pad];
        (pose, quad_size, hit_size)
    }
}

/// Per-hand raycast target in standalone desktop or in-VR desktop overlay mode.
#[derive(Clone, Copy, Debug)]
enum DesktopTarget {
    Bubble(geometry::QuadHit),
    Keyboard {
        hit: geometry::QuadHit,
        pixel: [f32; 2],
    },
    Toolbar {
        hit: geometry::QuadHit,
        pixel: [f32; 2],
    },
    /// The workspace dock beside the screen.
    Dock {
        hit: geometry::QuadHit,
        pixel: [f32; 2],
    },
    Screen(geometry::DesktopHit),
    /// The zen-mode bubble beside the screen.
    Zen(geometry::QuadHit),
    Nothing,
}

impl DesktopTarget {
    fn is_keyboard_or_bubble(self) -> bool {
        matches!(
            self,
            Self::Bubble(_)
                | Self::Zen(_)
                | Self::Keyboard { .. }
                | Self::Toolbar { .. }
                | Self::Dock { .. }
        )
    }

    fn is_any_hit(self) -> bool {
        !matches!(self, Self::Nothing)
    }

    fn grab_hit(self) -> Option<(f32, geometry::Vec3)> {
        match self {
            Self::Bubble(h) | Self::Keyboard { hit: h, .. } => Some((h.distance, h.point)),
            Self::Screen(h) => Some((h.distance, h.point)),
            Self::Toolbar { .. } | Self::Dock { .. } | Self::Zen(_) | Self::Nothing => None,
        }
    }
}

/// What the menu thread and the PC were last told about zen mode, so that
/// each is told only when it changes.
#[derive(Default)]
struct ZenSync {
    scene: Option<crate::settings::ZenScene>,
    bubble: Option<zen_art::BubbleState>,
    rest: bool,
    ambient: Option<snail_audio::AmbientKind>,
    saved_scene: Option<crate::settings::ZenScene>,
}

/// What the watch did this frame.
#[derive(Clone, Copy, Debug, Default)]
struct WatchOutcome {
    /// Hand whose laser is on the watch: the menu and desktop lasers ignore
    /// it and its trigger does not reach the game.
    claimed: Option<usize>,
    /// The Monitor drop (or Dashboard Desktop toggle) was pressed.
    monitor: bool,
    /// The Clip drop was pressed (RFC-0010 R8).
    clip: bool,
    /// Dashboard Quick Actions.
    keyboard: bool,
    mic_toggle: bool,
    menu: bool,
    brightness_set: Option<u8>,
    brightness_commit: bool,
    room_mix_set: Option<u8>,
    room_mix_commit: bool,
    /// The watch layer, composed after the menu (it is closer).
    quad: Option<GooQuad>,
}

impl WatchOutcome {
    fn gates(self) -> [HandGate; 2] {
        [LEFT, RIGHT].map(|hand| {
            if self.claimed == Some(hand) {
                HandGate::Trigger
            } else {
                HandGate::Open
            }
        })
    }
}

impl MenuOverlay {
    pub(crate) fn new(mut setup: MenuSetup) -> std::io::Result<Self> {
        let watch_settings = setup.settings.watch;
        let appearance = render::shown_appearance(&setup.settings);
        let arpa = match setup.settings.menu {
            crate::settings::MenuKind::Arpa => Some(ArpaLayers {
                stage: arpa::stage::Stage::new(setup.settings.reduce_motion),
                strokes: arpa::strokes::Strokes::spawn(appearance)?,
                eye: [0.0; 3],
                undo_held: false,
                stick_held: false,
            }),
            crate::settings::MenuKind::Rocio => None,
        };
        let mut watch_battery = setup.battery.take();
        let watch_face = if watch_settings.mode == crate::settings::WatchMode::Off {
            None
        } else {
            spawn_watch_face(appearance, watch_settings.clock, watch_battery.take())
        };
        let timing = HoldTiming::with_threshold(setup.settings.menu_hold.nanos());
        let startup_refresh = setup.settings.refresh_hz.map(f32::from);
        let open_at_start = setup.open_at_start;
        let pairing = setup.links.as_ref().and_then(|links| links.pairing.clone());
        let desktop_layout = setup.settings.desktop.layout();
        let compositor = compositor_prefs(setup.settings.compositor);
        let video = setup.links.as_ref().and_then(|links| links.video.clone());
        let desktop = setup.links.as_ref().and_then(|links| links.desktop.clone());
        let overlay_ex = setup
            .links
            .as_ref()
            .and_then(|links| links.overlay_ex.clone());
        let ui_language = match setup.settings.language {
            crate::settings::Language::Spanish => snail_ui::Language::Spanish,
            crate::settings::Language::English => snail_ui::Language::English,
        };
        let mut streamers = StreamersUi::new(
            setup.links.as_ref().map(|links| links.remote.clone()),
            appearance,
            setup.settings.reduce_motion,
            ui_language,
        );
        streamers.space_drag = setup.settings.space_drag;
        let goo_demo = setup.settings.debug.goo.then(goo_demo::GooDemo::new);
        let body_probe = setup
            .settings
            .debug
            .meta_body
            .then(|| crate::meta_body_probe::MetaBodyProbe::start(setup.settings_dir.as_deref()?))
            .flatten();
        if let (Some(_), Some(video)) = (&body_probe, &video) {
            video.meta_body().force();
        }
        let mut rocio = Rocio::new(Bubble::Pc);
        rocio.set_reduce_motion(setup.settings.reduce_motion);
        let mut keyboard_presence = KeyboardPresence::new();
        keyboard_presence.set_reduce_motion(setup.settings.reduce_motion);
        let glass_blur = setup.settings.glass_blur;
        let reduce_motion = setup.settings.reduce_motion;
        let menu_haptics = setup.settings.menu_haptics;
        let workspace_dock_enabled = setup.settings.workspace_dock;
        let mut keyboard = keyboard::KeyboardState::new();
        keyboard.set_keyboard_layout(setup.settings.keyboard_layout);
        keyboard.set_dwell_delay_ms(setup.settings.keyboard_dwell_ms);
        keyboard.set_dwell_enabled(setup.settings.keyboard_dwell);
        keyboard.set_ui_language(ui_language);
        // Glass surfaces start solid; `sync_glass_look` switches them once
        // there is something to blur.
        keyboard.set_glass_blur(false);
        if let Some(face) = &watch_face {
            face.set_glass_blur(false);
        }
        let brightness = setup.settings.brightness;
        let vr_desktop_opacity = setup.settings.vr_desktop_opacity.clamp(25, 100);
        let vr_desktop_curved = setup.settings.vr_desktop_curved;
        let vr_desktop_locked = setup.settings.vr_desktop_locked;
        let mut toolbar_presence = desktop_toolbar::ToolbarPresence::new();
        toolbar_presence.set_reduce_motion(setup.settings.reduce_motion);
        let mut dock = workspace_dock::DockPresence::new();
        dock.set_reduce_motion(setup.settings.reduce_motion);
        let mut watch = Watch::new(watch_settings);
        watch.set_reduce_motion(setup.settings.reduce_motion);
        let mut menu_theme = ThemeWave::new(appearance);
        menu_theme.set_reduce_motion(setup.settings.reduce_motion);
        let mut watch_theme = ThemeWave::new(appearance);
        watch_theme.set_reduce_motion(setup.settings.reduce_motion);
        Ok(Self {
            timing,
            hold: HoldGesture::default(),
            b_was_held: false,
            desktop_mode: false,
            desktop_mode_opened_screen: false,
            zen: zen::Zen::new(setup.settings.zen.scene, setup.settings.zen.ambient),
            passthrough: setup.settings.passthrough,
            room_mix: room_mix::RoomMix::default(),
            room_available: false,
            room_windows: false,
            room_depth: false,
            zen_state: ZenSync {
                saved_scene: Some(setup.settings.zen.scene),
                ..ZenSync::default()
            },
            zen_hovered: false,
            zen_ambient: snail_audio::AmbientPlayer::default(),
            zen_backdrop: zen::Backdrop::default(),
            zen_stage: zen::Stage::new(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0x5EED, |elapsed| elapsed.subsec_nanos()),
            ),
            menu_button: MenuButton::new(false),
            monitor_pinch: hand_gestures::MonitorPinch::default(),
            space_drag: SpaceDragSignal::default(),
            space_drag_was_on: false,
            gate: InputGate::default(),
            pointer: LaserPointer::default(),
            renderer: MenuRenderer::spawn(setup)?,
            open: false,
            panel_pose: RigidPose::IDENTITY,
            panel_generation: None,
            panel_grab: None,
            panel_settle: None,
            vr_desktop_open: false,
            vr_desktop_pose: RigidPose::IDENTITY,
            vr_desktop_size: [
                VR_DESKTOP_DEFAULT_WIDTH,
                VR_DESKTOP_DEFAULT_WIDTH * 9.0 / 16.0,
            ],
            vr_desktop_generation: None,
            vr_desktop_session_gen: None,
            vr_desktop_grab: None,
            prev_grip_pressed: [false; 2],
            vr_was_aiming: [false; 2],
            vr_entry_blocked_mask: [0; 2],
            last_published_vr_overlay: None,
            last_time_ns: None,
            last_pointer: None,
            requested_ring: None,
            beam: Arc::new(beam_image()),
            cursor: Arc::new(cursor_image()),
            opens: 0,
            startup_refresh,
            reported_refresh: None,
            open_at_start,
            pairing,
            pairing_revision: 0,
            pairing_prompt: 0,
            pairing_pending: false,
            desktop_layout,
            compositor,
            video,
            desktop,
            desktop_left: false,
            goo_demo,
            body_probe,
            arpa,
            rocio,
            rocio_layout: None,
            shown_bubble: None,
            atlas: None,
            goo_uniforms: None,
            goo_frames: 0,
            rocio_primary: false,
            stick_focus: None,
            stick_armed: false,
            stick_click: false,
            last_rocio_on_lens: false,
            desktop_right: false,
            desktop_middle: false,
            click: ClickStabilizer::default(),
            click_hand: None,
            watch,
            watch_face,
            watch_battery,
            watch_atlas: None,
            brightness,
            sleep_dim: SleepDim::default(),
            sleep_phase: snail_sleep::SleepPhase::Awake,
            sleep_hands: crate::sleep::SleepHands::default(),
            alarm: AlarmShown::default(),
            connected_host_name: None,
            live_latency_ms: None,
            live_perf: watch_face::WatchPerfSnapshot::default(),
            last_latency_sample_s: f64::NEG_INFINITY,
            mic_enabled: None,
            mic_optimistic: None,
            appearance,
            menu_theme,
            watch_theme,
            watch_uniforms: None,
            watch_armed: false,
            watch_primary: false,
            watch_menu_idle_since: None,
            watch_bright_dragging: false,
            watch_bright_last_pct: None,
            watch_vol_dragging: false,
            watch_vol_drag_last_pct: None,
            watch_vol_press_y: None,
            watch_vol_optimistic: None,
            watch_vol_last_sent: None,
            watch_room_dragging: false,
            watch_room_press_x: None,
            watch_room_last_pct: None,
            watch_inbox_scroll: 0.0,
            watch_inbox_gesture: None,
            watch_inbox_swipe_spring: None,
            watch_inbox_swipe_haptic_fired: false,
            watch_touch: Default::default(),
            watch_hand: None,
            keyboard_presence,
            keyboard,
            last_keyboard_visual: None,
            last_keyboard_bubble_visual: None,
            bubble_hovered_hand: [false; 2],
            hand_triggers: [TriggerLatch::default(); 2],
            was_standalone_desktop: false,
            aim_filter: DesktopAimFilter::default(),
            streamers,
            overlay_ex,
            vr_desktop_anchor: desktop_toolbar::DesktopAnchorMode::World,
            vr_desktop_anchor_local: RigidPose::IDENTITY,
            vr_desktop_free_orient: false,
            vr_desktop_curved,
            vr_desktop_opacity,
            vr_desktop_locked,
            dock,
            dock_frame: workspace_dock::DockFrame::HIDDEN,
            dock_placement: None,
            dock_hovered: [None; 2],
            dock_painted: None,
            dock_stepped_at: 0.0,
            toolbar_presence,
            toolbar_frame: desktop_toolbar::ToolbarPresenceFrame {
                reveal: 1.0,
                anchor: 0.0,
                screen: 0.0,
                reveal_step: 16,
                anchor_step: 0,
                screen_step: 0,
                visible: true,
                accepts_input: true,
            },
            toolbar_atlas: None,
            last_toolbar_atlas_state: None,
            toolbar_uniforms: None,
            last_toolbar_state: None,
            toolbar_hovered: [None; 2],
            toolbar_pressed: [None; 2],
            toolbar_dragging_opacity: [false; 2],
            toolbar_opacity_last_pct: [None; 2],
            toast_ctrl: toast::ToastController::default(),
            last_toast_rev: 0,
            toast_waiting_image: false,
            share_vrc_sent_until: f64::NEG_INFINITY,
            ui_language,
            // Solid until the first frame says there is a source.
            glass_blur: false,
            glass_blur_setting: glass_blur,
            glass_source: false,
            glass_source_flip_s: None,
            reduce_motion,
            menu_haptics,
            workspace_dock_enabled,
            panel_presence: snail_ui::motion::Spring::at_rest(PANEL_OPEN_SPRING, 0.0),
            last_now_s: 0.0,
            last_blur_gpu_us: 0,
            last_blur_gpu_sent_s: f64::NEG_INFINITY,
        })
    }

    /// The controller watch: visibility, the other hand's laser on it and
    /// its scene (plan §5).
    fn frame_watch(
        &mut self,
        input: &OverlayFrameInput,
        dt: f32,
        output: &mut OverlayFrameOutput,
    ) -> WatchOutcome {
        let now = seconds(input);
        let seen_revision = self
            .watch_atlas
            .as_ref()
            .map_or(0, |atlas| atlas.image.revision);
        if let Some(atlas) = self
            .watch_face
            .as_ref()
            .and_then(|thread| thread.latest_since(seen_revision))
        {
            if self.watch_atlas.is_some() && self.watch.drawn(now) {
                self.watch_theme.follow(atlas.appearance, now);
            } else {
                self.watch_theme = ThemeWave::new(atlas.appearance);
                self.watch_theme.set_reduce_motion(self.reduce_motion);
            }
            self.watch_atlas = Some(atlas);
            self.watch_uniforms = None;
        }
        // The «Clip» drop follows the PC's clips (RFC-0010 R8).
        self.refresh_streamers(now);
        if self.mic_optimistic.is_some_and(|(_, until)| now >= until) {
            self.mic_optimistic = None;
        }
        if now - self.last_latency_sample_s >= 1.0 {
            self.last_latency_sample_s = now;
            if let (Some(face), Some(ex)) = (&self.watch_face, &self.overlay_ex) {
                let bat = face
                    .latest_battery()
                    .map(|b| (b.percent().min(100) as u8, b.charging));
                ex.set_headset_battery(bat);
            }
            let refresh_hz = input.display_refresh.current_hz.round().clamp(0.0, 240.0) as u16;
            if let Some(video) = self.video.as_ref() {
                let geom = video.negotiated_geometry();
                if let Some((w, h)) = geom {
                    let rep = video.report();
                    self.live_latency_ms = rep.e2e_latency.pose_age_at_present.map(|summary| {
                        (summary.p50_ns as f32 / 1e6).round().clamp(0.0, 9999.0) as u16
                    });
                    let stages = rep.e2e_latency.stage_latencies_ms();
                    let ms_to_tenths = |ms: Option<f32>| {
                        ms.filter(|v| v.is_finite() && *v >= 0.0)
                            .map(|v| (v * 10.0).round().clamp(0.0, f32::from(u16::MAX - 1)) as u16)
                    };
                    self.live_perf = watch_face::WatchPerfSnapshot {
                        refresh_hz,
                        wifi_rtt_ms_tenths: ms_to_tenths(stages.network_rtt_ms),
                        decode_ms_tenths: ms_to_tenths(stages.decode_ms),
                        dropped_frames: u32::try_from(rep.presentation_late_drops)
                            .unwrap_or(u32::MAX),
                        resolution: Some((
                            u16::try_from(w).unwrap_or(u16::MAX),
                            u16::try_from(h).unwrap_or(u16::MAX),
                        )),
                    };
                } else {
                    self.live_latency_ms = None;
                    self.live_perf = watch_face::WatchPerfSnapshot {
                        refresh_hz,
                        ..watch_face::WatchPerfSnapshot::default()
                    };
                }
            } else {
                self.live_latency_ms = None;
                self.live_perf = watch_face::WatchPerfSnapshot {
                    refresh_hz,
                    ..watch_face::WatchPerfSnapshot::default()
                };
            }
        }
        let expanded_inbox = if self.watch.is_expanded() {
            self.overlay_ex
                .as_ref()
                .map(|ex| ex.inbox())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let max_inbox_scroll = watch_face::inbox_max_scroll(expanded_inbox.len());
        self.watch_inbox_scroll = self.watch_inbox_scroll.clamp(0.0, max_inbox_scroll);
        if let Some((_, spring)) = self.watch_inbox_swipe_spring {
            if self.reduce_motion || spring.is_settled(now, 0.5) {
                self.watch_inbox_swipe_spring = None;
            }
        }
        let active_inbox_swipe = match self.watch_inbox_gesture {
            Some(InboxGesture::Swiping {
                row_id, offset_x, ..
            }) => {
                self.watch_inbox_swipe_spring = None;
                Some((row_id, offset_x.round() as i16))
            }
            _ => self.watch_inbox_swipe_spring.map(|(row_id, spring)| {
                let x = spring.value(now);
                (row_id, x.round() as i16)
            }),
        };
        // The room bubble, only on a headset that has passthrough.
        let room = self.room_available.then(|| self.room_mix.is_on());
        self.watch.set_room(room, now);
        if let Some(face) = &self.watch_face {
            face.set_room(room.map(|on| watch_face::RoomBadge {
                on,
                mix_percent: if self.passthrough.mode == crate::settings::RoomMode::Wireframe {
                    self.passthrough.wireframe_edge_percent
                } else {
                    self.passthrough.mix_percent
                },
                window: self.room_windows
                    && self.passthrough.mode == crate::settings::RoomMode::Window,
            }));
            let ui = &self.streamers;
            let clips_on = ui.available && ui.values().is_some_and(|values| values.clips);
            face.set_clip(clips_on.then_some(watch_face::ClipBadge {
                recording: ui.status.recording,
                saving: ui.save == SaveView::Saving,
            }));
            let telemetry = self
                .overlay_ex
                .as_ref()
                .map(|ex| ex.telemetry())
                .unwrap_or_default();
            let unread = self.overlay_ex.as_ref().map_or(0, |ex| ex.unread_count());
            let volume_override = self
                .watch_vol_optimistic
                .filter(|(_, _, until)| now < *until)
                .map(|(pct, muted, _)| (pct, muted));
            let mic_effective = self
                .mic_optimistic
                .filter(|(_, until)| now < *until)
                .map(|(v, _)| v)
                .or(self.mic_enabled);
            let sleep_active = matches!(
                self.sleep_phase,
                snail_sleep::SleepPhase::FadingIn
                    | snail_sleep::SleepPhase::Asleep
                    | snail_sleep::SleepPhase::Ringing
            );
            let pressed_watch_drop = self.watch_primary.then(|| self.watch.hovered()).flatten();
            let pressed_action = self
                .watch_primary
                .then(|| self.watch.hovered_action())
                .flatten();
            face.set_overlay_ex(
                self.watch.config().layout,
                self.ui_language,
                self.watch.is_expanded(),
                self.watch.is_inbox_open(),
                self.vr_desktop_open,
                self.keyboard_presence.is_showing_or_shown(),
                self.open,
                self.watch.is_perf_open(),
                (self.watch.perf_progress(now) * 12.0)
                    .round()
                    .clamp(0.0, 12.0) as u8,
                mic_effective,
                sleep_active,
                self.connected_host_name.clone(),
                self.live_latency_ms,
                now < self.share_vrc_sent_until,
                self.brightness.percent().round() as u8,
                volume_override,
                self.watch.hovered(),
                pressed_watch_drop,
                telemetry,
                expanded_inbox.clone(),
                unread,
                self.watch_inbox_scroll.round() as i16,
                active_inbox_swipe,
                self.watch.hovered_action(),
                pressed_action,
            );
            face.set_perf(self.watch.is_perf_pinned(), self.live_perf);
        }
        let config = self.watch.config();
        // A bare hand wears the watch on its real wrist; a controller on its aim.
        let wrist_anchor = match input.optical_hands[config.hand.index()] {
            Some(hand) => Some(self.watch.anchor_from_wrist(RigidPose {
                position: hand.wrist_position,
                orientation: hand.wrist_orientation,
            })),
            None => input.aim[config.hand.index()].or(input.grip[config.hand.index()]),
        }
        .filter(|_| input.focused);
        let head = input.head.filter(|_| input.focused);
        self.watch.update(wrist_anchor, head, self.open, now);
        let mut outcome = WatchOutcome::default();
        let on_wrist = wrist_anchor
            .zip(head)
            .and_then(|(wrist, head)| self.watch.place(wrist, head));
        // Opened on a bare wrist, its menu floats free by the arm.
        let bare_wrist = input.optical_hands[config.hand.index()].is_some();
        let placed = self.watch.follow(on_wrist, head, bare_wrist, now);
        let (Some(atlas), Some(frame), true) = (&self.watch_atlas, placed, input.goo_available)
        else {
            self.watch.set_hovered(None, now);
            self.watch.set_hovered_action(None, now);
            self.watch.update_volume_hover(false, false, now);
            self.watch_armed = false;
            self.watch_primary = false;
            self.watch_menu_idle_since = None;
            self.watch_bright_dragging = false;
            self.watch_vol_dragging = false;
            self.watch_vol_press_y = None;
            self.watch_room_dragging = false;
            self.watch_room_press_x = None;
            self.watch_room_last_pct = None;
            self.watch_inbox_gesture = None;
            self.watch_inbox_swipe_spring = None;
            self.watch_inbox_swipe_haptic_fired = false;
            self.watch_uniforms = None;
            self.watch_touch = Default::default();
            self.watch_hand = None;
            return outcome;
        };
        if !self.watch.drawn(now) {
            self.watch.set_hovered_action(None, now);
            self.watch.update_volume_hover(false, false, now);
            self.watch_armed = false;
            self.watch_primary = false;
            self.watch_menu_idle_since = None;
            self.watch_bright_dragging = false;
            self.watch_vol_dragging = false;
            self.watch_vol_press_y = None;
            self.watch_room_dragging = false;
            self.watch_room_press_x = None;
            self.watch_room_last_pct = None;
            self.watch_inbox_gesture = None;
            self.watch_inbox_swipe_spring = None;
            self.watch_inbox_swipe_haptic_fired = false;
            self.watch_uniforms = None;
            self.watch_touch = Default::default();
            self.watch_hand = None;
            return outcome;
        }

        let quad_size = self.watch.quad_size();
        let afloat = self.watch.is_afloat();
        // A bare hand touches the watch with its index finger, like a phone:
        // the fingertip becomes the laser and reaching the face the trigger.
        // On the wrist only the other hand can; floating free by the arm,
        // either hand works it, by touch or by its ray and pinch.
        let mut touches = [None; 2];
        for hand in [LEFT, RIGHT] {
            let finger = input.optical_hands[hand]
                .filter(|_| input.focused && (afloat || hand == config.hand.laser()));
            touches[hand] = self.watch_touch[hand].update(
                finger.as_ref().and_then(finger_touch::index_tip),
                frame.layer_pose,
                quad_size,
            );
        }
        let laser = if afloat {
            let rays = |hand: usize| {
                input.aim[hand]
                    .filter(|_| input.focused)
                    .is_some_and(|aim| {
                        let direction = geometry::rotate(aim.orientation, [0.0, 0.0, -1.0]);
                        geometry::ray_hit_quad(aim.position, direction, frame.layer_pose, quad_size)
                            .is_some_and(|hit| hit.inside)
                    })
            };
            let keep = self.watch_hand.filter(|_| self.watch_primary);
            let hand = keep
                .or_else(|| [LEFT, RIGHT].into_iter().find(|&h| touches[h].is_some()))
                .or_else(|| self.watch_hand.filter(|&h| rays(h)))
                .or_else(|| {
                    [config.hand.laser(), config.hand.index()]
                        .into_iter()
                        .find(|&h| rays(h))
                })
                .unwrap_or(config.hand.laser());
            if self.watch_hand.is_some_and(|h| h != hand) {
                // Changing hands drops what the old one held.
                self.watch_armed = false;
                self.watch_primary = false;
            }
            self.watch_hand = Some(hand);
            hand
        } else {
            if self
                .watch_hand
                .take()
                .is_some_and(|h| h != config.hand.laser())
            {
                self.watch_armed = false;
                self.watch_primary = false;
            }
            config.hand.laser()
        };
        let finger = input.optical_hands[laser].filter(|_| input.focused);
        let touch = touches[laser];
        // Floating ~0.6 m away the menu is out of reach of most fingers: the
        // hand's own ray and pinch work it, unless the fingertip reaches it.
        let touching = finger.is_some() && (touch.is_some() || !afloat);
        let (trigger, aim) = if touching {
            (
                touch.map_or(0.0, |touch| touch.trigger),
                touch.map(|touch| touch.aim),
            )
        } else {
            (
                input.inputs[laser].map_or(0.0, |input| input.trigger),
                input.aim[laser].filter(|_| input.focused),
            )
        };
        let thumb_y = input.inputs[laser].map_or(0.0, |input| input.thumbstick[1]);
        let watch_has_media = !self.watch.is_expanded()
            && self
                .overlay_ex
                .as_ref()
                .is_some_and(|ex| ex.telemetry().has_media());
        let hit = aim.and_then(|aim| {
            let direction = geometry::rotate(aim.orientation, [0.0, 0.0, -1.0]);
            let hit = geometry::ray_hit_quad(aim.position, direction, frame.layer_pose, quad_size)
                .filter(|hit| hit.inside)?;
            if self.watch.is_expanded() {
                let action = self.watch.dashboard_target(hit.local, now);
                let active_gesture = self.watch_bright_dragging
                    || self.watch_vol_dragging
                    || self.watch_room_dragging
                    || self.watch_inbox_gesture.is_some();
                if action.is_none()
                    && !active_gesture
                    && !self.watch.contains_expanded_point(hit.local, now)
                {
                    return None;
                }
                Some((aim, hit, None, action))
            } else {
                let point = self.watch.plane_point(hit.local);
                let drop =
                    self.watch
                        .target(point, watch_has_media, atlas.layout.clip.is_some(), now)?;
                Some((aim, hit, Some(drop), None))
            }
        });
        if self.watch.is_expanded() {
            let keeping_open = hit.is_some()
                || self.watch_bright_dragging
                || self.watch_vol_dragging
                || self.watch_room_dragging
                || self.watch_inbox_gesture.is_some();
            if keeping_open {
                self.watch_menu_idle_since = None;
            } else {
                let since = *self.watch_menu_idle_since.get_or_insert(now);
                // Floating, the hand needs longer to come and point at it.
                let idle_close = if self.watch.is_afloat() {
                    WATCH_FLOAT_IDLE_CLOSE_S
                } else {
                    WATCH_MENU_IDLE_CLOSE_S
                };
                if now - since >= idle_close {
                    self.watch.set_expanded(false, now);
                    self.watch_uniforms = None;
                    self.watch_menu_idle_since = None;
                    self.watch_inbox_gesture = None;
                    self.watch_inbox_swipe_haptic_fired = false;
                }
            }
        } else {
            self.watch_menu_idle_since = None;
        }
        let hit = hit.filter(|_| self.watch.is_expanded() || self.watch.morph_progress(now) < 0.5);
        // A trigger already held when the laser arrives (a game's) is left
        // alone until it is released over the watch.
        match hit {
            None => self.watch_armed = false,
            Some(_) if trigger < WATCH_RELEASE => self.watch_armed = true,
            Some(_) => {}
        }
        let controller = if laser == LEFT {
            ControllerId::LEFT
        } else {
            ControllerId::RIGHT
        };
        let claimed = hit.filter(|_| self.watch_armed);
        let primary = if self.watch_primary {
            trigger > WATCH_RELEASE
        } else {
            trigger >= WATCH_PRESS
        };
        let pressed = primary && !self.watch_primary;
        let released = !primary && self.watch_primary;
        self.watch_primary = primary;

        if self.watch.is_expanded() {
            self.watch.set_hovered(None, now);
            let hovered_action = claimed.and_then(|(_, _, _, action)| action);
            if !touching
                && hovered_action.is_some()
                && hovered_action != self.watch.hovered_action()
            {
                self.emit_haptic(output, controller, 0.11, 6);
            }
            self.watch.set_hovered_action(hovered_action, now);
            let vol_hovered =
                claimed.is_some_and(|(_, h, _, _)| self.watch.volume_hit(h.local, now).is_some());
            if self
                .watch
                .update_volume_hover(vol_hovered, self.watch_vol_dragging, now)
            {
                self.watch_uniforms = None;
            }
        } else {
            self.watch.set_hovered_action(None, now);
            if self.watch.update_volume_hover(false, false, now) {
                self.watch_uniforms = None;
            }
            let hovered = claimed.and_then(|(_, _, drop, _)| drop);
            if !touching && hovered.is_some() && hovered != self.watch.hovered() {
                self.emit_haptic(output, controller, 0.11, 6);
            }
            self.watch.set_hovered(hovered, now);
        }

        if let Some((aim, hit, drop_opt, action_opt)) = claimed {
            outcome.claimed = Some(laser);
            let eye = input.head.map_or([0.0; 3], |head| head.position);
            // A finger needs no beam: the cursor under it is enough.
            let beam = geometry::beam_pose(aim.position, hit.point, eye).filter(|_| !touching);
            if let Some((pose, length)) = beam {
                output
                    .foreground_quads
                    .push(OverlayQuad::new(BEAM, pose, [BEAM_WIDTH, length]));
            }
            let normal = geometry::rotate(frame.layer_pose.orientation, [0.0, 0.0, 1.0]);
            output.foreground_quads.push(OverlayQuad::new(
                CURSOR,
                RigidPose {
                    position: geometry::add(hit.point, geometry::scale(normal, CURSOR_LIFT)),
                    orientation: frame.layer_pose.orientation,
                },
                [WATCH_CURSOR_SIZE; 2],
            ));

            // Active drags continue across the expanded watch quad while trigger stays held.
            if primary && self.watch_bright_dragging {
                let pct = watch_face::brightness_from_dashboard_in(
                    self.watch.dashboard_local_point(hit.local),
                    self.watch.is_perf_open(),
                );
                outcome.brightness_set = Some(pct);
                let bucket = pct / 5;
                if self.watch_bright_last_pct != Some(bucket) {
                    self.watch_bright_last_pct = Some(bucket);
                    self.emit_haptic(output, controller, 0.11, 5);
                }
            }
            if primary && self.watch_vol_dragging {
                let layer_y = self.watch.local_to_layer(hit.local).y;
                if let Some(down_y) = self.watch_vol_press_y {
                    if (layer_y - down_y).abs() > 8.0 {
                        self.watch_vol_press_y = None;
                    }
                }
                if self.watch_vol_press_y.is_none() {
                    let pct = watch_face::volume_from_bar_y_in(layer_y, self.watch.is_perf_open());
                    self.watch_vol_optimistic = Some((pct, pct == 0, now + 1.0));
                    let bucket = pct / 5;
                    if self.watch_vol_drag_last_pct != Some(bucket) {
                        self.watch_vol_drag_last_pct = Some(bucket);
                        self.emit_haptic(output, controller, 0.11, 5);
                    }
                    let due = self
                        .watch_vol_last_sent
                        .is_none_or(|(prev, sent_at)| prev != pct && (now - sent_at) >= 0.08);
                    if due {
                        if let Some(ex) = &self.overlay_ex {
                            ex.send_media(snail_protocol::MediaAction::SetVolume, pct);
                        }
                        self.watch_vol_last_sent = Some((pct, now));
                    }
                }
            }
            if primary && self.watch_room_dragging && self.room_available {
                let pt = self.watch.dashboard_local_point(hit.local);
                let window_mode =
                    self.room_windows && self.passthrough.mode == crate::settings::RoomMode::Window;
                if let Some(down_x) = self.watch_room_press_x {
                    if !window_mode && (pt.x - down_x).abs() > 8.0 {
                        self.watch_room_press_x = None;
                    }
                }
                if self.watch_room_press_x.is_none() && !window_mode {
                    let pct = watch_face::room_mix_from_dashboard_in(pt, self.watch.is_perf_open());
                    outcome.room_mix_set = Some(pct);
                    if self.watch_room_last_pct != Some(pct) {
                        self.watch_room_last_pct = Some(pct);
                        self.emit_haptic(output, controller, 0.12, 5);
                    }
                }
            }

            if primary && self.watch.is_expanded() && self.watch.is_inbox_open() {
                if let Some(gesture) = self.watch_inbox_gesture {
                    let pt = self.watch.dashboard_local_point(hit.local);
                    match gesture {
                        InboxGesture::Pending {
                            start_x,
                            start_y,
                            start_scroll,
                            row_id,
                        } => {
                            let dx = pt.x - start_x;
                            let dy = pt.y - start_y;
                            if dx.abs() >= 12.0 && dx.abs() > dy.abs() * 1.25 {
                                if let Some(row_id) = row_id {
                                    self.watch_inbox_swipe_haptic_fired = false;
                                    self.watch_inbox_gesture = Some(InboxGesture::Swiping {
                                        row_id,
                                        start_x,
                                        offset_x: dx.clamp(-260.0, 260.0),
                                    });
                                }
                            } else if dy.abs() >= 10.0 {
                                self.watch_inbox_scroll =
                                    (start_scroll + (start_y - pt.y)).clamp(0.0, max_inbox_scroll);
                                self.watch_inbox_gesture = Some(InboxGesture::Scrolling {
                                    start_y,
                                    start_scroll,
                                });
                            }
                        }
                        InboxGesture::Scrolling {
                            start_y,
                            start_scroll,
                        } => {
                            self.watch_inbox_scroll =
                                (start_scroll + (start_y - pt.y)).clamp(0.0, max_inbox_scroll);
                        }
                        InboxGesture::Swiping {
                            row_id, start_x, ..
                        } => {
                            let offset_x = (pt.x - start_x).clamp(-260.0, 260.0);
                            if offset_x.abs() >= watch_face::INBOX_SWIPE_DISMISS_PX
                                && !self.watch_inbox_swipe_haptic_fired
                            {
                                self.watch_inbox_swipe_haptic_fired = true;
                                self.emit_haptic(output, controller, 0.35, 14);
                            } else if offset_x.abs() < watch_face::INBOX_SWIPE_DISMISS_PX {
                                self.watch_inbox_swipe_haptic_fired = false;
                            }
                            self.watch_inbox_gesture = Some(InboxGesture::Swiping {
                                row_id,
                                start_x,
                                offset_x,
                            });
                        }
                    }
                }
            }
            if self.watch.is_expanded() && self.watch.is_inbox_open() && thumb_y.abs() > 0.2 {
                self.watch_inbox_scroll =
                    (self.watch_inbox_scroll - thumb_y * 260.0 * dt).clamp(0.0, max_inbox_scroll);
            }

            if pressed {
                if let Some(drop) = drop_opt {
                    match drop {
                        WatchDrop::Face => {
                            self.watch.toggle_expanded(now);
                            self.watch_menu_idle_since = None;
                            self.watch_uniforms = None;
                            self.emit_haptic(output, controller, 0.4, 22);
                        }
                        WatchDrop::Mic => {
                            outcome.mic_toggle = true;
                            self.emit_haptic(output, controller, 0.4, 22);
                        }
                        WatchDrop::Room => {
                            if self.room_available {
                                self.room_mix.toggle();
                            }
                            self.emit_haptic(output, controller, 0.4, 22);
                        }
                        WatchDrop::Monitor => {
                            outcome.monitor = true;
                            self.emit_haptic(output, controller, 0.5, 30);
                        }
                        WatchDrop::MediaPlayPause => {
                            if let Some(ex) = &self.overlay_ex {
                                ex.send_media(snail_protocol::MediaAction::PlayPause, 0);
                            }
                            self.emit_haptic(output, controller, 0.4, 20);
                        }
                        WatchDrop::Clip => {
                            outcome.clip = true;
                            self.emit_haptic(output, controller, 0.5, 30);
                        }
                    }
                } else if let Some(action) = action_opt {
                    use watch_face::WatchDashboardAction as Act;
                    if !matches!(
                        action,
                        Act::SetBrightness(_) | Act::VolumeBubble | Act::RoomBubble
                    ) {
                        self.emit_haptic(output, controller, 0.4, 22);
                    }
                    match action {
                        Act::MediaPrev => {
                            if let Some(ex) = &self.overlay_ex {
                                ex.send_media(snail_protocol::MediaAction::Previous, 0);
                            }
                        }
                        Act::MediaPlayPause => {
                            if let Some(ex) = &self.overlay_ex {
                                ex.send_media(snail_protocol::MediaAction::PlayPause, 0);
                            }
                        }
                        Act::MediaNext => {
                            if let Some(ex) = &self.overlay_ex {
                                ex.send_media(snail_protocol::MediaAction::Next, 0);
                            }
                        }
                        Act::RoomBubble => {
                            if self.room_available {
                                self.watch_room_dragging = true;
                                let pt = self.watch.dashboard_local_point(hit.local);
                                let window_mode = self.room_windows
                                    && self.passthrough.mode == crate::settings::RoomMode::Window;
                                if window_mode
                                    || watch_face::is_room_toggle_zone_in(
                                        pt,
                                        self.watch.is_perf_open(),
                                    )
                                {
                                    self.watch_room_press_x = Some(pt.x);
                                } else {
                                    self.watch_room_press_x = None;
                                    let pct = watch_face::room_mix_from_dashboard_in(
                                        pt,
                                        self.watch.is_perf_open(),
                                    );
                                    outcome.room_mix_set = Some(pct);
                                    self.watch_room_last_pct = Some(pct);
                                    self.emit_haptic(output, controller, 0.25, 12);
                                }
                            }
                        }
                        Act::VolumeBubble => {
                            self.watch_vol_dragging = true;
                            let layer_y = self.watch.local_to_layer(hit.local).y;
                            if self.watch.is_volume_mute_zone(layer_y, now) {
                                self.watch_vol_press_y = Some(layer_y);
                            } else {
                                self.watch_vol_press_y = None;
                                let pct = watch_face::volume_from_bar_y_in(
                                    layer_y,
                                    self.watch.is_perf_open(),
                                );
                                self.watch_vol_optimistic = Some((pct, pct == 0, now + 1.0));
                                self.watch_vol_drag_last_pct = Some(pct / 5);
                                if let Some(ex) = &self.overlay_ex {
                                    ex.send_media(snail_protocol::MediaAction::SetVolume, pct);
                                }
                                self.watch_vol_last_sent = Some((pct, now));
                                self.emit_haptic(output, controller, 0.25, 12);
                            }
                        }
                        Act::ShareToVrc => {
                            if let Some(ex) = &self.overlay_ex {
                                ex.send_media(snail_protocol::MediaAction::ShareNowPlaying, 0);
                            }
                            self.share_vrc_sent_until = now + 1.8;
                            self.emit_haptic(output, controller, 0.55, 28);
                        }
                        Act::ToggleDesktop => outcome.monitor = true,
                        Act::ToggleKeyboard => outcome.keyboard = true,
                        Act::ToggleMic => outcome.mic_toggle = true,
                        Act::ToggleSleep => self.renderer.toggle_sleep(),
                        Act::ToggleMenu => outcome.menu = true,
                        Act::TogglePerf => {
                            let next = !self.watch.is_perf_open();
                            self.watch.set_perf_open(next, now);
                        }
                        Act::TogglePerfPin => {
                            let next = !self.watch.is_perf_pinned();
                            self.watch.set_perf_pinned(next);
                            self.watch_uniforms = None;
                            self.emit_haptic(output, controller, 0.35, 16);
                        }
                        Act::SetBrightness(pct) => {
                            self.watch_bright_dragging = true;
                            self.watch_bright_last_pct = Some(pct / 5);
                            outcome.brightness_set = Some(pct);
                            self.emit_haptic(output, controller, 0.25, 12);
                        }
                        Act::OpenInbox => {
                            let next = !self.watch.is_inbox_open();
                            self.watch.set_inbox_open(next, now);
                            self.watch_uniforms = None;
                            self.watch_inbox_gesture = None;
                            self.watch_inbox_swipe_haptic_fired = false;
                            if next {
                                self.watch_inbox_scroll = 0.0;
                                if let Some(ex) = &self.overlay_ex {
                                    ex.mark_inbox_read();
                                }
                            }
                        }
                        Act::InboxBack => {
                            self.watch.set_inbox_open(false, now);
                            self.watch_uniforms = None;
                            self.watch_inbox_gesture = None;
                            self.watch_inbox_swipe_haptic_fired = false;
                        }
                        Act::InboxClear => {
                            self.watch_inbox_scroll = 0.0;
                            self.watch_inbox_gesture = None;
                            self.watch_inbox_swipe_haptic_fired = false;
                            if let Some(ex) = &self.overlay_ex {
                                ex.clear_inbox();
                            }
                        }
                        Act::CloseDashboard => {
                            self.watch.set_expanded(false, now);
                            self.watch_uniforms = None;
                            self.watch_menu_idle_since = None;
                            self.watch_inbox_gesture = None;
                            self.watch_inbox_swipe_haptic_fired = false;
                        }
                    }
                } else if self.watch.is_expanded() && self.watch.is_inbox_open() {
                    let pt = self.watch.dashboard_local_point(hit.local);
                    if watch_face::active_inbox_list_rect().contains(pt) {
                        let row_id =
                            watch_face::inbox_row_at(pt, self.watch_inbox_scroll, &expanded_inbox);
                        self.watch_inbox_gesture = Some(InboxGesture::Pending {
                            start_x: pt.x,
                            start_y: pt.y,
                            start_scroll: self.watch_inbox_scroll,
                            row_id,
                        });
                    }
                }
            }
        }

        if released || claimed.is_none() {
            if let Some(InboxGesture::Swiping {
                row_id, offset_x, ..
            }) = self.watch_inbox_gesture.take()
            {
                self.watch_inbox_swipe_haptic_fired = false;
                if offset_x.abs() >= watch_face::INBOX_SWIPE_DISMISS_PX {
                    if let Some(ex) = &self.overlay_ex {
                        if ex.dismiss_notification(row_id) {
                            self.emit_haptic(output, controller, 0.5, 24);
                        }
                    }
                } else if !self.reduce_motion && offset_x.abs() > 1.0 {
                    let mut spring = snail_ui::motion::Spring::at_rest(
                        snail_ui::motion::SpringParams::new(5.2, 0.96),
                        offset_x,
                    );
                    spring.set_target(0.0, now);
                    self.watch_inbox_swipe_spring = Some((row_id, spring));
                }
            } else {
                self.watch_inbox_swipe_haptic_fired = false;
            }
            if self.watch_bright_dragging {
                self.watch_bright_dragging = false;
                self.watch_bright_last_pct = None;
                outcome.brightness_commit = true;
            }
            if self.watch_vol_dragging {
                self.watch_vol_dragging = false;
                self.watch_vol_drag_last_pct = None;
                if self.watch_vol_press_y.take().is_some() {
                    if let Some(ex) = &self.overlay_ex {
                        ex.send_media(snail_protocol::MediaAction::ToggleMute, 0);
                        let cur = ex.telemetry();
                        let (cur_pct, cur_muted) = self
                            .watch_vol_optimistic
                            .filter(|(_, _, until)| now < *until)
                            .map(|(p, m, _)| (p, m))
                            .unwrap_or((cur.media_volume_pct.min(100), cur.is_muted()));
                        self.watch_vol_optimistic = Some((cur_pct, !cur_muted, now + 0.8));
                    }
                    self.emit_haptic(output, controller, 0.35, 18);
                } else if let Some((pct, _, _)) = self.watch_vol_optimistic {
                    if self
                        .watch_vol_last_sent
                        .is_none_or(|(last_pct, _)| last_pct != pct)
                    {
                        if let Some(ex) = &self.overlay_ex {
                            ex.send_media(snail_protocol::MediaAction::SetVolume, pct);
                        }
                        self.watch_vol_last_sent = Some((pct, now));
                    }
                }
            }
            if self.watch_room_dragging {
                self.watch_room_dragging = false;
                self.watch_room_last_pct = None;
                if self.watch_room_press_x.take().is_some() {
                    self.room_mix.toggle();
                    self.emit_haptic(output, controller, 0.35, 18);
                } else {
                    outcome.room_mix_commit = true;
                }
            }
        }

        let atlas_rev = atlas.image.revision;
        // Not cached while the watch or theme wave is moving, so the first
        // settled frame repacks and caches the final resting state.
        let theme_moving = self.watch_theme.animating(now);
        let watch_moving = self.watch.animating(now);
        let uniforms = match self.watch_uniforms {
            Some((rev, cached)) if rev == atlas_rev && !watch_moving && !theme_moving => {
                Some(cached)
            }
            _ => {
                let center = self.watch.wave_center();
                let packed = self
                    .watch
                    .scene(self.watch_theme.current(), &atlas.layout, now)
                    .map(|scene| self.watch_theme.apply(scene, center, now).uniforms());
                self.watch_uniforms = packed
                    .filter(|_| !theme_moving && !watch_moving)
                    .map(|u| (atlas_rev, u));
                packed
            }
        };
        outcome.quad = uniforms.map(|uniforms| GooQuad {
            layer: GOO_WATCH,
            pose: frame.layer_pose,
            size: self.watch.quad_size(),
            uniforms,
            brightness: 1.0,
        });
        outcome
    }

    /// The side drops (plan `TRACKING_BUBBLE_PLAN.md` §6): «Streamers» (and
    /// «Tracking») beside the lens while the menu is open; a tapped drop
    /// unfolds over the lens, which hides meanwhile.
    fn frame_streamers(
        &mut self,
        input: &OverlayFrameInput,
        laser_allowed: bool,
        output: &mut OverlayFrameOutput,
    ) -> StreamersOutcome {
        let now = seconds(input);
        let mut outcome = StreamersOutcome::default();
        self.refresh_streamers(now);
        let menu_haptics = self.menu_haptics;
        let ui = &mut self.streamers;
        let streamers_ready = ui.available && ui.values().is_some();
        ui.bubble.set_available(Side::Streamers, streamers_ready);
        ui.bubble
            .set_available(Side::Tracking, ui.tracking.available());
        // «Arpa» has them in its column.
        let wanted = self.open
            && self.arpa.is_none()
            && input.goo_available
            && ui.face.is_some()
            && ui.bubble.any_available();
        if wanted != ui.shown {
            ui.shown = wanted;
            ui.bubble.set_shown(wanted, now);
            if !wanted {
                // The menu closed: every panel folds, a held slider commits.
                ui.bubble.close_now();
                if let Some((_, stop)) = ui.dragging.take() {
                    let change = snail_protocol::SettingEntry {
                        id: snail_protocol::SettingId::CLIP_SECONDS,
                        value: snail_protocol::SettingValue::Enum(stop),
                    };
                    ui.queued.retain(|queued| queued.id != change.id);
                    ui.queued.push(change);
                    if let Some(remote) = &ui.remote {
                        if let Ok(req) = remote.request_update(&ui.queued) {
                            ui.last_update_request = Some(req);
                            ui.queued.clear();
                        }
                    }
                }
            }
            ui.hover = None;
            ui.armed = false;
            ui.primary = false;
            ui.uniforms = None;
        }
        if !wanted {
            return outcome;
        }
        let seen = ui.atlas.as_ref().map_or(0, |atlas| atlas.image.revision);
        if let Some(atlas) = ui.face.as_ref().and_then(|face| face.latest_since(seen)) {
            if ui.atlas.is_some() {
                ui.theme.follow(atlas.appearance, now);
            } else {
                ui.theme = ThemeWave::new(atlas.appearance);
            }
            ui.atlas = Some(atlas);
            ui.uniforms = None;
        }
        let layer_pose = ui
            .bubble
            .layer_pose(self.panel_pose, rocio::LAYER_CENTER, now);
        let controller = |hand| {
            if hand == LEFT {
                ControllerId::LEFT
            } else {
                ControllerId::RIGHT
            }
        };
        let eye = input.head.map_or([0.0; 3], |head| head.position);
        let normal = geometry::rotate(layer_pose.orientation, [0.0, 0.0, 1.0]);
        let mut changes: Vec<snail_protocol::SettingEntry> = Vec::new();
        let values = ui.values().unwrap_or_default();

        if let Some((drag_hand, prev_stop)) = ui.dragging {
            let drag_trigger = input.inputs[drag_hand].map_or(0.0, |c| c.trigger);
            if laser_allowed && input.focused && drag_trigger > WATCH_RELEASE {
                outcome.claimed = Some(drag_hand);
                let mut stop = prev_stop;
                if let Some(aim) = input.aim[drag_hand] {
                    let direction = geometry::rotate(aim.orientation, [0.0, 0.0, -1.0]);
                    if let Some(hit) = geometry::ray_hit_quad(
                        aim.position,
                        direction,
                        layer_pose,
                        side::LAYER_SIZE_M,
                    ) {
                        let point = ui.bubble.plane_point(hit.local, now);
                        if let Some(px) = ui.bubble.panel_point_px(Side::Streamers, point, now) {
                            stop = streamers_face::PanelLayout::slider_stop_at_x(px.x);
                        }
                        if let Some((pose, length)) =
                            geometry::beam_pose(aim.position, hit.point, eye)
                        {
                            outcome.beam = Some(OverlayQuad::new(BEAM, pose, [BEAM_WIDTH, length]));
                        }
                        outcome.cursor = Some(OverlayQuad::new(
                            CURSOR,
                            RigidPose {
                                position: geometry::add(
                                    hit.point,
                                    geometry::scale(normal, CURSOR_LIFT),
                                ),
                                orientation: layer_pose.orientation,
                            },
                            [CURSOR_SIZE; 2],
                        ));
                    }
                }
                ui.dragging = Some((drag_hand, stop));
                ui.hover = Some(Control::Length);
                if stop != prev_stop {
                    output
                        .haptics
                        .push(pulse_hand(controller(drag_hand), 0.1, 4));
                    ui.local = Some(StreamersValues {
                        seconds: stop,
                        ..values
                    });
                }
            } else {
                ui.dragging = None;
                ui.primary = false;
                changes.push(snail_protocol::SettingEntry {
                    id: snail_protocol::SettingId::CLIP_SECONDS,
                    value: snail_protocol::SettingValue::Enum(prev_stop),
                });
            }
        } else {
            // The nearest laser on a drop or the open panel claims it.
            let help = ui.help;
            let tracking_now = ui.tracking.content(snail_ui::Language::English, now);
            let hit = if laser_allowed && input.focused {
                [LEFT, RIGHT]
                    .into_iter()
                    .filter_map(|hand| {
                        let aim = input.aim[hand]?;
                        let direction = geometry::rotate(aim.orientation, [0.0, 0.0, -1.0]);
                        let hit = geometry::ray_hit_quad(
                            aim.position,
                            direction,
                            layer_pose,
                            side::LAYER_SIZE_M,
                        )
                        .filter(|hit| hit.inside)?;
                        let point = ui.bubble.plane_point(hit.local, now);
                        let target = match ui.bubble.target(point, now)? {
                            SideTarget::Drop(side) => StreamersTarget::Drop(side),
                            SideTarget::Panel(Side::Streamers, px) => {
                                streamers_face::PanelLayout::hit(px, help)
                                    .map_or(StreamersTarget::Panel, StreamersTarget::Control)
                            }
                            SideTarget::Panel(Side::Tracking, px) => StreamersTarget::Tracking(
                                tracking_now
                                    .as_ref()
                                    .and_then(|content| tracking_face::hit(content, px)),
                            ),
                        };
                        Some((hand, aim, hit, target))
                    })
                    .min_by(|a, b| a.2.distance.total_cmp(&b.2.distance))
            } else {
                None
            };
            let trigger = hit
                .and_then(|(hand, ..)| input.inputs[hand])
                .map_or(0.0, |input| input.trigger);
            match hit {
                None => ui.armed = false,
                Some(_) if trigger < WATCH_RELEASE => ui.armed = true,
                Some(_) => {}
            }
            let claimed = hit.filter(|_| ui.armed);
            let hovered = claimed.and_then(|(_, _, _, target)| match target {
                StreamersTarget::Control(control)
                    if streamers_control_enabled(
                        control.control,
                        values,
                        ui.codecs,
                        ui.space_drag_session,
                    ) =>
                {
                    Some(control.control)
                }
                _ => None,
            });
            let tracking_hover = claimed.and_then(|(_, _, _, target)| match target {
                StreamersTarget::Tracking(control) => control,
                _ => None,
            });
            if let Some((hand, ..)) = claimed {
                if menu_haptics
                    && ((hovered.is_some() && hovered != ui.hover)
                        || (tracking_hover.is_some() && tracking_hover != ui.tracking.hover))
                {
                    output.haptics.push(pulse_hand(controller(hand), 0.15, 6));
                }
            }
            ui.hover = hovered;
            ui.tracking.hover = tracking_hover;
            let primary = if ui.primary {
                trigger > WATCH_RELEASE
            } else {
                trigger >= WATCH_PRESS
            };
            let pressed = primary && !ui.primary;
            ui.primary = primary;
            if !primary {
                ui.tracking.release();
            }
            let held = tracking_hover.filter(|_| primary && !pressed);
            for action in ui.tracking.tick(now, held) {
                apply_tracking_action(ui, action, now, &mut changes);
            }
            if let Some((hand, aim, hit, target)) = claimed {
                outcome.claimed = Some(hand);
                if let Some((pose, length)) = geometry::beam_pose(aim.position, hit.point, eye) {
                    outcome.beam = Some(OverlayQuad::new(BEAM, pose, [BEAM_WIDTH, length]));
                }
                outcome.cursor = Some(OverlayQuad::new(
                    CURSOR,
                    RigidPose {
                        position: geometry::add(hit.point, geometry::scale(normal, CURSOR_LIFT)),
                        orientation: layer_pose.orientation,
                    },
                    [CURSOR_SIZE; 2],
                ));
                if pressed {
                    match target {
                        StreamersTarget::Drop(side) => {
                            if menu_haptics {
                                output.haptics.push(pulse_hand(controller(hand), 0.4, 20));
                            }
                            ui.bubble.open(side, now);
                        }
                        StreamersTarget::Panel => {}
                        StreamersTarget::Control(control)
                            if streamers_control_enabled(
                                control.control,
                                values,
                                ui.codecs,
                                ui.space_drag_session,
                            ) =>
                        {
                            if menu_haptics {
                                output.haptics.push(pulse_hand(controller(hand), 0.4, 20));
                            }
                            streamers_press(ui, hand, control, values, now, &mut changes);
                        }
                        StreamersTarget::Control(_) => {}
                        StreamersTarget::Tracking(Some(control)) => {
                            if menu_haptics {
                                output.haptics.push(pulse_hand(controller(hand), 0.4, 20));
                            }
                            for action in ui.tracking.press(control, now) {
                                apply_tracking_action(ui, action, now, &mut changes);
                            }
                        }
                        StreamersTarget::Tracking(None) => {}
                    }
                }
            }
        }
        for change in changes {
            ui.queued.retain(|queued| queued.id != change.id);
            ui.queued.push(change);
        }
        if !ui.queued.is_empty() {
            if let Some(remote) = &ui.remote {
                if let Ok(req) = remote.request_update(&ui.queued) {
                    ui.last_update_request = Some(req);
                    ui.queued.clear();
                }
            }
        }

        // Picture and scene.
        let language = self
            .atlas
            .as_ref()
            .map_or(ui.language, |atlas| atlas.language);
        let estimate_ram = ui.local.is_some() || ui.dragging.is_some();
        let streamers_content = ui.values().map(|shown_values| StreamersContent {
            language,
            values: shown_values,
            codecs: ui.codecs,
            status: ui.status,
            save: ui.save,
            hover: ui.hover,
            help: ui.help,
            estimate_ram,
            space_drag: ui.space_drag,
            space_drag_available: ui.space_drag_session,
        });
        if let Some(face) = ui.face.as_mut() {
            face.show(
                self.appearance,
                SideContent {
                    streamers: streamers_content,
                    tracking: ui.tracking.content(language, now),
                },
            );
        }
        let Some(atlas) = &ui.atlas else {
            return outcome;
        };
        let atlas_rev = atlas.image.revision;
        let theme_moving = ui.theme.animating(now);
        ui.goo_frames += 1;
        let settled = !ui.bubble.springs_moving(now) && !theme_moving;
        let uniforms = match ui.uniforms {
            Some((rev, cached))
                if rev == atlas_rev
                    && ((!ui.bubble.animating(now) && !theme_moving)
                        || (settled && !cached.has_wave() && ui.goo_frames % 2 == 1)) =>
            {
                Some(cached)
            }
            _ => {
                let center = ui.bubble.wave_center(now);
                let packed = ui
                    .bubble
                    .scene(ui.theme.current(), now)
                    .map(|scene| ui.theme.apply(scene, center, now).uniforms());
                ui.uniforms = packed.filter(|_| !theme_moving).map(|u| (atlas_rev, u));
                packed
            }
        };
        outcome.quad = uniforms.map(|uniforms| GooQuad {
            layer: GOO_SIDE,
            pose: layer_pose,
            size: side::LAYER_SIZE_M,
            uniforms,
            brightness: 1.0,
        });
        outcome
    }

    /// A side panel is open over the lens (the Rocío lens and drops hide).
    fn side_panel_open(&self) -> bool {
        self.streamers.shown && self.streamers.bubble.active().is_some()
    }

    /// The watch's «Clip» drop: same request as the bubble's button.
    fn save_clip_from_watch(&mut self, now: f64) {
        let ui = &mut self.streamers;
        if !ui.available || !ui.values().is_some_and(|values| values.clips) {
            return;
        }
        if let Some(remote) = &ui.remote {
            match remote.request_clip_save() {
                Ok(request) => {
                    ui.save_request = Some(request);
                    ui.save = SaveView::Saving;
                    ui.save_done_at = None;
                    log::info!("SnailXR: clip requested from the watch");
                }
                Err(crate::remote_settings::UpdateRefused::Busy) if ui.save_request.is_some() => {
                    ui.save = SaveView::Saving;
                    ui.save_done_at = None;
                }
                Err(_) => {
                    ui.save = SaveView::Busy;
                    ui.save_done_at = Some(now);
                }
            }
        }
    }

    /// Toggles the PC microphone mute setting (`MIC_ENABLED`) from Watch or Control Center.
    fn toggle_mic_from_watch(&mut self, now: f64) {
        use snail_protocol::{SettingEntry, SettingId, SettingValue};
        let current = self
            .mic_optimistic
            .filter(|(_, until)| now < *until)
            .map(|(v, _)| v)
            .or(self.mic_enabled)
            .unwrap_or(true);
        let next = !current;
        self.mic_optimistic = Some((next, now + 1.5));
        let ui = &mut self.streamers;
        if !ui.settings_available {
            return;
        }
        ui.queued.retain(|entry| entry.id != SettingId::MIC_ENABLED);
        ui.queued.push(SettingEntry {
            id: SettingId::MIC_ENABLED,
            value: SettingValue::Bool(next),
        });
        if let Some(remote_handle) = &ui.remote {
            if let Ok(req) = remote_handle.request_update(&ui.queued) {
                ui.last_update_request = Some(req);
                ui.queued.clear();
            }
        }
    }

    /// Reads what the PC reported when the settings handle changed.
    fn refresh_streamers(&mut self, now: f64) {
        let ui = &mut self.streamers;
        if ui.save_done_at.is_some_and(|done_at| now - done_at >= 6.0) {
            ui.save = SaveView::Idle;
            ui.save_done_at = None;
        }
        let Some(remote_handle) = ui.remote.as_ref().cloned() else {
            return;
        };
        remote_handle.expire_stale_save(
            std::time::Duration::from_secs(10),
            std::time::Duration::from_secs(60),
        );
        let session_gen = remote_handle.session_generation();
        if session_gen != ui.seen_session_generation {
            ui.seen_session_generation = session_gen;
            ui.seen_revision = u64::MAX;
            ui.local = None;
            ui.last_update_request = None;
            ui.queued.clear();
            ui.settings_available = false;
            ui.dragging = None;
            ui.save = SaveView::Idle;
            ui.save_request = None;
            ui.save_done_at = None;
            ui.status = StatusView::default();
            ui.codecs = snail_protocol::ClipCodec::H264.bit();
            ui.help = false;
            ui.hover = None;
            ui.armed = false;
            ui.primary = false;
            ui.tracking = tracking::TrackingUi::default();
        }
        remote_handle.expire_stale_tracking();
        let revision = remote_handle.revision();
        if revision != ui.seen_revision {
            ui.seen_revision = revision;
            let remote = remote_handle.snapshot();
            ui.tracking.refresh(&remote, now);
            if ui.tracking.take_auto_slimevr_toast() {
                if let Some(ex) = &self.overlay_ex {
                    let lang = self
                        .atlas
                        .as_ref()
                        .map_or(ui.language, |atlas| atlas.language);
                    ex.push_toast(crate::overlay_ex::VrNotificationItem {
                        id: 0,
                        timeout_ms: 4000,
                        urgency: 1,
                        app_name: "SnailXR".to_owned(),
                        title: snail_ui::TextId::Tracking.text(lang).to_owned(),
                        body: snail_ui::TextId::TrackingAutoSlimeVr.text(lang).to_owned(),
                        received_at: std::time::Instant::now(),
                    });
                }
            }
            ui.settings_available = remote.available;
            ui.available = remote.available && remote.streamers.available;
            ui.space_drag_session = remote.streamers.space_drag;
            ui.server = remote.snapshot.as_ref().and_then(streamers_values);
            let mic_snap = remote.snapshot.as_ref().and_then(|snap| {
                match snap.get(snail_protocol::SettingId::MIC_ENABLED)?.value {
                    snail_protocol::SettingValue::Bool(b) => Some(b),
                    _ => None,
                }
            });
            self.mic_enabled = mic_snap;
            if mic_snap.is_some()
                && self
                    .mic_optimistic
                    .is_some_and(|(v, _)| Some(v) == mic_snap)
            {
                self.mic_optimistic = None;
            }
            if ui.local.is_some()
                && ui.queued.is_empty()
                && ui.dragging.is_none()
                && remote.pending.is_none()
            {
                let finished = match remote.last_result.as_ref() {
                    Some(result) if Some(result.request) == ui.last_update_request => {
                        result.revision == 0
                            || remote
                                .snapshot
                                .as_ref()
                                .is_some_and(|snap| snap.revision >= result.revision)
                    }
                    _ => true,
                };
                if finished {
                    ui.local = None;
                    ui.last_update_request = None;
                }
            }
            if let Some(status) = remote.streamers.status {
                ui.codecs = status.codecs;
                ui.status = StatusView {
                    recording: status
                        .flags
                        .contains(snail_protocol::StreamersFlags::RECORDING),
                    paused: status
                        .flags
                        .contains(snail_protocol::StreamersFlags::PAUSED),
                    obs_connected: status
                        .flags
                        .contains(snail_protocol::StreamersFlags::OBS_CONNECTED),
                    mirror_fps: status.mirror_fps_x10 / 10,
                    buffered_s: status.buffered_ms / 1_000,
                    ram_mb: status.ram_kib / 1_024,
                };
            }
            if let Some(outcome) = remote
                .streamers
                .last_save
                .filter(|outcome| Some(outcome.request) == ui.save_request)
            {
                ui.save_request = None;
                ui.save = match outcome.result {
                    snail_protocol::ClipResult::Saved => SaveView::Saved(
                        remote
                            .streamers
                            .status
                            .map_or(0, |s| s.last_clip_ms.div_ceil(1_000)),
                    ),
                    snail_protocol::ClipResult::Empty => SaveView::Empty,
                    snail_protocol::ClipResult::Busy => SaveView::Busy,
                    snail_protocol::ClipResult::Disabled => SaveView::Idle,
                    _ => SaveView::Failed,
                };
                ui.save_done_at = (ui.save != SaveView::Idle).then_some(now);
            } else if remote
                .streamers
                .save
                .is_some_and(|save| Some(save.request) == ui.save_request)
            {
                ui.save = SaveView::Saving;
                ui.save_done_at = None;
            } else if ui.save_request.is_some() {
                ui.save_request = None;
                ui.save = SaveView::Idle;
                ui.save_done_at = None;
            }
            if !ui.settings_available {
                ui.queued.clear();
                self.mic_enabled = None;
                self.mic_optimistic = None;
            }
            if !ui.available {
                ui.local = None;
                ui.last_update_request = None;
                ui.dragging = None;
                ui.save = SaveView::Idle;
                ui.save_request = None;
                ui.save_done_at = None;
                ui.status = StatusView::default();
                ui.codecs = snail_protocol::ClipCodec::H264.bit();
            }
        }
        if ui.settings_available && !ui.queued.is_empty() {
            if let Ok(req) = remote_handle.request_update(&ui.queued) {
                ui.last_update_request = Some(req);
                ui.queued.clear();
            }
        }
    }

    /// New watch settings from the menu (BUB-8): mode and hand apply at
    /// once, the face is repainted with the hour format, and the face
    /// thread starts the first time the watch is turned on.
    fn set_watch(&mut self, settings: crate::settings::WatchSettings) {
        let reset_laser = settings.hand != self.watch.config().hand
            || settings.mode == crate::settings::WatchMode::Off;
        self.watch.set_config(settings);
        self.watch_uniforms = None;
        if reset_laser {
            self.watch_armed = false;
            self.watch_primary = false;
            self.watch_bright_dragging = false;
            self.watch_vol_dragging = false;
            self.watch_vol_press_y = None;
            self.watch_room_dragging = false;
            self.watch_room_press_x = None;
            self.watch_room_last_pct = None;
        }
        match &self.watch_face {
            Some(face) => {
                face.set_style(self.appearance, settings.clock);
                face.set_glass_blur(self.glass_blur);
            }
            None if settings.mode != crate::settings::WatchMode::Off => {
                let face =
                    spawn_watch_face(self.appearance, settings.clock, self.watch_battery.take());
                if let Some(f) = &face {
                    f.set_glass_blur(self.glass_blur);
                }
                self.watch_face = face;
            }
            None => {}
        }
    }

    /// The watch's Monitor drop (or Dashboard Desktop toggle): opens the in-VR
    /// desktop overlay in gaze if closed, or closes it cleanly if already open;
    /// in standalone desktop mode it recenters the desktop screen.
    fn press_monitor(
        &mut self,
        input: &OverlayFrameInput,
        overlay_supported: bool,
        output: &mut OverlayFrameOutput,
    ) {
        log::info!("SnailXR watch: Monitor pressed");
        self.close(output);
        if input.desktop_shape.is_some() || !overlay_supported || self.desktop.is_none() {
            output.desktop_recenter = true;
            return;
        }
        if self.vr_desktop_open {
            self.close_vr_desktop(output);
        } else {
            self.open_vr_desktop(input, output);
        }
    }

    fn open(&mut self, input: &OverlayFrameInput, output: &mut OverlayFrameOutput) {
        let now = seconds(input);
        self.last_now_s = now;
        self.open = true;
        self.opens += 1;
        self.place_panel(input);
        self.panel_presence.params = if self.reduce_motion {
            PANEL_REDUCE_SPRING
        } else {
            PANEL_OPEN_SPRING
        };
        self.panel_presence.set_target(1.0, now);
        self.release_desktop_buttons();
        self.pointer.arm_after_release();
        self.last_pointer = None;
        if let Some(arpa) = &mut self.arpa {
            arpa.stage.open(now);
            // Buttons already held do nothing until pressed again.
            arpa.undo_held = true;
            arpa.stick_held = true;
        }
        self.rocio.open(now);
        self.rocio_primary = true; // a held trigger does not choose a drop
        self.stick_focus = None;
        self.stick_armed = false;
        self.stick_click = true;
        self.last_rocio_on_lens = false;
        self.goo_uniforms = None;
        self.renderer.set_visible(true);
        let hand = if self.pointer.hand() == LEFT {
            ControllerId::LEFT
        } else {
            ControllerId::RIGHT
        };
        self.emit_haptic(output, hand, 0.45, 36);
        log::info!("SnailXR menu opened (#{})", self.opens);
    }

    /// Opens the PC screen each time pairing starts needing the user, so the
    /// request is noticed without knowing the menu exists. Closing it is
    /// respected until the next request.
    fn follow_pairing(&mut self, input: &OverlayFrameInput, output: &mut OverlayFrameOutput) {
        let Some(pairing) = self.pairing.as_ref() else {
            return;
        };
        let revision = pairing.revision();
        if revision != self.pairing_revision {
            self.pairing_revision = revision;
            let view = pairing.view();
            if view.prompt != self.pairing_prompt {
                self.pairing_prompt = view.prompt;
                self.pairing_pending = true;
            }
            if !view.phase.needs_attention() {
                self.pairing_pending = false;
            }
        }
        if !self.pairing_pending || !input.focused || input.head.is_none() {
            return;
        }
        self.pairing_pending = false;
        if !self.open {
            self.open(input, output);
        }
        if self.arpa.is_some() {
            self.renderer.command(arpa::Commands {
                section: Some(arpa::Section::Pc),
                ..arpa::Commands::default()
            });
        } else if self.rocio_layout == Some(true) {
            self.rocio.choose(Bubble::Pc, seconds(input));
        } else {
            self.renderer.select_bubble(Bubble::Pc);
        }
    }

    /// The alarm started to ring, or somebody answered it.
    fn alarm_rings(&mut self, ringing: bool, output: &mut OverlayFrameOutput) {
        if self.alarm.opened_menu && !ringing {
            self.close(output);
        }
        self.alarm = AlarmShown {
            ringing,
            pending: ringing,
            ..AlarmShown::default()
        };
    }

    /// Puts the ringing alarm in front of the user, wherever they look, and
    /// calls through both controllers until someone answers.
    fn follow_alarm(&mut self, input: &OverlayFrameInput, output: &mut OverlayFrameOutput) {
        if !self.alarm.ringing {
            return;
        }
        let now = seconds(input);
        if self.alarm.pending && input.focused && input.head.is_some() {
            self.alarm.pending = false;
            if self.open {
                self.place_panel(input);
            } else {
                self.alarm.opened_menu = true;
                self.open(input, output);
            }
        }
        if now >= self.alarm.next_pulse {
            self.alarm.next_pulse = now + ALARM_PULSE_EVERY_S;
            for hand in [ControllerId::LEFT, ControllerId::RIGHT] {
                output.haptics.push(pulse_hand(hand, 0.7, 180));
            }
        }
    }

    fn close(&mut self, output: &mut OverlayFrameOutput) {
        if !self.open {
            return;
        }
        self.open = false;
        self.panel_grab = None;
        self.panel_settle = None;
        self.panel_presence.params = if self.reduce_motion {
            PANEL_REDUCE_SPRING
        } else {
            PANEL_CLOSE_SPRING
        };
        self.panel_presence.set_target(0.0, self.last_now_s);
        self.rocio.set_hovered(None, 0.0);
        self.pointer.release();
        // Clears hover/press so the next opening starts clean.
        self.renderer.send_pointer(PointerInput::default());
        self.renderer.set_visible(false);
        self.last_pointer = None;
        let hand = if self.pointer.hand() == LEFT {
            ControllerId::LEFT
        } else {
            ControllerId::RIGHT
        };
        self.emit_haptic(output, hand, 0.25, 24);
        log::info!("SnailXR menu closed");
    }

    fn place_panel(&mut self, input: &OverlayFrameInput) {
        let head = input.head.unwrap_or(RigidPose::IDENTITY);
        // Where the user looks, also lying down (gaze recenter plan §2).
        self.panel_pose = geometry::place_in_gaze(head, PANEL_DISTANCE, PANEL_DROP);
        self.panel_grab = None;
        self.panel_settle = None;
        self.panel_generation = Some(input.reference_space_generation);
        if let Some(arpa) = &mut self.arpa {
            arpa.eye = head.position;
        }
    }

    /// The «Arpa» menu while open: the strokes, the panel over them and the
    /// laser. Sticks only count as buttons: a worn one drifts.
    fn frame_arpa(&mut self, input: &OverlayFrameInput, dt: f32, output: &mut OverlayFrameOutput) {
        let now = seconds(input);
        let Some(arpa) = &mut self.arpa else {
            return;
        };
        let pressed = |hand: usize, mask: u64| {
            input.inputs[hand]
                .filter(|_| input.focused)
                .is_some_and(|c| u64::from(c.buttons_pressed) & mask != 0)
        };
        let undo = pressed(RIGHT, touch_plus_buttons::A) || pressed(LEFT, touch_plus_buttons::X);
        let stick = pressed(LEFT, touch_plus_buttons::THUMBSTICK_CLICK);
        let commands = arpa::Commands {
            undo: undo && !arpa.undo_held,
            next_color: stick && !arpa.stick_held,
            ..arpa::Commands::default()
        };
        arpa.undo_held = undo;
        arpa.stick_held = stick;
        if commands.any() {
            self.renderer.command(commands);
        }
        if !arpa::vision_draw::ENABLED {
            let layers = arpa.stage.layers(self.panel_pose, arpa.eye, now);
            if let Some(images) = arpa.strokes.images() {
                debug_assert_eq!(images.len(), layers.len());
                for (index, placed) in layers.into_iter().enumerate() {
                    if placed.opacity > 0.01 {
                        output.quads.push(
                            OverlayQuad::new(STROKES + index, placed.pose, placed.size)
                                .with_opacity(placed.opacity),
                        );
                    }
                }
            }
        }
        let p = if self.panel_presence.is_settled(now, 0.002) {
            self.panel_presence.target()
        } else {
            self.panel_presence.value(now).clamp(0.0, 1.0)
        };
        let (panel_pose, panel_size, panel_op, blur_scale) = if arpa::vision_draw::ENABLED {
            let sc = if self.reduce_motion || !input.opacity_available {
                1.0
            } else {
                0.95 + 0.05 * p
            };
            let dz = if self.reduce_motion || !input.opacity_available {
                0.0
            } else {
                -0.022 * (1.0 - p)
            };
            let normal = geometry::rotate(self.panel_pose.orientation, [0.0, 0.0, 1.0]);
            let pose = RigidPose {
                position: geometry::add(self.panel_pose.position, geometry::scale(normal, dz)),
                orientation: self.panel_pose.orientation,
            };
            let size = [arpa::stage::PANEL_M[0] * sc, arpa::stage::PANEL_M[1] * sc];
            let op = if input.opacity_available { p } else { 1.0 };
            (pose, size, op, sc)
        } else {
            (self.panel_pose, arpa::stage::PANEL_M, 1.0, 1.0)
        };
        output
            .quads
            .push(OverlayQuad::new(PANEL, panel_pose, panel_size).with_opacity(panel_op));
        // The blur fades with the panel instead of popping in at a threshold.
        if self.glass_blur && panel_op > 0.01 {
            Self::push_arpa_blur_quads(
                panel_pose,
                panel_size,
                blur_scale,
                panel_op,
                &mut output.glass_blur_quads,
            );
        }
        self.point(input, dt, output);
    }

    /// A fresh grip while aiming at one of the «Arpa» windows takes hold of
    /// the panel. A grip already held does not: it may be the game's fist.
    fn take_panel(&mut self, input: &OverlayFrameInput, output: &mut OverlayFrameOutput) {
        if self.arpa.is_none() || !arpa::vision_draw::ENABLED || !input.focused {
            return;
        }
        for hand in [RIGHT, LEFT] {
            let gripped = input.inputs[hand].is_some_and(|c| c.grip >= GRAB_PRESS);
            let Some(aim) = input.aim[hand] else {
                continue;
            };
            if !gripped || self.prev_grip_pressed[hand] {
                continue;
            }
            let direction = geometry::rotate(aim.orientation, [0.0, 0.0, -1.0]);
            let size = arpa::stage::PANEL_M;
            let (width, height) = arpa::PANEL_PX;
            let Some(hit) = geometry::ray_hit_quad(aim.position, direction, self.panel_pose, size)
                .filter(|hit| {
                    let [x, y] = geometry::local_to_pixel(hit.local, size, [width, height]);
                    let pixel = Point::new(x, y);
                    arpa::vision_draw::MAIN_WINDOW_RECT.contains(pixel)
                        || arpa::vision_draw::TAB_BAR_RECT.contains(pixel)
                })
            else {
                continue;
            };
            let controller = if hand == LEFT {
                ControllerId::LEFT
            } else {
                ControllerId::RIGHT
            };
            self.emit_haptic(output, controller, 0.22, 10);
            self.panel_settle = None;
            self.panel_grab = Some(panel_drag::PanelGrab {
                hand,
                distance: hit.distance,
                local_grab: hit.local,
                target: self.panel_pose,
            });
            return;
        }
    }

    /// Laser, cursor and pointer events while the menu is open.
    fn point(&mut self, input: &OverlayFrameInput, dt: f32, output: &mut OverlayFrameOutput) {
        let available = input.aim.map(|aim| aim.is_some());
        let buttons = self.pointer.update(input.inputs, available, dt);
        let eye = input.head.map_or([0.0; 3], |head| head.position);

        // Reduced motion: the panel follows the hand with no ease.
        let ease_dt = if self.reduce_motion { f32::MAX } else { dt };
        if self.panel_grab.is_none() {
            self.take_panel(input, output);
        }
        if let Some(mut grab) = self.panel_grab {
            let holds = input.inputs[grab.hand].is_some_and(|c| c.grip >= GRAB_RELEASE);
            if holds {
                if let Some(aim) = input.aim[grab.hand].filter(|_| input.focused) {
                    let dir = geometry::rotate(aim.orientation, [0.0, 0.0, -1.0]);
                    let head = input.head.unwrap_or(RigidPose::IDENTITY);
                    grab.target = panel_drag::target(
                        geometry::add(aim.position, geometry::scale(dir, grab.distance)),
                        grab.local_grab,
                        grab.target,
                        head,
                        PANEL_DROP,
                        VR_DESKTOP_MIN_HEAD_DIST,
                    );
                    self.panel_grab = Some(grab);
                    self.panel_pose = if self.reduce_motion {
                        grab.target
                    } else {
                        panel_drag::ease(self.panel_pose, grab.target, ease_dt)
                    };
                    // The laser stays on the bar while the panel catches up.
                    let held = geometry::add(
                        self.panel_pose.position,
                        geometry::rotate(
                            self.panel_pose.orientation,
                            [grab.local_grab[0], grab.local_grab[1], 0.0],
                        ),
                    );
                    if let Some((pose, length)) = geometry::beam_pose(aim.position, held, eye) {
                        output
                            .quads
                            .push(OverlayQuad::new(BEAM, pose, [BEAM_WIDTH, length]));
                    }
                    let normal = geometry::rotate(self.panel_pose.orientation, [0.0, 0.0, 1.0]);
                    output.quads.push(OverlayQuad::new(
                        CURSOR,
                        RigidPose {
                            position: geometry::add(held, geometry::scale(normal, CURSOR_LIFT)),
                            orientation: self.panel_pose.orientation,
                        },
                        [CURSOR_SIZE; 2],
                    ));
                    self.send_pointer(PointerInput::default());
                    return;
                }
            }
            self.panel_grab = None;
            self.panel_settle = Some(grab.target);
            // A trigger pulled while carrying does not click on letting go.
            self.pointer.arm_after_release();
        }
        if let Some(target) = self.panel_settle {
            self.panel_pose = panel_drag::ease(self.panel_pose, target, ease_dt);
            if self.reduce_motion || panel_drag::arrived(self.panel_pose, target) {
                self.panel_pose = target;
                self.panel_settle = None;
            }
        }

        let Some(aim) = input.aim[buttons.hand].filter(|_| input.focused) else {
            self.send_pointer(PointerInput::default());
            return;
        };
        let direction = geometry::rotate(aim.orientation, [0.0, 0.0, -1.0]);
        let (size, pixels) = if self.arpa.is_some() {
            let (width, height) = arpa::PANEL_PX;
            (arpa::stage::PANEL_M, [width, height])
        } else {
            (PANEL_SIZE, [render::PANEL_WIDTH, render::PANEL_HEIGHT])
        };
        let hit = geometry::ray_hit_quad(aim.position, direction, self.panel_pose, size)
            .filter(|hit| hit.inside);
        let tip = hit.map_or_else(
            || geometry::add(aim.position, geometry::scale(direction, BEAM_IDLE_LENGTH)),
            |hit| hit.point,
        );
        if let Some((pose, length)) = geometry::beam_pose(aim.position, tip, eye) {
            output
                .quads
                .push(OverlayQuad::new(BEAM, pose, [BEAM_WIDTH, length]));
        }
        let position = hit.map(|hit| {
            let normal = geometry::rotate(self.panel_pose.orientation, [0.0, 0.0, 1.0]);
            output.quads.push(OverlayQuad::new(
                CURSOR,
                RigidPose {
                    position: geometry::add(hit.point, geometry::scale(normal, CURSOR_LIFT)),
                    orientation: self.panel_pose.orientation,
                },
                [CURSOR_SIZE; 2],
            ));
            let [x, y] = geometry::local_to_pixel(hit.local, size, pixels);
            Point::new(x, y)
        });
        self.send_pointer(PointerInput {
            position,
            primary: buttons.primary,
            scroll: if self.arpa.is_some() {
                0.0
            } else {
                buttons.scroll
            },
        });
    }

    /// The Rocío menu while open: drops, lens screen, laser and stick.
    fn frame_rocio(&mut self, input: &OverlayFrameInput, dt: f32, output: &mut OverlayFrameOutput) {
        let now = seconds(input);
        let seen_atlas = self.atlas.as_ref().map_or(0, |atlas| atlas.image.revision);
        if let Some(atlas) = self.renderer.atlas_since(seen_atlas) {
            if self.ui_language != atlas.language {
                self.ui_language = atlas.language;
                self.keyboard.set_ui_language(atlas.language);
            }
            if self.atlas.is_some() {
                self.menu_theme.follow(atlas.appearance, now);
            } else {
                self.menu_theme = ThemeWave::new(atlas.appearance);
                self.menu_theme.set_reduce_motion(self.reduce_motion);
            }
            self.atlas = Some(atlas);
        }
        let available = input.aim.map(|aim| aim.is_some());
        let buttons = self.pointer.update(input.inputs, available, dt);
        let controller = if buttons.hand == LEFT {
            ControllerId::LEFT
        } else {
            ControllerId::RIGHT
        };
        for cue in self.rocio.advance(now) {
            let milliseconds = (cue.duration_s() * 1000.0).round() as u64;
            output
                .haptics
                .push(pulse_hand(controller, cue.amplitude(), milliseconds));
        }

        let mut target = Target::Nothing;
        let mut beam_quad = None;
        let mut cursor_quad = None;
        if let Some(aim) = input.aim[buttons.hand].filter(|_| input.focused) {
            let direction = geometry::rotate(aim.orientation, [0.0, 0.0, -1.0]);
            let hit =
                geometry::ray_hit_quad(aim.position, direction, self.panel_pose, rocio::GOO_SIZE_M)
                    .filter(|hit| hit.inside);
            if let Some(hit) = hit {
                target = self.rocio.target(rocio::from_layer_local(hit.local), now);
            }
            let on_menu = hit.filter(|_| target != Target::Nothing);
            let tip = on_menu.map_or_else(
                || geometry::add(aim.position, geometry::scale(direction, BEAM_IDLE_LENGTH)),
                |hit| hit.point,
            );
            let eye = input.head.map_or([0.0; 3], |head| head.position);
            if let Some((pose, length)) = geometry::beam_pose(aim.position, tip, eye) {
                beam_quad = Some(OverlayQuad::new(BEAM, pose, [BEAM_WIDTH, length]));
            }
            if let Some(hit) = on_menu {
                let normal = geometry::rotate(self.panel_pose.orientation, [0.0, 0.0, 1.0]);
                cursor_quad = Some(OverlayQuad::new(
                    CURSOR,
                    RigidPose {
                        position: geometry::add(hit.point, geometry::scale(normal, CURSOR_LIFT)),
                        orientation: self.panel_pose.orientation,
                    },
                    [CURSOR_SIZE; 2],
                ));
            }
        }

        // Active hand's thumbstick: flick sideways to step through non-active
        // drops, click to choose (plan §3.5). Pointing directly at a drop or
        // moving back onto the lens hands focus back to the laser.
        let stick = input.inputs[buttons.hand].filter(|_| input.focused);
        let flick = stick.map_or(0.0, |input| input.thumbstick[0]);
        let click = stick.is_some_and(|input| {
            input.buttons_pressed & touch_plus_buttons::THUMBSTICK_CLICK as u16 != 0
        });
        let on_lens = matches!(target, Target::Lens(_));
        if matches!(target, Target::Bubble(_)) || (on_lens && !self.last_rocio_on_lens) {
            self.stick_focus = None;
        }
        self.last_rocio_on_lens = on_lens;
        if flick.abs() < STICK_REARM {
            self.stick_armed = true;
        } else if self.stick_armed && flick.abs() > STICK_STEP {
            self.stick_armed = false;
            let active = self.rocio.active();
            let current = self.stick_focus.or(self.rocio.hovered()).unwrap_or(active);
            let step = if flick > 0.0 {
                1
            } else {
                Bubble::ALL.len() - 1
            };
            let mut idx = (current.index() + step) % Bubble::ALL.len();
            if Bubble::ALL[idx] == active {
                idx = (idx + step) % Bubble::ALL.len();
            }
            self.stick_focus = Some(Bubble::ALL[idx]);
            self.emit_haptic(output, controller, 0.25, 6);
        }
        let pressed_stick = click && !self.stick_click;
        self.stick_click = click;

        let pressed = buttons.primary && !self.rocio_primary;
        self.rocio_primary = buttons.primary;
        let chosen = match target {
            Target::Lens(pixel) => {
                self.rocio.set_hovered(self.stick_focus, now);
                self.send_pointer(PointerInput {
                    position: Some(pixel),
                    primary: buttons.primary,
                    scroll: buttons.scroll,
                });
                self.stick_focus.filter(|_| pressed_stick)
            }
            Target::Bubble(bubble) => {
                self.rocio.set_hovered(Some(bubble), now);
                self.send_pointer(PointerInput {
                    position: None,
                    primary: buttons.primary,
                    scroll: 0.0,
                });
                pressed.then_some(bubble)
            }
            Target::Nothing => {
                self.rocio.set_hovered(self.stick_focus, now);
                self.send_pointer(PointerInput {
                    position: None,
                    primary: buttons.primary,
                    scroll: 0.0,
                });
                self.stick_focus.filter(|_| pressed_stick)
            }
        };
        if let Some(bubble) = chosen {
            if self.rocio.choose(bubble, now) {
                self.stick_focus = None;
                log::info!("SnailXR menu: drop {bubble:?} chosen");
            }
        }

        // The lens screen: hidden while the screens swap, then shown with
        // the lens bounce and the rise of the new screen. Composed BEFORE
        // BEAM and CURSOR so the laser dot always renders on top of the lens.
        let lens = self.rocio.lens(now);
        let wanted = if lens.visible {
            lens.screen
        } else {
            self.rocio.active()
        };
        if self.shown_bubble != Some(wanted) {
            self.renderer.select_bubble(wanted);
            self.shown_bubble = Some(wanted);
        }
        if lens.visible && self.atlas.is_some() {
            output.quads.push(OverlayQuad::new(
                PANEL,
                offset_pose(self.panel_pose, -rocio::LAYER_CENTER.x, lens.offset),
                PANEL_SIZE,
            ));
        }
        if let Some(beam) = beam_quad {
            output.quads.push(beam);
        }
        if let Some(cursor) = cursor_quad {
            output.quads.push(cursor);
        }

        // The liquid: every frame while something moves, every other frame
        // for the slow idle float (plan §2).
        let Some(atlas) = &self.atlas else {
            return;
        };
        self.goo_frames += 1;
        let settled = !self.rocio.animating(now) && !self.menu_theme.animating(now);
        let uniforms = match self.goo_uniforms {
            Some(uniforms)
                if settled
                    && !uniforms.has_wave()
                    && (self.rocio.reduce_motion() || self.goo_frames % 2 == 1) =>
            {
                uniforms
            }
            _ => {
                let scene = self
                    .rocio
                    .scene(self.menu_theme.current(), &atlas.layout, now);
                let lens = rocio::to_layer(Point::default());
                self.menu_theme.apply(scene, lens, now).uniforms()
            }
        };
        self.goo_uniforms = Some(uniforms);
        output.goo.push(GooQuad {
            layer: GOO_MENU,
            pose: self.panel_pose,
            size: rocio::GOO_SIZE_M,
            uniforms,
            brightness: 1.0,
        });
    }

    fn release_desktop_buttons(&mut self) {
        if let Some(desktop) = &self.desktop {
            if self.desktop_left {
                desktop.push_pointer_button(PointerButtonId::Left, false);
            }
            if self.desktop_right {
                desktop.push_pointer_button(PointerButtonId::Right, false);
            }
            if self.desktop_middle {
                desktop.push_pointer_button(PointerButtonId::Middle, false);
            }
        }
        self.desktop_left = false;
        self.desktop_right = false;
        self.desktop_middle = false;
        self.click.reset();
        self.click_hand = None;
    }

    fn release_desktop_pointer(&mut self) {
        self.release_desktop_buttons();
        self.pointer.release();
    }

    fn sync_keyboard_visual(&mut self) {
        let visual = self.keyboard.visual_state();
        if self.last_keyboard_visual.as_ref() != Some(&visual) {
            self.last_keyboard_visual = Some(visual.clone());
            self.renderer.request_keyboard(visual);
        }
    }

    fn sync_keyboard_bubble_visual(&mut self, hovered: bool, hover_morph: f32) {
        let morph_step = (hover_morph.clamp(0.0, 1.0)
            * f32::from(keyboard::KEYBOARD_BUBBLE_MORPH_STEPS))
        .round() as u8;
        let visual = keyboard::KeyboardBubbleVisualState {
            hovered,
            morph_step,
            language: self.ui_language,
            glass_blur: self.glass_blur,
        };
        if self.last_keyboard_bubble_visual != Some(visual) {
            self.last_keyboard_bubble_visual = Some(visual);
            self.renderer.request_keyboard_bubble(visual);
        }
    }

    fn release_keyboard(&mut self) {
        let events = self.keyboard.release_all();
        if let Some(desktop) = &self.desktop {
            for (key, pressed) in events {
                desktop.push_key_event(key, pressed);
            }
        }
        self.sync_keyboard_visual();
    }

    fn begin_hide_keyboard(&mut self) {
        self.release_keyboard();
        self.keyboard_presence.hide();
        if let Some(desktop) = &self.desktop {
            desktop.forget_keyboard_layout();
        }
    }

    /// Processes one hand's interaction with the virtual keyboard. Returns
    /// `true` when the `Hide` key was triggered.
    fn step_keyboard(
        &mut self,
        hand: usize,
        pixel: Option<[f32; 2]>,
        trigger: bool,
        dt: f32,
        output: &mut OverlayFrameOutput,
    ) -> bool {
        if pixel.is_some() {
            // The laser on the keyboard counts as using it: no idle close.
            self.keyboard_presence.note_activity();
        }
        let result = self.keyboard.update_with_dwell(hand, pixel, trigger, dt);
        if let Some(desktop) = &self.desktop {
            // Before any key, so the PC reads it with the layout on the keycaps.
            desktop.select_keyboard_layout(self.keyboard.keyboard_layout().host());
            for (key, pressed) in result.events {
                desktop.push_key_event(key, pressed);
            }
        }
        if let Some(ex) = &self.overlay_ex {
            if let Some(typing) = result.chatbox_typing {
                let flags = if typing {
                    snail_protocol::CHATBOX_FLAG_TYPING_ON
                } else {
                    snail_protocol::CHATBOX_FLAG_TYPING_OFF
                };
                ex.send_chatbox(flags, String::new());
            }
            if let Some(text) = result.chatbox_send {
                ex.send_chatbox(
                    snail_protocol::CHATBOX_FLAG_SEND_IMMEDIATELY
                        | snail_protocol::CHATBOX_FLAG_PLAY_SFX
                        | snail_protocol::CHATBOX_FLAG_TYPING_OFF,
                    text,
                );
            }
        }
        if matches!(
            result.top_action,
            Some(
                keyboard::KeyboardTopAction::ToggleLayout
                    | keyboard::KeyboardTopAction::ToggleDwell
            )
        ) {
            self.renderer.save_vr_desktop_prefs(
                self.vr_desktop_opacity,
                self.vr_desktop_curved,
                self.vr_desktop_locked,
                self.keyboard.keyboard_layout(),
                self.keyboard.dwell_enabled(),
                self.keyboard.dwell_delay_ms(),
            );
        }
        let controller = if result.hand == LEFT {
            ControllerId::LEFT
        } else {
            ControllerId::RIGHT
        };
        if result.key_pressed_haptic {
            self.emit_haptic(output, controller, 0.28, 12);
        } else if result.key_hovered_haptic {
            self.emit_haptic(output, controller, 0.09, 5);
        }
        if result.hide_requested {
            self.begin_hide_keyboard();
            true
        } else {
            false
        }
    }

    fn vr_desktop_default_size(&self) -> [f32; 2] {
        let width = VR_DESKTOP_DEFAULT_WIDTH;
        let default_aspect = 16.0_f32 / 9.0;
        let Some(desktop) = &self.desktop else {
            return [width, width / default_aspect];
        };
        let view = desktop.view();
        let monitor = view
            .showing
            .and_then(|id| view.monitors.iter().find(|m| m.id == id))
            .or_else(|| view.monitors.first());
        match monitor {
            Some(m) if m.width > 0 && m.height > 0 => {
                let aspect = (m.width as f32 / m.height as f32).clamp(0.5, 4.0);
                [width, width / aspect]
            }
            _ => [width, width / default_aspect],
        }
    }

    fn publish_vr_desktop(&mut self, reliable: bool) {
        let update = DesktopOverlayUpdate {
            visible: self.vr_desktop_open,
            // `0` follows whichever monitor is currently active on the server
            // (switchable from the Desktop tab via SourceSelect).
            source_id: 0,
            position: self.vr_desktop_pose.position,
            orientation: self.vr_desktop_pose.orientation,
            size: self.vr_desktop_size,
        };
        if !reliable
            && self
                .last_published_vr_overlay
                .is_some_and(|last| !overlay_changed_significantly(last, update))
        {
            return;
        }
        self.last_published_vr_overlay = Some(update);
        if let Some(desktop) = &self.desktop {
            desktop.publish_overlay(update, reliable);
        }
    }

    fn place_vr_desktop(&mut self, input: &OverlayFrameInput) {
        let head = input.head.unwrap_or(RigidPose::IDENTITY);
        // The Menu button, the watch's Monitor and Recenter share this placement:
        // where the user looks, also lying down (gaze recenter plan §2).
        let placed =
            geometry::place_in_gaze(head, VR_DESKTOP_DEFAULT_DISTANCE, VR_DESKTOP_DEFAULT_DROP);
        // Facing the eyes from below their line, as before.
        let orientation = geometry::screen_facing_head_with_roll(placed.position, head)
            .unwrap_or(placed.orientation);
        self.vr_desktop_pose = RigidPose {
            position: placed.position,
            orientation,
        };
        self.vr_desktop_size = self.vr_desktop_default_size();
        self.vr_desktop_generation = Some(input.reference_space_generation);
    }

    /// The zen bubble hangs beside the screen while desktop mode is on.
    fn zen_bubble_visible(&self) -> bool {
        self.desktop_mode && self.vr_desktop_open
    }

    /// Steps zen mode and the backdrop: fades, the sky and its scenery, the
    /// bubble look, the ambient sound and the rest of the PC game behind it.
    fn frame_zen(&mut self, dt: f32, input: &OverlayFrameInput, output: &mut OverlayFrameOutput) {
        if self.zen.is_active() && (!self.desktop_mode || self.open) {
            self.zen.leave();
        }
        let hovered = std::mem::take(&mut self.zen_hovered);
        let scenery = self
            .renderer
            .zen_scenery()
            .filter(|scenery| scenery.scene == self.zen.scene());
        // The room needs no painting: it is there as soon as it is asked for.
        let ready = !self.zen.scene().is_painted() || scenery.is_some();
        self.zen.set_sky_ready(ready);
        let frame = self.zen.step(dt);
        let backdrop = self.zen_backdrop.step(dt, ready);

        // The scene to paint: zen's own, or the saved one as a backdrop.
        let wanted = frame
            .scene
            .or_else(|| self.zen_backdrop.wanted().then(|| self.zen.scene()));
        let sync = &mut self.zen_state;
        // On the way to the room, the scene being left stays painted until it
        // has faded out; in the room nothing needs to be.
        let wanted = match wanted {
            Some(scene) if !scene.is_painted() => {
                sync.scene.filter(|_| self.zen.scene().is_painted())
            }
            other => other,
        };
        if sync.scene != wanted {
            self.renderer.set_zen_scene(wanted);
            sync.scene = wanted;
        }
        let bubble = zen_art::BubbleState {
            hovered,
            // Inside, a tap goes on to the other scene; outside, into this one.
            leads_to: if self.zen.is_entered() {
                self.zen.next_scene()
            } else {
                self.zen.scene()
            },
        };
        if sync.bubble != Some(bubble) {
            self.renderer.set_zen_bubble(bubble);
            sync.bubble = Some(bubble);
        }
        if sync.rest != frame.pause_video {
            self.renderer.set_zen_rest(frame.pause_video);
            sync.rest = frame.pause_video;
        }
        if self.zen_state.saved_scene != Some(self.zen.scene()) {
            self.renderer.set_zen_saved_scene(self.zen.scene());
            self.zen_state.saved_scene = Some(self.zen.scene());
        }
        let sync = &mut self.zen_state;
        if sync.ambient != frame.ambient {
            match frame.ambient {
                Some(kind) => self.zen_ambient.play(kind, ZEN_AMBIENT_VOLUME_PERCENT),
                None => self.zen_ambient.stop(),
            }
            sync.ambient = frame.ambient;
        }

        // Through a scene switch the dip to black wins over the backdrop.
        let opacity = if self.zen.is_switching() {
            frame.sky_opacity
        } else {
            frame.sky_opacity.max(backdrop)
        };
        if opacity <= 0.0 {
            if !self.zen.is_active() && backdrop <= 0.0 {
                self.zen_stage.reset();
            }
            return;
        }
        let hide_projection = frame.hide_projection || self.zen_backdrop.covers();
        if !self.zen.scene().is_painted() {
            output.passthrough = Some(PassthroughRequest {
                opacity,
                hide_projection,
                window: None,
                ..PassthroughRequest::default()
            });
            return;
        }
        let Some(scenery) = scenery else {
            return;
        };
        let mut layers = self.zen_stage.step(
            dt,
            scenery.scene,
            input.head,
            input.reference_space_generation,
        );
        let screen = input
            .desktop_shape
            .or_else(|| self.zen_bubble_visible().then(|| self.vr_desktop_shape()));
        if screen.is_some_and(|shape| !zen::screen_clears_windows(shape, input.head)) {
            layers.retain(|layer| layer.image != zen_art::WINDOWS);
        }
        output.sky = Some(SkyRequest {
            cube: scenery.sky.clone(),
            orientation: self.zen_stage.orientation(),
            opacity,
            hide_projection,
            scenery_images: scenery.images.clone(),
            scenery: layers,
        });
    }

    fn recenter_vr_desktop(&mut self, input: &OverlayFrameInput) {
        self.vr_desktop_free_orient = false;
        self.place_vr_desktop(input);
        self.publish_vr_desktop(true);
    }

    fn open_vr_desktop(&mut self, input: &OverlayFrameInput, output: &mut OverlayFrameOutput) {
        self.vr_desktop_open = true;
        self.vr_desktop_grab = None;
        self.vr_desktop_session_gen = self.desktop.as_ref().map(|d| d.session_generation());
        self.vr_was_aiming = [false; 2];
        self.vr_entry_blocked_mask = [0; 2];
        self.toolbar_presence.on_desktop_opened();
        self.toolbar_frame = desktop_toolbar::ToolbarPresenceFrame {
            reveal: 1.0,
            anchor: 0.0,
            screen: 0.0,
            reveal_step: 16,
            anchor_step: 0,
            screen_step: 0,
            visible: true,
            accepts_input: true,
        };
        self.toolbar_uniforms = None;
        self.place_vr_desktop(input);
        self.publish_vr_desktop(true);
        self.emit_haptic(output, ControllerId::LEFT, 0.45, 36);
        log::info!("SnailXR in-VR desktop overlay opened");
    }

    /// Desktop mode: the in-VR screen and keyboard open at once, VRChat is
    /// hidden (see `request_desktop_layer`) and the PC sees the user as away,
    /// so the avatar holds its last valid pose. Leaving restores the screen
    /// state from before.
    fn set_desktop_mode(
        &mut self,
        on: bool,
        input: &OverlayFrameInput,
        output: &mut OverlayFrameOutput,
    ) {
        if self.desktop_mode == on {
            return;
        }
        self.desktop_mode = on;
        if let Some(video) = &self.video {
            video.set_desktop_mode(on);
        }
        if on {
            self.desktop_mode_opened_screen = !self.vr_desktop_open;
            if !self.vr_desktop_open {
                self.keyboard_presence.show_immediate();
                self.open_vr_desktop(input, output);
            }
            self.emit_haptic(output, ControllerId::RIGHT, 0.45, 36);
            log::info!("SnailXR desktop mode on");
        } else {
            if std::mem::take(&mut self.desktop_mode_opened_screen) {
                self.close_vr_desktop(output);
            }
            self.emit_haptic(output, ControllerId::RIGHT, 0.25, 25);
            log::info!("SnailXR desktop mode off");
        }
    }

    fn close_vr_desktop(&mut self, output: &mut OverlayFrameOutput) {
        self.close_vr_desktop_with_hand(None, output);
    }

    fn close_vr_desktop_with_hand(
        &mut self,
        controller: Option<ControllerId>,
        output: &mut OverlayFrameOutput,
    ) {
        if !self.vr_desktop_open {
            return;
        }
        self.vr_desktop_open = false;
        self.vr_desktop_grab = None;
        self.vr_desktop_session_gen = None;
        self.vr_was_aiming = [false; 2];
        self.vr_entry_blocked_mask = [0; 2];
        self.hand_triggers = [TriggerLatch::default(); 2];
        self.toolbar_presence.reset();
        self.toolbar_frame = desktop_toolbar::ToolbarPresenceFrame {
            reveal: 0.0,
            anchor: 0.0,
            screen: 0.0,
            reveal_step: 0,
            anchor_step: 0,
            screen_step: 0,
            visible: false,
            accepts_input: false,
        };
        self.toolbar_uniforms = None;
        self.toolbar_dragging_opacity = [false; 2];
        self.toolbar_opacity_last_pct = [None; 2];
        self.toolbar_hovered = [None; 2];
        self.bubble_hovered_hand = [false; 2];
        self.keyboard_presence.snap_settled();
        self.sync_keyboard_bubble_visual(false, 0.0);
        self.release_desktop_pointer();
        self.release_keyboard();
        self.aim_filter.reset();
        self.publish_vr_desktop(true);
        self.emit_haptic(output, controller.unwrap_or(ControllerId::LEFT), 0.28, 18);
        log::info!("SnailXR in-VR desktop overlay closed");
    }

    /// Native desktop layer (`DESKTOP_LAYER_V1`): while the PC streams the
    /// in-VR desktop on its own, keep a surface of its size and show it at
    /// the screen pose once the decoder rendered a frame into it. The surface
    /// stays while the screen is closed, so the next opening only waits for a
    /// fresh frame instead of creating the surface and its decoder again.
    fn request_desktop_layer(&self, input: &OverlayFrameInput, output: &mut OverlayFrameOutput) {
        let Some(desktop) = &self.desktop else {
            return;
        };
        let layer = desktop.layer();
        layer.set_open(self.vr_desktop_open);
        if input.desktop_shape.is_some() {
            return;
        }
        if let Some((width, height)) = layer.wanted_surface() {
            // Only once the native layer really shows the screen: otherwise
            // hiding VRChat would leave nothing to look at.
            output.hide_projection = self.desktop_mode && layer.showing();
            output.surface_layer = Some(snail_openxr_client::SurfaceLayerRequest {
                width,
                height,
                pose: self.vr_desktop_pose,
                size: self.vr_desktop_size,
                curved: self.vr_desktop_curved,
                opacity: f32::from(self.vr_desktop_opacity) / 100.0,
                visible: layer.showing(),
            });
        }
    }

    fn persist_vr_desktop_prefs(&self) {
        self.renderer.save_vr_desktop_prefs(
            self.vr_desktop_opacity,
            self.vr_desktop_curved,
            self.vr_desktop_locked,
            self.keyboard.keyboard_layout(),
            self.keyboard.dwell_enabled(),
            self.keyboard.dwell_delay_ms(),
        );
    }

    /// Hangs the workspace dock beside `shape` for this frame and returns
    /// what the laser can hit: the dock and how far out it is.
    fn place_dock(&mut self, shape: DesktopShape) -> Option<(workspace_dock::DockPlacement, f32)> {
        let placement = workspace_dock::DockPlacement::beside(shape);
        self.dock_placement = Some(placement);
        self.dock_frame
            .accepts_input
            .then_some((placement, self.dock_frame.reveal))
    }

    /// Workspace dock: wakes on the screen's right edge, follows the lasers
    /// on its cards, switches the PC's workspace and draws itself.
    #[allow(clippy::too_many_arguments)]
    fn step_dock(
        &mut self,
        input: &OverlayFrameInput,
        targets: [DesktopTarget; 2],
        trigger_state: [(bool, bool); 2],
        beams: &mut [Option<OverlayQuad>; 2],
        cursors: &mut [Option<OverlayQuad>; 2],
        dt: f32,
        now_s: f64,
        output: &mut OverlayFrameOutput,
    ) {
        let Some(placement) = self.dock_placement.take() else {
            return;
        };
        // Not stepped for a while (menu open, screen closed): start hidden
        // instead of resuming an old animation.
        if now_s - self.dock_stepped_at > 0.25 {
            self.dock.reset();
            self.dock_frame = workspace_dock::DockFrame::HIDDEN;
            self.dock_hovered = [None; 2];
        }
        self.dock_stepped_at = now_s;
        let view = self.desktop.as_ref().map(|desktop| desktop.view());
        let workspaces = view
            .as_ref()
            .filter(|view| self.workspace_dock_enabled && view.workspaces_available)
            .map(|view| view.workspaces.as_slice())
            .unwrap_or_default();
        let cards = workspace_dock::layout(workspaces);
        let focused = workspaces.iter().find(|w| w.focused).map(|w| w.id);
        let eye = input.head.map_or([0.0; 3], |head| head.position);

        let mut wake = false;
        let mut hovered = [None; 2];
        for hand in [LEFT, RIGHT] {
            match targets[hand] {
                DesktopTarget::Dock { hit, pixel } => {
                    wake = true;
                    hovered[hand] =
                        workspace_dock::hit_test(&cards, pixel, self.dock_hovered[hand]);
                    if let Some(aim) = input.aim[hand] {
                        if let Some((pose, length)) =
                            geometry::beam_pose(aim.position, hit.point, eye)
                        {
                            beams[hand] = Some(OverlayQuad::new(BEAM, pose, [BEAM_WIDTH, length]));
                        }
                        let orientation = placement.orientation();
                        let normal = geometry::rotate(orientation, [0.0, 0.0, 1.0]);
                        cursors[hand] = Some(OverlayQuad::new(
                            CURSOR,
                            RigidPose {
                                position: geometry::add(
                                    hit.point,
                                    geometry::scale(normal, CURSOR_LIFT),
                                ),
                                orientation,
                            },
                            [CURSOR_SIZE; 2],
                        ));
                    }
                }
                DesktopTarget::Screen(hit) => wake |= placement.wakes(hit.uv),
                _ => {}
            }
            if hovered[hand].is_some() && hovered[hand] != self.dock_hovered[hand] {
                let controller = if hand == LEFT {
                    ControllerId::LEFT
                } else {
                    ControllerId::RIGHT
                };
                self.emit_haptic(output, controller, 0.10, 5);
            }
        }
        self.dock_hovered = hovered;

        let mouse_held = self.desktop_left
            || self.desktop_right
            || self.desktop_middle
            || self.click.is_engaged();
        let frame = self.dock.step(
            workspace_dock::DockInput {
                available: !cards.is_empty() && !self.zen.is_active(),
                suppressed: mouse_held || self.vr_desktop_grab.is_some(),
                wake,
                hovered,
                trigger_rising: [trigger_state[LEFT].1, trigger_state[RIGHT].1],
            },
            focused,
            dt,
            now_s,
        );
        self.dock_frame = frame;
        if let Some(id) = frame.switch_to {
            if self
                .desktop
                .as_ref()
                .is_some_and(|desktop| desktop.select_workspace(id))
            {
                let hand = if hovered[RIGHT] == Some(id) {
                    RIGHT
                } else {
                    LEFT
                };
                let controller = if hand == LEFT {
                    ControllerId::LEFT
                } else {
                    ControllerId::RIGHT
                };
                self.emit_haptic(output, controller, 0.35, 18);
            }
        }
        if !frame.visible {
            return;
        }
        // Re-read: a switch just moved the focus mark.
        let cards = self
            .desktop
            .as_ref()
            .map(|desktop| workspace_dock::layout(&desktop.view().workspaces))
            .unwrap_or(cards);
        let paint = workspace_dock::DockPaint::new(cards, &frame);
        if self.dock_painted.as_ref() != Some(&paint) {
            self.renderer.set_workspace_dock(paint.clone());
            self.dock_painted = Some(paint);
        }
        if let Some((pose, size, crop)) = placement.quad(frame.reveal) {
            output
                .quads
                .push(OverlayQuad::new(DOCK, pose, size).with_crop(crop));
        }
    }

    fn vr_desktop_shape(&self) -> DesktopShape {
        let native_layer_showing = self
            .desktop
            .as_ref()
            .is_some_and(|desktop| desktop.layer().showing());
        if self.vr_desktop_curved && native_layer_showing {
            snail_openxr_client::surface_layer_cylinder_shape(
                self.vr_desktop_pose,
                self.vr_desktop_size,
            )
        } else {
            DesktopShape::Quad {
                pose: self.vr_desktop_pose,
                size: self.vr_desktop_size,
            }
        }
    }

    fn vr_desktop_toolbar_z_offset(&self, width: f32) -> f32 {
        if !self.vr_desktop_curved {
            return 0.008;
        }
        if let DesktopShape::Cylinder {
            radius,
            central_angle,
            ..
        } = snail_openxr_client::surface_layer_cylinder_shape(
            self.vr_desktop_pose,
            self.vr_desktop_size,
        ) {
            let half_w = (width * 0.5).min(radius * (central_angle * 0.5).sin());
            let sagitta = radius - (radius * radius - half_w * half_w).max(0.0).sqrt();
            sagitta + 0.015
        } else {
            0.008
        }
    }

    fn vr_desktop_toolbar_quad(&self) -> (RigidPose, [f32; 2]) {
        let width = (self.vr_desktop_size[0] * 0.84).clamp(0.60, 1.20);
        let height = width / desktop_toolbar::TOOLBAR_ASPECT;
        let z_offset = self.vr_desktop_toolbar_z_offset(width);
        let y_gap = if self.vr_desktop_curved { 0.010 } else { 0.004 };
        let y_offset = self.vr_desktop_size[1] * 0.5 + height * 0.5 + y_gap;
        let pose = RigidPose {
            position: geometry::add(
                self.vr_desktop_pose.position,
                geometry::rotate(self.vr_desktop_pose.orientation, [0.0, y_offset, z_offset]),
            ),
            orientation: self.vr_desktop_pose.orientation,
        };
        (pose, [width, height])
    }

    /// Top-bezel hover zone strictly above the upper bezel (`y >= +h/2`) that wakes the toolbar.
    fn vr_desktop_toolbar_reveal_quad(&self) -> (RigidPose, [f32; 2]) {
        let width = self.vr_desktop_size[0].clamp(0.65, 1.40);
        let height = 0.095_f32;
        let z_offset = self.vr_desktop_toolbar_z_offset(width);
        let y_offset = self.vr_desktop_size[1] * 0.5 + height * 0.5;
        let pose = RigidPose {
            position: geometry::add(
                self.vr_desktop_pose.position,
                geometry::rotate(self.vr_desktop_pose.orientation, [0.0, y_offset, z_offset]),
            ),
            orientation: self.vr_desktop_pose.orientation,
        };
        (pose, [width, height])
    }

    fn toolbar_state(&self) -> desktop_toolbar::ToolbarState {
        let view = self.desktop.as_ref().map(|d| d.view());
        let monitors = view
            .as_ref()
            .map(|v| v.monitors.iter().map(|m| (m.id, m.name.clone())).collect())
            .unwrap_or_default();
        let active_source = view
            .as_ref()
            .and_then(|v| v.showing.or(v.active_source))
            .or_else(|| view.as_ref().and_then(|v| v.monitors.first().map(|m| m.id)));
        let loading = self
            .desktop
            .as_ref()
            .is_some_and(|d| d.layer().wanted_surface().is_some() && !d.layer().showing());
        let hovered = self.toolbar_hovered[RIGHT].or(self.toolbar_hovered[LEFT]);
        let pressed = self.toolbar_pressed[RIGHT].or(self.toolbar_pressed[LEFT]);
        desktop_toolbar::ToolbarState {
            monitors,
            active_source,
            keyboard_visible: self.keyboard_presence.is_showing_or_shown(),
            glass_blur: self.glass_blur,
            rotating: self.vr_desktop_free_orient,
            locked: self.vr_desktop_locked,
            curved: self.vr_desktop_curved,
            opacity_pct: self.vr_desktop_opacity,
            anchor: self.vr_desktop_anchor,
            loading,
            reveal_step: self.toolbar_frame.reveal_step,
            anchor_step: self.toolbar_frame.anchor_step,
            screen_step: self.toolbar_frame.screen_step,
            hovered,
            pressed,
            appearance: self.appearance,
            language: self.ui_language,
        }
    }

    fn sync_toolbar_visual(&mut self, use_goo: bool) {
        let next = self.toolbar_state();
        if use_goo {
            let atlas_state = next.atlas_state();
            if self.last_toolbar_atlas_state.as_ref() != Some(&atlas_state) {
                self.last_toolbar_atlas_state = Some(atlas_state.clone());
                self.renderer.request_toolbar_atlas(atlas_state);
            }
        } else if self.last_toolbar_state.as_ref() != Some(&next) {
            self.last_toolbar_state = Some(next.clone());
            self.renderer.request_toolbar(next);
        }
    }

    fn anchor_parent_pose(&self, input: &OverlayFrameInput) -> Option<RigidPose> {
        match self.vr_desktop_anchor {
            desktop_toolbar::DesktopAnchorMode::World => None,
            desktop_toolbar::DesktopAnchorMode::Head => input.head.filter(|_| input.focused),
            desktop_toolbar::DesktopAnchorMode::Hand => input.grip[LEFT].filter(|_| input.focused),
        }
    }

    fn capture_vr_desktop_anchor_offset(&mut self, input: &OverlayFrameInput) {
        if self.vr_desktop_anchor == desktop_toolbar::DesktopAnchorMode::World {
            self.vr_desktop_anchor_local = RigidPose::IDENTITY;
            return;
        }
        let Some(parent) = self.anchor_parent_pose(input) else {
            return;
        };
        let inv = geometry::conjugate(parent.orientation);
        self.vr_desktop_anchor_local = RigidPose {
            position: geometry::rotate(
                inv,
                geometry::sub(self.vr_desktop_pose.position, parent.position),
            ),
            orientation: geometry::mul_quat(inv, self.vr_desktop_pose.orientation),
        };
    }

    fn update_vr_desktop_anchor_pose(&mut self, input: &OverlayFrameInput) {
        if self.vr_desktop_grab.is_some() {
            return;
        }
        let Some(parent) = self.anchor_parent_pose(input) else {
            return;
        };
        let new_pos = geometry::add(
            parent.position,
            geometry::rotate(parent.orientation, self.vr_desktop_anchor_local.position),
        );
        let new_orient =
            geometry::mul_quat(parent.orientation, self.vr_desktop_anchor_local.orientation);
        self.vr_desktop_pose = RigidPose {
            position: new_pos,
            orientation: new_orient,
        };
        self.publish_vr_desktop(false);
    }

    fn apply_toolbar_action(
        &mut self,
        action: desktop_toolbar::ToolbarAction,
        hand: usize,
        input: &OverlayFrameInput,
        now_s: f64,
        output: &mut OverlayFrameOutput,
    ) {
        use desktop_toolbar::ToolbarAction as Act;
        let controller = if hand == LEFT {
            ControllerId::LEFT
        } else {
            ControllerId::RIGHT
        };
        let mut persist = false;
        match action {
            Act::SelectMonitor(id) => {
                if let Some(desktop) = &self.desktop {
                    let _ = desktop.select(id);
                }
                self.emit_haptic(output, controller, 0.30, 14);
            }
            Act::ToggleKeyboard => {
                if !self.keyboard_presence.toggle(now_s) {
                    self.release_keyboard();
                }
                self.emit_haptic(output, controller, 0.30, 14);
            }
            Act::ToggleRotate => {
                self.vr_desktop_free_orient = !self.vr_desktop_free_orient;
                if self.vr_desktop_free_orient {
                    self.vr_desktop_locked = false;
                    persist = true;
                }
                self.emit_haptic(output, controller, 0.30, 14);
            }
            Act::ToggleLock => {
                self.vr_desktop_locked = !self.vr_desktop_locked;
                if self.vr_desktop_locked {
                    self.vr_desktop_grab = None;
                }
                persist = true;
                self.emit_haptic(output, controller, 0.30, 14);
            }
            Act::ToggleCurve => {
                self.vr_desktop_curved = !self.vr_desktop_curved;
                let (showing, unavailable) = self.desktop.as_ref().map_or((false, false), |d| {
                    (d.layer().showing(), d.layer().is_unavailable())
                });
                log::info!(
                    "SnailXR in-VR desktop curved={} native_layer_showing={} native_layer_unavailable={}",
                    self.vr_desktop_curved,
                    showing,
                    unavailable
                );
                persist = true;
                self.emit_haptic(output, controller, 0.30, 14);
            }
            Act::SetOpacity(pct) => {
                let clamped = pct.clamp(25, 100);
                self.vr_desktop_opacity = clamped;
                let step = clamped / 5;
                if self.toolbar_opacity_last_pct[hand] != Some(step) {
                    self.toolbar_opacity_last_pct[hand] = Some(step);
                    self.emit_haptic(output, controller, 0.11, 5);
                }
            }
            Act::SetAnchor(mode) => {
                if self.vr_desktop_anchor != mode {
                    self.vr_desktop_anchor = mode;
                    self.capture_vr_desktop_anchor_offset(input);
                }
                self.emit_haptic(output, controller, 0.30, 14);
            }
            Act::Close => {
                self.close_vr_desktop_with_hand(Some(controller), output);
            }
        }
        if persist {
            self.persist_vr_desktop_prefs();
        }
    }

    /// MB-2: ORs the synthetic space-drag bits into the left controller's
    /// pressed buttons. Only with `SPACE_DRAG_V1` negotiated (the tracking
    /// packet drops them otherwise).
    fn append_space_drag_bits(&mut self, now_ns: u64, output: &mut OverlayFrameOutput) {
        let bits = self.space_drag.bits(now_ns);
        if bits == 0 || !self.streamers.space_drag_session {
            return;
        }
        if let Some(left) = output.forwarded_inputs[LEFT].as_mut() {
            left.buttons_pressed |= bits;
        }
    }

    /// The VR brightness (brightness plan): the loop dims the projection
    /// and the desktop screens; the keyboard, its bubble and the desktop
    /// toolbar (GPU or CPU fallback) are dimmed here.
    /// The menu, the watch, the lasers and their cursors keep full light.
    fn apply_brightness(&mut self, dt: f32, output: &mut OverlayFrameOutput) {
        let percent = self.sleep_dim.advance(self.brightness.percent(), dt);
        let scale = crate::settings::Brightness::scale_of(percent);
        output.brightness = snail_openxr_client::ContentBrightness::new(scale);
        for quad in &mut output.quads {
            if matches!(quad.layer, KEYBOARD | KEYBOARD_BUBBLE | TOOLBAR) {
                quad.brightness = scale;
            }
        }
        for quad in &mut output.goo {
            if quad.layer == GOO_TOOLBAR {
                quad.brightness = scale;
            }
        }
    }

    /// Debounces the blur source (on after 0.15 s, off after 0.5 s) so a late
    /// stream frame does not flash the panels solid, then applies
    /// setting && source to every glass surface.
    fn sync_glass_look(&mut self, source: bool, now_s: f64) {
        if source == self.glass_source {
            self.glass_source_flip_s = None;
        } else {
            let since = *self.glass_source_flip_s.get_or_insert(now_s);
            let hold = if source { 0.15 } else { 0.5 };
            if now_s - since >= hold {
                self.glass_source = source;
                self.glass_source_flip_s = None;
            }
        }
        let look = self.glass_blur_setting && self.glass_source;
        if look == self.glass_blur {
            return;
        }
        self.glass_blur = look;
        if let Some(face) = &self.watch_face {
            face.set_glass_blur(look);
        }
        self.keyboard.set_glass_blur(look);
        self.renderer.set_glass_blur_live(look);
        self.last_toolbar_state = None;
        self.last_toolbar_atlas_state = None;
        self.toolbar_uniforms = None;
    }

    /// Maps a pixel sub-rectangle inside a world quad to an inset `GlassBlurQuad`.
    fn subrect_blur_quad(
        panel_pose: RigidPose,
        panel_size: [f32; 2],
        panel_px: (u32, u32),
        subrect_px: Rect,
        radius_px: f32,
    ) -> GlassBlurQuad {
        let cw = (panel_px.0 as f32).max(1.0);
        let ch = (panel_px.1 as f32).max(1.0);
        let inset = 1.5_f32;
        let cx = subrect_px.x + subrect_px.w * 0.5;
        let cy = subrect_px.y + subrect_px.h * 0.5;
        let nx = cx / cw - 0.5;
        let ny = 0.5 - cy / ch;
        let offset = geometry::rotate(
            panel_pose.orientation,
            [nx * panel_size[0], ny * panel_size[1], 0.0],
        );
        let w_m = ((subrect_px.w - inset * 2.0).max(2.0) / cw) * panel_size[0];
        let h_m = ((subrect_px.h - inset * 2.0).max(2.0) / ch) * panel_size[1];
        let px_per_m = (cw / panel_size[0].max(1e-4) + ch / panel_size[1].max(1e-4)) * 0.5;
        let corner_radius_m = (radius_px - inset).max(0.0) / px_per_m.max(1.0);
        GlassBlurQuad {
            pose: RigidPose {
                position: geometry::add(panel_pose.position, offset),
                orientation: panel_pose.orientation,
            },
            size: [w_m, h_m],
            corner_radius_m,
            opacity: 1.0,
        }
    }

    /// Emits `KEYBOARD` and/or `KEYBOARD_BUBBLE` quads according to `presence`
    /// before any beams/cursors are pushed so lasers always render on top.
    fn push_keyboard_and_bubble_quads(
        anchor: KeyboardAnchor,
        presence: PresenceFrame,
        glass_blur: bool,
        output: &mut OverlayFrameOutput,
    ) {
        if let Some(k) = presence.keyboard {
            if k.opacity > 0.0 {
                let (pose, size) = anchor.rendered_keyboard(k);
                output
                    .quads
                    .push(OverlayQuad::new(KEYBOARD, pose, size).with_opacity(k.opacity));
                if glass_blur {
                    let q = Self::subrect_blur_quad(
                        pose,
                        size,
                        (keyboard::KEYBOARD_WIDTH, keyboard::KEYBOARD_HEIGHT),
                        keyboard::WINDOW_RECT,
                        36.0,
                    )
                    .with_opacity(k.opacity);
                    if output.glass_blur_quads.len() < MAX_GLASS_BLUR_QUADS {
                        output.glass_blur_quads.push(q);
                    }
                }
            }
        }
        if let Some(b) = presence.bubble {
            if b.opacity > 0.0 {
                let (pose, quad_size, _) = anchor.rendered_bubble(b);
                output.quads.push(
                    OverlayQuad::new(KEYBOARD_BUBBLE, pose, quad_size).with_opacity(b.opacity),
                );
            }
        }
    }

    fn push_arpa_blur_quads(
        panel_pose: RigidPose,
        size: [f32; 2],
        blur_scale: f32,
        opacity: f32,
        out: &mut Vec<GlassBlurQuad>,
    ) {
        let px = arpa::PANEL_PX;
        let close_rect = Rect::new(
            arpa::vision_draw::CHROME_CX - 18.0,
            arpa::vision_draw::CHROME_Y - 18.0,
            36.0,
            36.0,
        );
        for (rect, r) in [
            (arpa::vision_draw::TAB_BAR_RECT, 34.0),
            (arpa::vision_draw::MAIN_WINDOW_RECT, 36.0),
            (close_rect, 18.0),
        ] {
            if out.len() < MAX_GLASS_BLUR_QUADS {
                out.push(
                    Self::subrect_blur_quad(panel_pose, size, px, rect, r * blur_scale)
                        .with_opacity(opacity),
                );
            }
        }
    }

    /// Two-handed laser, cursor, `POINTER_V1`, `KEYBOARD_V1`, and keyboard-bubble
    /// routing while the menu is closed and a virtual desktop screen is visible
    /// (standalone or in-VR).
    #[allow(clippy::too_many_arguments)]
    fn point_desktop(
        &mut self,
        input: &OverlayFrameInput,
        anchor: Option<KeyboardAnchor>,
        presence: PresenceFrame,
        targets: [DesktopTarget; 2],
        dt: f32,
        now_s: f64,
        output: &mut OverlayFrameOutput,
        in_vr_overlay: bool,
    ) {
        let mut beams: [Option<OverlayQuad>; 2] = [None, None];
        let mut cursors: [Option<OverlayQuad>; 2] = [None, None];
        let eye = input.head.map_or([0.0; 3], |head| head.position);

        // 1. Per-hand trigger latches for independent keyboard & bubble input.
        let mut trigger_state = [(false, false); 2];
        for hand in [LEFT, RIGHT] {
            if input.focused && input.aim[hand].is_some() {
                let raw = input.inputs[hand].map_or(0.0, |c| c.trigger);
                trigger_state[hand] = self.hand_triggers[hand].update(raw);
            } else {
                self.hand_triggers[hand].reset();
            }
        }

        // 2. Collapsed keyboard bubble hover & tap (either hand can tap it).
        let bubble_hovered = presence.accepts_bubble_input
            && targets
                .iter()
                .any(|t| matches!(t, DesktopTarget::Bubble(_)));
        self.keyboard_presence
            .set_bubble_hovered(bubble_hovered, now_s);
        // Also while the bubble forms under a closing keyboard or bursts
        // open, so its texture is the resting orb from the first frame.
        if let Some(b) = presence.bubble {
            let hovered = if presence.accepts_bubble_input {
                bubble_hovered
            } else {
                b.hovered
            };
            self.sync_keyboard_bubble_visual(hovered, b.hover_morph);
        }
        let mut bubble_tapped = false;
        let mut new_bubble_hovered = [false; 2];
        if let (Some(anchor), Some(bubble_tf)) = (anchor, presence.bubble) {
            if presence.accepts_bubble_input {
                let (bubble_pose, _, _) = anchor.rendered_bubble(bubble_tf);
                let bubble_normal = geometry::rotate(bubble_pose.orientation, [0.0, 0.0, 1.0]);
                for hand in [LEFT, RIGHT] {
                    if let DesktopTarget::Bubble(hit) = targets[hand] {
                        new_bubble_hovered[hand] = true;
                        let controller = if hand == LEFT {
                            ControllerId::LEFT
                        } else {
                            ControllerId::RIGHT
                        };
                        if !self.bubble_hovered_hand[hand] {
                            self.emit_haptic(output, controller, 0.10, 5);
                        }
                        if let Some(aim) = input.aim[hand] {
                            if let Some((pose, length)) =
                                geometry::beam_pose(aim.position, hit.point, eye)
                            {
                                beams[hand] =
                                    Some(OverlayQuad::new(BEAM, pose, [BEAM_WIDTH, length]));
                            }
                            cursors[hand] = Some(OverlayQuad::new(
                                CURSOR,
                                RigidPose {
                                    position: geometry::add(
                                        hit.point,
                                        geometry::scale(bubble_normal, CURSOR_LIFT),
                                    ),
                                    orientation: bubble_pose.orientation,
                                },
                                [CURSOR_SIZE; 2],
                            ));
                        }
                        let entry_blocked = if in_vr_overlay {
                            self.vr_entry_blocked_mask[hand]
                        } else {
                            0
                        };
                        let (_, rising) = trigger_state[hand];
                        if !bubble_tapped && rising && (entry_blocked & ENTRY_MASK_TRIGGER == 0) {
                            bubble_tapped = true;
                            self.keyboard_presence.show(now_s);
                            self.emit_haptic(output, controller, 0.26, 14);
                        }
                    }
                }
            }
        }
        self.bubble_hovered_hand = new_bubble_hovered;

        // 2b. The zen bubble: into the scene, or on to the next one.
        if self.zen_bubble_visible() {
            let (zen_pose, _) = zen::bubble_beside(self.vr_desktop_shape());
            let zen_normal = geometry::rotate(zen_pose.orientation, [0.0, 0.0, 1.0]);
            let mut zen_tapped = false;
            for hand in [LEFT, RIGHT] {
                let DesktopTarget::Zen(hit) = targets[hand] else {
                    continue;
                };
                if let Some(aim) = input.aim[hand] {
                    if let Some((pose, length)) = geometry::beam_pose(aim.position, hit.point, eye)
                    {
                        beams[hand] = Some(OverlayQuad::new(BEAM, pose, [BEAM_WIDTH, length]));
                    }
                    cursors[hand] = Some(OverlayQuad::new(
                        CURSOR,
                        RigidPose {
                            position: geometry::add(
                                hit.point,
                                geometry::scale(zen_normal, CURSOR_LIFT),
                            ),
                            orientation: zen_pose.orientation,
                        },
                        [CURSOR_SIZE; 2],
                    ));
                }
                let entry_blocked = if in_vr_overlay {
                    self.vr_entry_blocked_mask[hand]
                } else {
                    0
                };
                let (_, rising) = trigger_state[hand];
                if !zen_tapped && rising && (entry_blocked & ENTRY_MASK_TRIGGER == 0) {
                    zen_tapped = true;
                    self.zen.tap();
                    let controller = if hand == LEFT {
                        ControllerId::LEFT
                    } else {
                        ControllerId::RIGHT
                    };
                    self.emit_haptic(output, controller, 0.3, 20);
                }
            }
        }

        // 3. Independent two-handed virtual keyboard input.
        if presence.accepts_keyboard_input {
            if let Some(anchor) = anchor {
                let kbd_normal = geometry::rotate(anchor.kbd_pose.orientation, [0.0, 0.0, 1.0]);
                let mut hide_triggered = false;
                for hand in [LEFT, RIGHT] {
                    let entry_blocked = if in_vr_overlay {
                        self.vr_entry_blocked_mask[hand]
                    } else {
                        0
                    };
                    let (pressed, _) = trigger_state[hand];
                    let trigger_now = pressed && (entry_blocked & ENTRY_MASK_TRIGGER == 0);
                    if let DesktopTarget::Keyboard { hit, pixel } = targets[hand] {
                        if let Some(aim) = input.aim[hand] {
                            if let Some((pose, length)) =
                                geometry::beam_pose(aim.position, hit.point, eye)
                            {
                                beams[hand] =
                                    Some(OverlayQuad::new(BEAM, pose, [BEAM_WIDTH, length]));
                            }
                            cursors[hand] = Some(OverlayQuad::new(
                                CURSOR,
                                RigidPose {
                                    position: geometry::add(
                                        hit.point,
                                        geometry::scale(kbd_normal, CURSOR_LIFT),
                                    ),
                                    orientation: anchor.kbd_pose.orientation,
                                },
                                [CURSOR_SIZE; 2],
                            ));
                        }
                        if !hide_triggered {
                            hide_triggered =
                                self.step_keyboard(hand, Some(pixel), trigger_now, dt, output);
                        }
                    } else if !hide_triggered {
                        let tracked_trigger = if input.focused && input.aim[hand].is_some() {
                            trigger_now
                        } else {
                            false
                        };
                        self.step_keyboard(hand, None, tracked_trigger, dt, output);
                    }
                }
                if !hide_triggered {
                    self.sync_keyboard_visual();
                }
            }
        }

        // 3b. Floating Desktop Toolbar interaction (when in-VR overlay is open).
        if in_vr_overlay {
            let (tb_pose, tb_size) = self.vr_desktop_toolbar_quad();
            let tb_normal = geometry::rotate(tb_pose.orientation, [0.0, 0.0, 1.0]);
            let tb_snapshot = self.toolbar_state();
            for hand in [LEFT, RIGHT] {
                let entry_blocked = self.vr_entry_blocked_mask[hand];
                let (pressed, rising) = trigger_state[hand];
                let allowed_pressed = pressed && (entry_blocked & ENTRY_MASK_TRIGGER == 0);
                let allowed_rising = rising && (entry_blocked & ENTRY_MASK_TRIGGER == 0);

                if allowed_pressed && self.toolbar_dragging_opacity[hand] {
                    if let Some(aim) = input.aim[hand] {
                        let dir = geometry::rotate(aim.orientation, [0.0, 0.0, -1.0]);
                        if let Some(hit) =
                            geometry::ray_hit_quad(aim.position, dir, tb_pose, tb_size)
                        {
                            let px = geometry::local_to_pixel(
                                hit.local,
                                tb_size,
                                [
                                    desktop_toolbar::TOOLBAR_WIDTH,
                                    desktop_toolbar::TOOLBAR_HEIGHT,
                                ],
                            );
                            let pct = desktop_toolbar::opacity_from_x_frame(
                                &tb_snapshot,
                                self.toolbar_frame,
                                px[0],
                            );
                            let act = desktop_toolbar::ToolbarAction::SetOpacity(pct);
                            self.toolbar_hovered[hand] =
                                Some(desktop_toolbar::ToolbarHover::Action(act));
                            self.toolbar_pressed[hand] = Some(act);
                            self.apply_toolbar_action(act, hand, input, now_s, output);
                            if let Some((pose, length)) =
                                geometry::beam_pose(aim.position, hit.point, eye)
                            {
                                beams[hand] =
                                    Some(OverlayQuad::new(BEAM, pose, [BEAM_WIDTH, length]));
                            }
                            cursors[hand] = Some(OverlayQuad::new(
                                CURSOR,
                                RigidPose {
                                    position: geometry::add(
                                        hit.point,
                                        geometry::scale(tb_normal, CURSOR_LIFT),
                                    ),
                                    orientation: tb_pose.orientation,
                                },
                                [CURSOR_SIZE; 2],
                            ));
                            continue;
                        }
                    }
                }

                if let DesktopTarget::Toolbar { hit, pixel } = targets[hand] {
                    let hovered = desktop_toolbar::hit_test_frame(
                        &tb_snapshot,
                        self.toolbar_frame,
                        pixel[0],
                        pixel[1],
                    );
                    let prev_hovered = self.toolbar_hovered[hand];
                    self.toolbar_hovered[hand] = hovered;
                    if hovered.is_some() && hovered != prev_hovered {
                        let controller = if hand == LEFT {
                            ControllerId::LEFT
                        } else {
                            ControllerId::RIGHT
                        };
                        self.emit_haptic(output, controller, 0.10, 5);
                    }
                    self.toolbar_pressed[hand] = if allowed_pressed {
                        match hovered {
                            Some(desktop_toolbar::ToolbarHover::Action(action)) => Some(action),
                            _ => None,
                        }
                    } else {
                        None
                    };
                    if let Some(aim) = input.aim[hand] {
                        if let Some((pose, length)) =
                            geometry::beam_pose(aim.position, hit.point, eye)
                        {
                            beams[hand] = Some(OverlayQuad::new(BEAM, pose, [BEAM_WIDTH, length]));
                        }
                        cursors[hand] = Some(OverlayQuad::new(
                            CURSOR,
                            RigidPose {
                                position: geometry::add(
                                    hit.point,
                                    geometry::scale(tb_normal, CURSOR_LIFT),
                                ),
                                orientation: tb_pose.orientation,
                            },
                            [CURSOR_SIZE; 2],
                        ));
                    }
                    if let Some(desktop_toolbar::ToolbarHover::Action(action)) = hovered {
                        if matches!(action, desktop_toolbar::ToolbarAction::SetOpacity(_)) {
                            if allowed_rising {
                                self.toolbar_dragging_opacity[hand] = true;
                                self.apply_toolbar_action(action, hand, input, now_s, output);
                            }
                        } else if allowed_rising {
                            self.apply_toolbar_action(action, hand, input, now_s, output);
                        }
                    }
                    if !pressed && self.toolbar_dragging_opacity[hand] {
                        self.toolbar_dragging_opacity[hand] = false;
                        self.toolbar_opacity_last_pct[hand] = None;
                        self.persist_vr_desktop_prefs();
                    }
                } else {
                    self.toolbar_hovered[hand] = None;
                    self.toolbar_pressed[hand] = None;
                    if !pressed && self.toolbar_dragging_opacity[hand] {
                        self.toolbar_dragging_opacity[hand] = false;
                        self.toolbar_opacity_last_pct[hand] = None;
                        self.persist_vr_desktop_prefs();
                    }
                }
            }
        } else {
            self.toolbar_hovered = [None; 2];
            self.toolbar_pressed = [None; 2];
            self.toolbar_dragging_opacity = [false; 2];
            self.toolbar_opacity_last_pct = [None; 2];
        }

        // 3c. Workspace dock beside the screen (`WORKSPACES_V1`).
        self.step_dock(
            input,
            targets,
            trigger_state,
            &mut beams,
            &mut cursors,
            dt,
            now_s,
            output,
        );

        // 4. Single-cursor desktop mouse routing: a hand aiming at the keyboard
        //    or bubble never steals the mouse from the other hand, and an active
        //    click/drag locks mouse hand ownership until released.
        let on_kbd_or_bubble = [
            targets[LEFT].is_keyboard_or_bubble(),
            targets[RIGHT].is_keyboard_or_bubble(),
        ];
        let any_on_kbd_or_bubble = on_kbd_or_bubble[LEFT] || on_kbd_or_bubble[RIGHT];
        let mut click_engaged = self.desktop_left
            || self.desktop_right
            || self.desktop_middle
            || self.click.is_engaged();
        let toolbar_dragging = self.toolbar_dragging_opacity;
        if click_engaged
            && (on_kbd_or_bubble[self.pointer.hand()] || toolbar_dragging[self.pointer.hand()])
        {
            self.release_desktop_buttons();
            click_engaged = false;
        }
        let lock_mouse_hand = click_engaged
            && !on_kbd_or_bubble[self.pointer.hand()]
            && !toolbar_dragging[self.pointer.hand()];
        let mouse_available = [LEFT, RIGHT].map(|hand| {
            if !input.focused
                || input.aim[hand].is_none()
                || on_kbd_or_bubble[hand]
                || toolbar_dragging[hand]
            {
                return false;
            }
            if in_vr_overlay || any_on_kbd_or_bubble {
                matches!(targets[hand], DesktopTarget::Screen(_))
                    || (click_engaged && hand == self.pointer.hand())
            } else {
                true
            }
        });
        let any_mouse_available = mouse_available[LEFT] || mouse_available[RIGHT];

        if any_mouse_available {
            let buttons =
                self.pointer
                    .update_with_lock(input.inputs, mouse_available, dt, lock_mouse_hand);
            let mouse_hand = buttons.hand;
            let entry_blocked = if in_vr_overlay {
                self.vr_entry_blocked_mask[mouse_hand]
            } else {
                0
            };
            if let Some(aim) =
                input.aim[mouse_hand].filter(|_| input.focused && !on_kbd_or_bubble[mouse_hand])
            {
                let hit = match targets[mouse_hand] {
                    DesktopTarget::Screen(h) => Some(h),
                    _ => None,
                };
                if in_vr_overlay && hit.is_none() && !click_engaged {
                    self.release_desktop_pointer();
                } else {
                    let direction = geometry::rotate(aim.orientation, [0.0, 0.0, -1.0]);
                    // Freeze the cursor while a click is made; holding drags.
                    if self.click_hand != Some(mouse_hand) {
                        self.click.reset();
                        self.click_hand = Some(mouse_hand);
                    }
                    let anchored = self.click.has_anchor();
                    let ctrl = input.inputs[mouse_hand];
                    let trigger_entry_ok = entry_blocked & ENTRY_MASK_TRIGGER == 0;
                    let trigger_allowed = trigger_entry_ok && !self.pointer.waiting_for_release();
                    let left_now = buttons.primary
                        && trigger_entry_ok
                        && (hit.is_some() || self.desktop_left || anchored);
                    // In VR overlay mode, grip is reserved exclusively for moving the screen;
                    // right-click stays on A / X.
                    let right_raw = ctrl.is_some_and(|c| {
                        (!in_vr_overlay && c.grip >= 0.6)
                            || (c.buttons_pressed
                                & (touch_plus_buttons::A | touch_plus_buttons::X) as u16
                                != 0)
                    });
                    let right_now = right_raw
                        && (entry_blocked & ENTRY_MASK_RIGHT_CLICK == 0)
                        && (hit.is_some() || self.desktop_right || anchored);
                    // The right stick click is the desktop-mode / menu gesture
                    // while the overlay is up, so it is no middle click there.
                    let stick_is_gesture = in_vr_overlay && mouse_hand == RIGHT;
                    let middle_raw = !stick_is_gesture
                        && ctrl.is_some_and(|c| {
                            c.buttons_pressed & touch_plus_buttons::THUMBSTICK_CLICK as u16 != 0
                        });
                    let middle_now = middle_raw
                        && (entry_blocked & ENTRY_MASK_MIDDLE_CLICK == 0)
                        && (hit.is_some() || self.desktop_middle || anchored);

                    let click = self.click.update(ClickInput {
                        now_s,
                        direction,
                        hit: hit.map(CursorPoint::from),
                        trigger: ctrl.map_or(0.0, |c| c.trigger),
                        trigger_allowed,
                        want: [left_now, right_now, middle_now],
                        held: [self.desktop_left, self.desktop_right, self.desktop_middle],
                    });
                    if click.drag_started {
                        let controller = if mouse_hand == LEFT {
                            ControllerId::LEFT
                        } else {
                            ControllerId::RIGHT
                        };
                        self.emit_haptic(output, controller, 0.1, 10);
                    }

                    if !in_vr_overlay || click.cursor.is_some() {
                        let tip = click.cursor.map(|c| c.point).unwrap_or_else(|| {
                            geometry::add(
                                aim.position,
                                geometry::scale(direction, BEAM_IDLE_LENGTH),
                            )
                        });
                        if let Some((pose, length)) = geometry::beam_pose(aim.position, tip, eye) {
                            beams[mouse_hand] =
                                Some(OverlayQuad::new(BEAM, pose, [BEAM_WIDTH, length]));
                        }
                    }
                    if let Some(c) = click.cursor {
                        cursors[mouse_hand] = Some(OverlayQuad::new(
                            CURSOR,
                            RigidPose {
                                position: geometry::add(
                                    c.point,
                                    geometry::scale(c.normal, CURSOR_LIFT),
                                ),
                                orientation: c.orientation,
                            },
                            [CURSOR_SIZE; 2],
                        ));
                    }

                    let [left_now, right_now, middle_now] = click.buttons;
                    if let Some(desktop) = &self.desktop {
                        if let Some([u, v]) = click.motion {
                            desktop.push_pointer_motion(u, v);
                        }
                        if left_now != self.desktop_left {
                            desktop.push_pointer_button(PointerButtonId::Left, left_now);
                        }
                        if right_now != self.desktop_right {
                            desktop.push_pointer_button(PointerButtonId::Right, right_now);
                        }
                        if middle_now != self.desktop_middle {
                            desktop.push_pointer_button(PointerButtonId::Middle, middle_now);
                        }
                        if hit.is_some() {
                            let stick_x = ctrl.map_or(0.0, |c| c.thumbstick[0]);
                            let defl_x = ((stick_x.abs() - 0.25) / 0.75).max(0.0);
                            let dt_clamped = if dt.is_finite() {
                                dt.clamp(0.0, 0.1)
                            } else {
                                0.0
                            };
                            let dx = stick_x.signum() * defl_x * 6.0 * dt_clamped;
                            let dy = buttons.scroll;
                            if dx.abs() > 1e-4 || dy.abs() > 1e-4 {
                                desktop.push_pointer_scroll(dx, dy);
                            }
                        }
                    }
                    self.desktop_left = left_now;
                    self.desktop_right = right_now;
                    self.desktop_middle = middle_now;
                }
            } else {
                self.release_desktop_buttons();
            }
        } else {
            self.release_desktop_buttons();
        }

        // 5. Emit beams before cursors. Right hand (or sole hand) uses BEAM/CURSOR;
        //    left hand uses BEAM_2/CURSOR_2 whenever both hands are visible.
        let both_beams = beams[LEFT].is_some() && beams[RIGHT].is_some();
        if let Some(mut beam) = beams[RIGHT] {
            beam.layer = BEAM;
            output.quads.push(beam);
        }
        if let Some(mut beam) = beams[LEFT] {
            beam.layer = if both_beams { BEAM_2 } else { BEAM };
            output.quads.push(beam);
        }
        let both_cursors = cursors[LEFT].is_some() && cursors[RIGHT].is_some();
        if let Some(mut cursor) = cursors[RIGHT] {
            cursor.layer = CURSOR;
            output.quads.push(cursor);
        }
        if let Some(mut cursor) = cursors[LEFT] {
            cursor.layer = if both_cursors { CURSOR_2 } else { CURSOR };
            output.quads.push(cursor);
        }
    }

    fn send_pointer(&mut self, input: PointerInput) {
        if self.last_pointer != Some(input) || input.scroll != 0.0 {
            self.renderer.send_pointer(input);
            self.last_pointer = Some(input);
        }
    }

    /// Progress ring above the right controller while B is being held.
    fn ring(&mut self, input: &OverlayFrameInput, fill: f32, output: &mut OverlayFrameOutput) {
        let step = ((fill.clamp(0.0, 1.0) * f32::from(RING_STEPS)) as u16).min(RING_STEPS);
        if self.requested_ring != Some(step) {
            self.renderer.request_ring(Some(step));
            self.requested_ring = Some(step);
        }
        let ready = self
            .renderer
            .ring_image()
            .is_some_and(|(painted, _)| painted.abs_diff(step) <= 2);
        let (Some(aim), Some(head)) = (input.aim[RIGHT], input.head) else {
            return;
        };
        let center = geometry::add(aim.position, [0.0, RING_LIFT, 0.0]);
        if let (true, Some(pose)) = (ready, geometry::billboard(center, head.position)) {
            output
                .quads
                .push(OverlayQuad::new(RING, pose, [RING_DIAMETER; 2]));
        }
    }
}

impl MenuOverlay {
    /// Tells the menu thread about refresh-rate changes and applies the
    /// saved rate once the runtime has listed the supported ones.
    fn follow_refresh(&mut self, refresh: DisplayRefresh, output: &mut OverlayFrameOutput) {
        if self.reported_refresh != Some(refresh) {
            self.reported_refresh = Some(refresh);
            self.renderer.set_display_refresh(refresh);
            if refresh.current_hz.is_finite() && refresh.current_hz >= 45.0 {
                let millihz = (refresh.current_hz * 1_000.0).round() as u32;
                if let Some(video) = &self.video {
                    video.set_headset_refresh_millihz(millihz);
                }
            }
        }
        if refresh.supported().is_empty() {
            return;
        }
        if let Some(saved) = self.startup_refresh.take() {
            match refresh.matching(saved) {
                Some(rate) if output.request_refresh_hz.is_none() => {
                    output.request_refresh_hz = Some(rate);
                }
                Some(_) => {}
                None => log::warn!(
                    "SnailXR menu: saved refresh rate {saved} Hz is not supported ({:?})",
                    refresh.supported()
                ),
            }
        }
    }
}

/// Starts the thread painting the watch face; `None` (logged) if it cannot.
fn spawn_watch_face(
    appearance: Appearance,
    clock: crate::settings::ClockFormat,
    battery: Option<BatterySource>,
) -> Option<WatchFaceThread> {
    WatchFaceThread::spawn(appearance, clock, battery)
        .map_err(|error| log::error!("SnailXR watch unavailable: {error}"))
        .ok()
}

/// Display time in seconds, the clock of `snail_ui::motion`.
fn seconds(input: &OverlayFrameInput) -> f64 {
    input.display_time.as_nanos() as f64 * 1e-9
}

/// `pose` moved `right` metres along its +X and `down` metres along its -Y.
fn offset_pose(pose: RigidPose, right: f32, down: f32) -> RigidPose {
    RigidPose {
        position: geometry::add(
            pose.position,
            geometry::rotate(pose.orientation, [right, -down, 0.0]),
        ),
        orientation: pose.orientation,
    }
}

/// The Streamers settings (29–36) of a snapshot, when the PC lists them.
/// Sends what the «Tracking» panel asked for.
fn apply_tracking_action(
    ui: &mut StreamersUi,
    action: tracking::TrackingAction,
    now: f64,
    changes: &mut Vec<snail_protocol::SettingEntry>,
) {
    use tracking::TrackingAction;
    match action {
        TrackingAction::Setting(entry) => changes.push(entry),
        TrackingAction::Body(request) => {
            if let Some(remote) = &ui.remote {
                if let Err(refused) = remote.request_body(request) {
                    log::warn!("SnailXR tracking: body {request:?} not sent: {refused:?}");
                }
            }
        }
        TrackingAction::Tracking(request) => {
            if let Some(remote) = &ui.remote {
                if let Err(refused) = remote.request_tracking(request) {
                    log::warn!("SnailXR tracking: {request:?} not sent: {refused:?}");
                }
            }
        }
        TrackingAction::Fold => ui.bubble.close(now),
    }
}

fn streamers_values(snapshot: &crate::remote_settings::RemoteSnapshot) -> Option<StreamersValues> {
    use snail_protocol::{SettingId, SettingValue};
    let bool_of = |id| match snapshot.get(id)?.value {
        SettingValue::Bool(value) => Some(value),
        _ => None,
    };
    let enum_of = |id| match snapshot.get(id)?.value {
        SettingValue::Enum(value) => Some(value),
        _ => None,
    };
    Some(StreamersValues {
        clips: bool_of(SettingId::CLIPS_ENABLED)?,
        seconds: enum_of(SettingId::CLIP_SECONDS)?,
        quality: enum_of(SettingId::CLIP_QUALITY)?,
        codec: enum_of(SettingId::CLIP_CODEC)?,
        mic: bool_of(SettingId::CLIP_MIC)?,
        mirror: bool_of(SettingId::MIRROR_ENABLED)?,
        resolution: enum_of(SettingId::SPECTATOR_RESOLUTION)?,
        view: enum_of(SettingId::SPECTATOR_VIEW)?,
    })
}

fn streamers_control_enabled(
    control: Control,
    values: StreamersValues,
    codecs: u8,
    space_drag_session: bool,
) -> bool {
    match control {
        Control::SpaceDrag => space_drag_session,
        Control::Save => values.clips,
        Control::Codec(index) => codecs & (1 << index) != 0,
        _ => true,
    }
}

/// What a press on `control` changes.
fn streamers_press(
    ui: &mut StreamersUi,
    hand: usize,
    control: streamers_face::ControlHit,
    values: StreamersValues,
    now: f64,
    changes: &mut Vec<snail_protocol::SettingEntry>,
) {
    use snail_protocol::{SettingEntry, SettingId, SettingValue};
    let mut next = values;
    let mut set = |id, value| changes.push(SettingEntry { id, value });
    match control.control {
        Control::Fold => {
            ui.bubble.close(now);
            ui.help = false;
            return;
        }
        Control::Help => {
            ui.help = !ui.help;
            return;
        }
        Control::SpaceDrag => {
            ui.space_drag = !ui.space_drag;
            ui.space_drag_changed = Some(ui.space_drag);
            return;
        }
        Control::Save => {
            if !values.clips {
                return;
            }
            if let Some(remote) = &ui.remote {
                match remote.request_clip_save() {
                    Ok(request) => {
                        ui.save_request = Some(request);
                        ui.save = SaveView::Saving;
                        ui.save_done_at = None;
                    }
                    Err(crate::remote_settings::UpdateRefused::Busy)
                        if ui.save_request.is_some() =>
                    {
                        ui.save = SaveView::Saving;
                        ui.save_done_at = None;
                    }
                    Err(_) => {
                        ui.save = SaveView::Busy;
                        ui.save_done_at = Some(now);
                    }
                }
            }
            return;
        }
        Control::ClipsToggle => {
            next.clips = !values.clips;
            set(SettingId::CLIPS_ENABLED, SettingValue::Bool(next.clips));
        }
        Control::Length => {
            if let Some(stop) = control.stop {
                next.seconds = stop;
                ui.dragging = Some((hand, stop));
            }
        }
        Control::Quality(index) => {
            next.quality = index;
            set(SettingId::CLIP_QUALITY, SettingValue::Enum(index));
        }
        Control::Codec(index) => {
            if ui.codecs & (1 << index) == 0 {
                return;
            }
            next.codec = index;
            set(SettingId::CLIP_CODEC, SettingValue::Enum(index));
        }
        Control::Mic => {
            next.mic = !values.mic;
            set(SettingId::CLIP_MIC, SettingValue::Bool(next.mic));
        }
        Control::MirrorToggle => {
            next.mirror = !values.mirror;
            set(SettingId::MIRROR_ENABLED, SettingValue::Bool(next.mirror));
        }
        Control::Resolution(index) => {
            next.resolution = index;
            set(SettingId::SPECTATOR_RESOLUTION, SettingValue::Enum(index));
        }
        Control::View(index) => {
            next.view = index;
            set(SettingId::SPECTATOR_VIEW, SettingValue::Enum(index));
        }
    }
    if next != values {
        ui.local = Some(next);
        if next.clips != values.clips {
            ui.save = SaveView::Idle;
            ui.save_done_at = None;
        }
    }
}

impl MenuOverlay {
    fn emit_haptic(
        &self,
        output: &mut OverlayFrameOutput,
        controller: ControllerId,
        amplitude: f32,
        milliseconds: u64,
    ) {
        if self.menu_haptics {
            output
                .haptics
                .push(pulse_hand(controller, amplitude, milliseconds));
        }
    }
}

fn pulse_hand(controller_id: ControllerId, amplitude: f32, milliseconds: u64) -> HapticPulse {
    HapticPulse {
        controller_id,
        duration_ns: milliseconds * 1_000_000,
        frequency_hz: 0.0,
        amplitude,
    }
}

fn overlay_changed_significantly(a: DesktopOverlayUpdate, b: DesktopOverlayUpdate) -> bool {
    const EPS: f32 = 5e-4;
    a.visible != b.visible
        || a.source_id != b.source_id
        || (0..3).any(|i| (a.position[i] - b.position[i]).abs() > EPS)
        || (0..4).any(|i| (a.orientation[i] - b.orientation[i]).abs() > EPS)
        || (0..2).any(|i| (a.size[i] - b.size[i]).abs() > EPS)
}

fn classify_desktop_targets(
    input: &OverlayFrameInput,
    shape: DesktopShape,
    kbd_hit_quad: Option<(RigidPose, [f32; 2])>,
    bubble_hit_capsule: Option<(RigidPose, [f32; 2])>,
    zen_hit_capsule: Option<(RigidPose, [f32; 2])>,
    toolbar_hit_quad: Option<(
        RigidPose,
        [f32; 2],
        &desktop_toolbar::ToolbarState,
        desktop_toolbar::ToolbarPresenceFrame,
    )>,
    dock: Option<(workspace_dock::DockPlacement, f32)>,
) -> [DesktopTarget; 2] {
    if !input.focused {
        return [DesktopTarget::Nothing; 2];
    }
    [LEFT, RIGHT].map(|hand| {
        let Some(aim) = input.aim[hand] else {
            return DesktopTarget::Nothing;
        };
        let dir = geometry::rotate(aim.orientation, [0.0, 0.0, -1.0]);
        if let Some((b_pose, b_size)) = bubble_hit_capsule {
            if let Some(hit) =
                geometry::ray_hit_capsule(aim.position, dir, b_pose, b_size[0], b_size[1])
            {
                return DesktopTarget::Bubble(hit);
            }
        }
        if let Some((z_pose, z_size)) = zen_hit_capsule {
            if let Some(hit) =
                geometry::ray_hit_capsule(aim.position, dir, z_pose, z_size[0], z_size[1])
            {
                return DesktopTarget::Zen(hit);
            }
        }
        let screen_hit = geometry::ray_hit_desktop(aim.position, dir, shape);
        if let Some((t_pose, t_size, tb_state, tb_frame)) = toolbar_hit_quad {
            if let Some(hit) =
                geometry::ray_hit_quad(aim.position, dir, t_pose, t_size).filter(|h| h.inside)
            {
                let in_front_of_screen =
                    screen_hit.is_none_or(|s| hit.distance <= s.distance + 0.005);
                if in_front_of_screen {
                    let pixel = geometry::local_to_pixel(
                        hit.local,
                        t_size,
                        [
                            desktop_toolbar::TOOLBAR_WIDTH,
                            desktop_toolbar::TOOLBAR_HEIGHT,
                        ],
                    );
                    if desktop_toolbar::pointer_hits_surface_frame(
                        tb_state, tb_frame, pixel[0], pixel[1],
                    ) {
                        return DesktopTarget::Toolbar { hit, pixel };
                    }
                }
            }
        }
        if let Some((k_pose, k_size)) = kbd_hit_quad {
            if let Some(hit) =
                geometry::ray_hit_quad(aim.position, dir, k_pose, k_size).filter(|h| h.inside)
            {
                let pixel = geometry::local_to_pixel(
                    hit.local,
                    k_size,
                    [keyboard::KEYBOARD_WIDTH, keyboard::KEYBOARD_HEIGHT],
                );
                return DesktopTarget::Keyboard { hit, pixel };
            }
        }
        if let Some((placement, reveal)) = dock {
            if let Some((hit, pixel)) = placement
                .hit(aim.position, dir, reveal)
                .filter(|(hit, _)| screen_hit.is_none_or(|s| hit.distance <= s.distance + 0.005))
            {
                return DesktopTarget::Dock { hit, pixel };
            }
        }
        if let Some(hit) = screen_hit {
            return DesktopTarget::Screen(hit);
        }
        DesktopTarget::Nothing
    })
}

fn entry_button_mask(ctrl: Option<snail_core::ControllerInputSnapshot>) -> u8 {
    let Some(c) = ctrl else {
        return 0;
    };
    let mut mask = 0;
    if c.trigger >= 0.5 {
        mask |= ENTRY_MASK_TRIGGER;
    }
    if c.buttons_pressed & (touch_plus_buttons::A | touch_plus_buttons::X) as u16 != 0 {
        mask |= ENTRY_MASK_RIGHT_CLICK;
    }
    if c.buttons_pressed & touch_plus_buttons::THUMBSTICK_CLICK as u16 != 0 {
        mask |= ENTRY_MASK_MIDDLE_CLICK;
    }
    mask
}

impl OverlayClient for MenuOverlay {
    fn pc_content(&mut self, content: snail_openxr_client::PcContent) {
        self.zen_backdrop.set_content(content);
    }

    fn passthrough_available(&mut self, full: bool, window: bool) {
        self.room_available = full;
        self.room_windows = window;
        self.zen.set_room_available(full);
    }

    fn room_tones_available(&mut self, available: bool) {
        self.room_depth = available;
        self.renderer.set_room_depth(available);
    }

    fn resting(&self) -> bool {
        self.sleep_dim.target.is_some()
    }

    fn hands_resting(&self) -> bool {
        self.sleep_hands.resting()
    }

    fn on_headset_optics(&mut self, optics: snail_core::HeadsetOptics) {
        if let Some(video) = &self.video {
            video.set_headset_optics(optics);
        }
    }

    fn hand_tracking_enabled(&self) -> bool {
        self.video
            .as_ref()
            .is_none_or(crate::network::VideoHandoff::hand_tracking_enabled)
    }

    fn hand_tracking_streaming(&self) -> bool {
        self.video
            .as_ref()
            .is_some_and(crate::network::VideoHandoff::hand_tracking_streaming)
    }

    fn on_hand_tracking(&mut self, snapshot: snail_core::HandTrackingSnapshot) {
        if let Some(video) = &self.video {
            video.try_publish_hands(snapshot);
        }
    }

    fn meta_body_request(&self) -> snail_core::MetaBodyRequest {
        self.video.as_ref().map_or_else(Default::default, |video| {
            let link = video.meta_body();
            link.request(crate::meta_body::permission::granted(link.wanted()))
        })
    }

    fn on_meta_body(&mut self, snapshot: snail_core::MetaBodySnapshot) {
        if let Some(probe) = &mut self.body_probe {
            probe.joints(&snapshot);
        }
        if let Some(video) = &self.video {
            video.meta_body().publish(snapshot);
        }
    }

    fn on_meta_body_skeleton(&mut self, skeleton: snail_core::MetaBodySkeletonSnapshot) {
        if let Some(probe) = &mut self.body_probe {
            probe.skeleton(&skeleton);
        }
        if let Some(video) = &self.video {
            video.meta_body().publish_skeleton(skeleton);
        }
    }

    fn on_user_presence(&mut self, present: bool) {
        if let Some(video) = &self.video {
            video.set_user_present(present);
        }
    }

    fn layer_specs(&self) -> Vec<OverlayLayerSpec> {
        let spec = |width, height| OverlayLayerSpec { width, height };
        let kind = if self.arpa.is_some() {
            crate::settings::MenuKind::Arpa
        } else {
            crate::settings::MenuKind::Rocio
        };
        let (panel_width, panel_height) = render::panel_size(kind);
        let mut specs = vec![
            spec(panel_width, panel_height),
            spec(BEAM_PIXELS[0], BEAM_PIXELS[1]),
            spec(CURSOR_PIXELS, CURSOR_PIXELS),
            spec(RING_SIZE, RING_SIZE),
            spec(keyboard::KEYBOARD_WIDTH, keyboard::KEYBOARD_HEIGHT),
            spec(
                keyboard::KEYBOARD_BUBBLE_WIDTH,
                keyboard::KEYBOARD_BUBBLE_HEIGHT,
            ),
            spec(BEAM_PIXELS[0], BEAM_PIXELS[1]),
            spec(CURSOR_PIXELS, CURSOR_PIXELS),
            spec(
                desktop_toolbar::TOOLBAR_WIDTH,
                desktop_toolbar::TOOLBAR_HEIGHT,
            ),
            spec(toast::TOAST_WIDTH, toast::TOAST_HEIGHT),
            spec(zen_art::BUBBLE_PX, zen_art::BUBBLE_PX),
            spec(workspace_dock::DOCK_WIDTH, workspace_dock::DOCK_HEIGHT),
        ];
        if self.arpa.is_some() {
            debug_assert_eq!(specs.len(), STROKES);
            specs.extend(snail_ui::Stroke::ALL.map(|stroke| {
                let (width, height) = stroke.size();
                spec(width, height)
            }));
        }
        specs
    }

    fn goo_layer_specs(&self) -> Vec<GooLayerSpec> {
        let (width, height) = rocio::GOO_SIZE_PX;
        let (atlas_width, atlas_height) = rocio::ATLAS_SIZE;
        let (watch_width, watch_height) = watch::WATCH_SIZE_PX;
        let (watch_atlas_width, watch_atlas_height) = watch_face::ATLAS_SIZE;
        let mut specs = vec![
            GooLayerSpec {
                width,
                height,
                atlas_width,
                atlas_height,
            },
            GooLayerSpec {
                width: watch_width,
                height: watch_height,
                atlas_width: watch_atlas_width,
                atlas_height: watch_atlas_height,
            },
        ];
        let (streamers_width, streamers_height) = side::LAYER_SIZE_PX;
        specs.push(GooLayerSpec {
            width: streamers_width,
            height: streamers_height,
            atlas_width: side_face::ATLAS_SIZE.0,
            atlas_height: side_face::ATLAS_SIZE.1,
        });
        if self.goo_demo.is_some() {
            specs.push(goo_demo::GooDemo::spec());
        } else {
            specs.push(GooLayerSpec {
                width: desktop_toolbar::TOOLBAR_WIDTH,
                height: desktop_toolbar::TOOLBAR_HEIGHT,
                atlas_width: desktop_toolbar::TOOLBAR_ATLAS_SIZE.0,
                atlas_height: desktop_toolbar::TOOLBAR_ATLAS_SIZE.1,
            });
        }
        specs
    }

    fn latest_goo_atlas(
        &mut self,
        layer: usize,
        uploaded_revision: u64,
    ) -> Option<Arc<OverlayImage>> {
        match layer {
            GOO_MENU => self
                .atlas
                .as_ref()
                .map(|atlas| atlas.image.clone())
                .filter(|image| image.revision > uploaded_revision),
            GOO_WATCH => self
                .watch_atlas
                .as_ref()
                .map(|atlas| atlas.image.clone())
                .filter(|image| image.revision > uploaded_revision),
            GOO_SIDE => self
                .streamers
                .atlas
                .as_ref()
                .map(|atlas| atlas.image.clone())
                .filter(|image| image.revision > uploaded_revision),
            GOO_TOOLBAR => {
                if let Some(demo) = self.goo_demo.as_mut() {
                    demo.latest_atlas(uploaded_revision)
                } else {
                    self.toolbar_atlas
                        .as_ref()
                        .map(|atlas| atlas.image.clone())
                        .filter(|image| image.revision > uploaded_revision)
                }
            }
            _ => None,
        }
    }

    fn frame(&mut self, input: &OverlayFrameInput, output: &mut OverlayFrameOutput) {
        let now = input.display_time.as_nanos();
        let dt = self
            .last_time_ns
            .map_or(0.0, |last| now.saturating_sub(last) as f32 * 1e-9);
        self.last_time_ns = Some(now);
        let in_use = self.open || self.watch.is_expanded();
        self.sleep_hands
            .step(now, self.sleep_phase, in_use, permission::volume_pressed);
        // Bare left hand, palm to the face, thumb and index: the monitor.
        let pinch = self.monitor_pinch.update(
            now,
            input.optical_hands[LEFT].as_ref().filter(|_| input.focused),
            input.head,
        );
        output.pinch_claimed[LEFT] = pinch.claimed;
        let mut unclaimed = *input;
        if pinch.claimed {
            unclaimed.inputs[LEFT] = Some(snail_core::ControllerInputSnapshot::ZERO);
        }
        let input = &unclaimed;
        let use_goo_toolbar = input.goo_available && self.goo_demo.is_none();
        if let Some(demo) = &mut self.goo_demo {
            demo.frame(input, GOO_DEMO, output);
        } else if use_goo_toolbar {
            let seen_tb = self
                .toolbar_atlas
                .as_ref()
                .map_or(0, |atlas| atlas.image.revision);
            if let Some(atlas) = self.renderer.toolbar_atlas_since(seen_tb) {
                self.toolbar_atlas = Some(atlas);
                self.toolbar_uniforms = None;
            }
        }
        if self.arpa.is_none() && self.rocio_layout != Some(input.goo_available) {
            self.rocio_layout = Some(input.goo_available);
            self.renderer.set_rocio(input.goo_available);
            log::info!(
                "SnailXR menu layout: {}",
                if input.goo_available {
                    "Rocío"
                } else {
                    "panel (no «Gota» layer)"
                }
            );
        }

        let grip_pressed = [LEFT, RIGHT]
            .map(|hand| input.focused && input.inputs[hand].is_some_and(|c| c.grip >= GRAB_PRESS));

        let mut toggle_vr_desktop_requested = pinch.fired;
        let mut toggle_keyboard_requested = false;
        while let Some(event) = self.renderer.try_event() {
            match event {
                MenuEvent::Close => self.close(output),
                MenuEvent::HoldChanged(hold) => {
                    self.timing = HoldTiming::with_threshold(hold.nanos());
                }
                MenuEvent::RefreshRate(hz) => output.request_refresh_hz = Some(hz),
                MenuEvent::DesktopLayout(layout) => self.desktop_layout = layout,
                MenuEvent::Compositor(settings) => self.compositor = compositor_prefs(settings),
                MenuEvent::DesktopRecenter => {
                    output.desktop_recenter = true;
                    if self.open {
                        self.place_panel(input);
                    }
                    if self.vr_desktop_open {
                        self.recenter_vr_desktop(input);
                    }
                }
                MenuEvent::ToggleVrDesktop => toggle_vr_desktop_requested = true,
                MenuEvent::ToggleKeyboard => toggle_keyboard_requested = true,
                MenuEvent::Appearance(appearance) => {
                    self.appearance = appearance;
                    if let Some(arpa) = &self.arpa {
                        arpa.strokes.show(appearance);
                    }
                    self.requested_ring = None;
                    self.last_toolbar_state = None;
                    self.last_toolbar_atlas_state = None;
                    self.toolbar_uniforms = None;
                    if let Some(face) = &self.watch_face {
                        face.set_style(appearance, self.watch.config().clock);
                    }
                }
                MenuEvent::Watch(settings) => self.set_watch(settings),
                MenuEvent::ReduceMotion(on) => {
                    self.reduce_motion = on;
                    if on {
                        self.watch_inbox_swipe_spring = None;
                    }
                    self.menu_theme.set_reduce_motion(on);
                    self.watch_theme.set_reduce_motion(on);
                    if let Some(arpa) = &mut self.arpa {
                        arpa.stage.set_reduce_motion(on);
                    }
                    self.rocio.set_reduce_motion(on);
                    self.watch.set_reduce_motion(on);
                    self.watch_uniforms = None;
                    self.streamers.bubble.set_reduce_motion(on);
                    self.streamers.uniforms = None;
                    self.keyboard_presence.set_reduce_motion(on);
                    self.toolbar_presence.set_reduce_motion(on);
                    self.dock.set_reduce_motion(on);
                    self.toolbar_uniforms = None;
                    self.goo_uniforms = None;
                }
                MenuEvent::Haptics(on) => {
                    self.menu_haptics = on;
                }
                MenuEvent::WorkspaceDock(on) => {
                    self.workspace_dock_enabled = on;
                }
                MenuEvent::KeyboardDwell(on, ms) => {
                    self.keyboard.set_dwell_delay_ms(ms);
                    self.keyboard.set_dwell_enabled(on);
                }
                MenuEvent::Brightness(brightness) => self.brightness = brightness,
                MenuEvent::Passthrough(passthrough) => self.passthrough = passthrough,
                MenuEvent::SleepBrightness(percent) => {
                    self.sleep_dim.target = percent.map(f32::from);
                }
                MenuEvent::AlarmRinging(ringing) => self.alarm_rings(ringing, output),
                MenuEvent::SleepPhase(phase) => self.sleep_phase = phase,
                MenuEvent::HostName(name) => self.connected_host_name = name,
                MenuEvent::Touch(touch) => {
                    if self.open {
                        let (amplitude, milliseconds) = touch.pulse();
                        // The stick that changes the color is the left one.
                        let hand = if self.pointer.hand() == LEFT {
                            ControllerId::LEFT
                        } else {
                            ControllerId::RIGHT
                        };
                        self.emit_haptic(output, hand, amplitude, milliseconds);
                    }
                }
                MenuEvent::ArpaRow(row) => {
                    if let Some(arpa) = &mut self.arpa {
                        arpa.stage.set_row(row, seconds(input));
                    }
                }
                MenuEvent::SpaceDrag(on) => self.streamers.space_drag = on,
                MenuEvent::BodySource(source) => self.streamers.tracking.picked_source(source),
                MenuEvent::Language(language) => {
                    self.ui_language = language;
                    self.streamers.language = language;
                    self.keyboard.set_ui_language(language);
                    self.last_toolbar_state = None;
                    self.last_toolbar_atlas_state = None;
                    self.toolbar_uniforms = None;
                }
                MenuEvent::GlassBlur(on) => {
                    self.glass_blur_setting = on;
                    if !on {
                        self.last_blur_gpu_us = 0;
                        self.renderer.set_glass_blur_gpu_us(0);
                    }
                }
            }
        }
        let blur_now_s = seconds(input);
        self.sync_glass_look(input.glass_blur_source, blur_now_s);
        let blur_us = if self.glass_blur {
            input.glass_blur_gpu_us
        } else {
            0
        };
        if (blur_us == 0) != (self.last_blur_gpu_us == 0)
            || (self.glass_blur
                && blur_now_s - self.last_blur_gpu_sent_s >= 0.25
                && blur_us != self.last_blur_gpu_us)
        {
            self.last_blur_gpu_us = blur_us;
            self.last_blur_gpu_sent_s = blur_now_s;
            self.renderer.set_glass_blur_gpu_us(blur_us);
        }
        output.desktop_layout = self.desktop_layout;
        output.compositor = self.compositor;
        self.follow_refresh(input.display_refresh, output);

        let right = input.inputs[RIGHT].filter(|_| input.focused);
        let gesture = match right {
            Some(right) => {
                let stick =
                    right.buttons_pressed & touch_plus_buttons::THUMBSTICK_CLICK as u16 != 0;
                self.hold.update(now, stick, self.timing)
            }
            None => {
                self.hold.reset();
                hold::HoldUpdate::default()
            }
        };
        let b_held = right.is_some_and(|right| right.buttons_pressed & BUTTON_B != 0);
        let b_pressed = b_held && !self.b_was_held;
        self.b_was_held = b_held;
        let mut stick_tap = false;
        if self.open_at_start && input.focused && input.head.is_some() {
            self.open_at_start = false;
            if !self.open {
                self.open(input, output);
            }
        }
        self.follow_pairing(input, output);
        self.follow_alarm(input, output);
        if self.alarm.ringing && (gesture.fired || gesture.short_press || b_pressed) {
            // The stick or B turns the alarm off, which closes what the alarm
            // opened.
            self.renderer.command(arpa::Commands {
                dismiss: true,
                ..arpa::Commands::default()
            });
        } else if gesture.fired {
            if self.open {
                self.close(output);
            } else {
                self.open(input, output);
            }
        } else if gesture.short_press {
            if self.open {
                self.close(output);
            } else {
                stick_tap = true;
            }
        }

        // The watch takes the laser first; while it is claimed (or Monitor was
        // just pressed), suppress both hands for menu/desktop pointing so the
        // watch-wearing hand does not shoot a second laser into the menu or
        // newly opened desktop.
        let now_s = seconds(input);
        self.last_now_s = now_s;
        let dt_clamped = if dt.is_finite() {
            dt.clamp(0.0, 0.1)
        } else {
            0.0
        };
        let raw = input;
        let watch = self.frame_watch(raw, dt_clamped, output);
        if watch.clip {
            self.save_clip_from_watch(now_s);
        }
        if watch.mic_toggle {
            self.toggle_mic_from_watch(now_s);
        }
        if watch.keyboard {
            toggle_keyboard_requested = true;
        }
        if watch.menu {
            if self.open {
                self.close(output);
            } else {
                self.open(raw, output);
            }
        }
        if let Some(pct) = watch.brightness_set {
            let next = crate::settings::Brightness::from_percent(f32::from(pct))
                .unwrap_or(self.brightness);
            if next != self.brightness {
                self.brightness = next;
                self.renderer.set_brightness(next, watch.brightness_commit);
            } else if watch.brightness_commit {
                self.renderer.set_brightness(self.brightness, true);
            }
        } else if watch.brightness_commit {
            self.renderer.set_brightness(self.brightness, true);
        }
        if let Some(pct) = watch.room_mix_set {
            if pct == 0 {
                self.room_mix.set_on(false);
            } else {
                use crate::settings::{PassthroughSettings, RoomMode};
                self.room_mix.set_on(true);
                let changed = if self.passthrough.mode == RoomMode::Wireframe {
                    let snapped =
                        (((f32::from(pct) / f32::from(PassthroughSettings::WIREFRAME_STEP)).round()
                            * f32::from(PassthroughSettings::WIREFRAME_STEP))
                            as u8)
                            .clamp(
                                PassthroughSettings::MIN_WIREFRAME_EDGE,
                                PassthroughSettings::MAX_WIREFRAME_EDGE,
                            );
                    if self.passthrough.wireframe_edge_percent != snapped {
                        self.passthrough.wireframe_edge_percent = snapped;
                        true
                    } else {
                        false
                    }
                } else {
                    let snapped = (((f32::from(pct) / f32::from(PassthroughSettings::MIX_STEP))
                        .round()
                        * f32::from(PassthroughSettings::MIX_STEP))
                        as u8)
                        .clamp(PassthroughSettings::MIN_MIX, PassthroughSettings::MAX_MIX);
                    if self.passthrough.mode != RoomMode::Mix
                        || self.passthrough.mix_percent != snapped
                    {
                        self.passthrough.mode = RoomMode::Mix;
                        self.passthrough.mix_percent = snapped;
                        true
                    } else {
                        false
                    }
                };
                if changed || watch.room_mix_commit {
                    self.renderer
                        .set_passthrough(self.passthrough, watch.room_mix_commit);
                }
            }
        } else if watch.room_mix_commit {
            self.renderer.set_passthrough(self.passthrough, true);
        }
        if let Some(ex) = &self.overlay_ex {
            if self.toast_ctrl.update(ex, now_s).is_some() {
                if let Some(item) = self.toast_ctrl.active() {
                    self.toast_waiting_image = true;
                    self.renderer.request_toast(item.clone());
                }
            }
        }
        if self.toast_waiting_image {
            if let Some(img) = self.renderer.toast_image() {
                if img.revision != self.last_toast_rev {
                    self.last_toast_rev = img.revision;
                    self.toast_waiting_image = false;
                    self.toast_ctrl.on_image_arrived(now_s);
                }
            }
        }
        let overlay_supported = self
            .desktop
            .as_ref()
            .is_none_or(|desktop| desktop.overlay_available());
        if watch.monitor {
            self.press_monitor(raw, overlay_supported, output);
        }
        if self.open && self.panel_generation != Some(raw.reference_space_generation) {
            self.place_panel(raw);
        }
        let streamers =
            self.frame_streamers(raw, watch.claimed.is_none() && !watch.monitor, output);
        let pointing = (watch.claimed.is_some() || watch.monitor || streamers.claimed.is_some())
            .then(|| {
                let mut pointing = *raw;
                pointing.aim = [None; 2];
                pointing.inputs = [None; 2];
                pointing
            });
        let input = pointing.as_ref().unwrap_or(raw);

        // Close the in-VR desktop overlay automatically if the session ended,
        // reconnected between frames, or switched into standalone desktop mode.
        let current_session_gen = self
            .desktop
            .as_ref()
            .map(|desktop| desktop.session_generation());
        let session_changed = self.vr_desktop_session_gen.is_some()
            && self.vr_desktop_session_gen != current_session_gen;
        if self.vr_desktop_open
            && (!overlay_supported || input.desktop_shape.is_some() || session_changed)
        {
            self.vr_desktop_open = false;
            self.vr_desktop_grab = None;
            self.vr_desktop_session_gen = None;
            self.vr_was_aiming = [false; 2];
            self.vr_entry_blocked_mask = [0; 2];
            self.toolbar_dragging_opacity = [false; 2];
            self.toolbar_hovered = [None; 2];
            self.release_desktop_pointer();
            self.release_keyboard();
            self.aim_filter.reset();
            if !session_changed {
                self.publish_vr_desktop(true);
            } else {
                self.last_published_vr_overlay = None;
            }
        }

        // Desktop mode lasts as long as the screen: closing it (toolbar, Menu
        // button, watch, a new session) leaves the mode too.
        if self.desktop_mode && !self.vr_desktop_open {
            self.set_desktop_mode(false, input, output);
        }

        let is_standalone_desktop = input.desktop_shape.is_some();
        if self.was_standalone_desktop && !is_standalone_desktop {
            // Transitioning from the initial standalone desktop screen into VR
            // (e.g. VRChat): ensure the keyboard is visible together with the
            // in-VR desktop screen even if it was hidden earlier.
            self.keyboard_presence.show_immediate();
        }
        self.was_standalone_desktop = is_standalone_desktop;

        if let Some(on) = self.streamers.space_drag_changed.take() {
            self.renderer.set_space_drag(on);
        }
        let drag_on = self.streamers.space_drag && self.streamers.space_drag_session;
        let menu_owned = overlay_supported || drag_on;
        // Menu (≡) belongs to SnailXR while the overlay exists or space drag
        // is on: the game never sees it (VRChat would get ApplicationMenu).
        // The right stick click belongs to SnailXR too (menu hold, desktop
        // mode), but only where the overlay exists.
        self.gate.set_hidden_buttons([
            if menu_owned { MENU } else { 0 },
            if overlay_supported { STICK_CLICK } else { 0 },
        ]);
        let left_menu_held = raw.inputs[LEFT].is_some_and(|left| left.buttons_pressed & MENU != 0);
        self.menu_button.set_drag_enabled(drag_on, left_menu_held);
        if !self.streamers.space_drag_session {
            self.space_drag.clear();
        } else if self.space_drag_was_on && !drag_on {
            // Switched off: the PC puts the world back.
            self.space_drag.release();
            self.space_drag.request_reset(now);
        }
        self.space_drag_was_on = drag_on;
        let menu_tapped = if self.open || input.desktop_shape.is_some() || !menu_owned {
            self.menu_button.reset(left_menu_held);
            self.space_drag.release();
            false
        } else {
            match raw.inputs[LEFT].filter(|_| input.focused) {
                Some(left) => {
                    let pressed = left.buttons_pressed & MENU != 0;
                    let events = self.menu_button.update(now, pressed);
                    self.space_drag.feed(now, &events);
                    events
                        .into_iter()
                        .flatten()
                        .any(|event| event == MenuButtonEvent::Tap)
                }
                None => {
                    self.menu_button.reset(false);
                    self.space_drag.release();
                    false
                }
            }
        };

        if (menu_tapped || toggle_vr_desktop_requested)
            && !self.open
            && input.desktop_shape.is_none()
            && overlay_supported
        {
            if self.vr_desktop_open {
                self.close_vr_desktop(output);
            } else {
                self.open_vr_desktop(input, output);
            }
        }

        if stick_tap && input.desktop_shape.is_none() && overlay_supported {
            self.set_desktop_mode(!self.desktop_mode, input, output);
        }

        let dt_clamped = if dt.is_finite() {
            dt.clamp(0.0, 0.1)
        } else {
            0.0
        };

        if toggle_keyboard_requested {
            if !self.open
                && input.desktop_shape.is_none()
                && !self.vr_desktop_open
                && overlay_supported
            {
                // Inside VRChat with the screen closed: open both screen and
                // keyboard together immediately (no animation).
                self.keyboard_presence.show_immediate();
                self.open_vr_desktop(input, output);
            } else if !self.keyboard_presence.toggle(now_s) {
                self.release_keyboard();
            }
        }

        let keyboard_supported = self
            .desktop
            .as_ref()
            .is_none_or(|desktop| desktop.keyboard_available());
        let empty_presence = PresenceFrame {
            keyboard: None,
            bubble: None,
            accepts_keyboard_input: false,
            accepts_bubble_input: false,
        };
        if self.open {
            if self.vr_desktop_grab.take().is_some() {
                self.publish_vr_desktop(true);
            }
            self.vr_was_aiming = [false; 2];
            self.vr_entry_blocked_mask = [0; 2];
            self.hand_triggers = [TriggerLatch::default(); 2];
            self.toolbar_dragging_opacity = [false; 2];
            self.toolbar_hovered = [None; 2];
            self.toolbar_pressed = [None; 2];
            self.keyboard_presence.set_bubble_hovered(false, now_s);
            self.sync_keyboard_bubble_visual(false, 0.0);
            self.release_desktop_buttons();
            self.release_keyboard();
            self.aim_filter.reset();
            output.forwarded_inputs = self.gate.forward(raw.inputs, true);
            if self.panel_generation != Some(input.reference_space_generation) {
                self.place_panel(input);
            }
            if self.arpa.is_some() {
                self.frame_arpa(input, dt, output);
            } else if input.goo_available && self.side_panel_open() {
                // A side panel covers the lens: the Rocío lens and drops hide.
                self.send_pointer(PointerInput {
                    position: None,
                    primary: false,
                    scroll: 0.0,
                });
            } else if input.goo_available {
                self.frame_rocio(input, dt, output);
            } else {
                output
                    .quads
                    .push(OverlayQuad::new(PANEL, self.panel_pose, PANEL_SIZE));
                self.point(input, dt, output);
            }
            if let Some(beam) = streamers.beam {
                output.quads.push(beam);
            }
            if let Some(cursor) = streamers.cursor {
                output.quads.push(cursor);
            }
        } else if let Some(shape) = input.desktop_shape {
            // Every desktop laser (mouse, keyboard, bubble) uses the smoothed ray.
            let smoothed = self.aim_filter.smooth(input);
            let input = &smoothed;
            output.forwarded_inputs = self.gate.forward_gated(raw.inputs, watch.gates());
            let (anchor, presence) = if keyboard_supported {
                let presence =
                    self.keyboard_presence
                        .step(dt_clamped, now_s, input.opacity_available);
                let anchor = KeyboardAnchor::below_desktop(shape);
                Self::push_keyboard_and_bubble_quads(anchor, presence, self.glass_blur, output);
                (Some(anchor), presence)
            } else {
                (None, empty_presence)
            };
            if !presence.accepts_keyboard_input {
                self.release_keyboard();
            }
            let kbd_hit = anchor
                .filter(|_| presence.accepts_keyboard_input)
                .map(|a| (a.kbd_pose, a.kbd_size));
            let bubble_hit = anchor
                .filter(|_| presence.accepts_bubble_input)
                .and_then(|a| {
                    presence.bubble.map(|b| {
                        let (pose, _, hit_size) = a.rendered_bubble(b);
                        (pose, hit_size)
                    })
                });
            let dock = self.place_dock(shape);
            let targets =
                classify_desktop_targets(input, shape, kbd_hit, bubble_hit, None, None, dock);
            self.point_desktop(input, anchor, presence, targets, dt, now_s, output, false);
        } else if self.vr_desktop_open {
            // Every desktop laser (mouse, keyboard, bubble, screen grab) uses the
            // smoothed ray.
            let smoothed = self.aim_filter.smooth(input);
            let input = &smoothed;
            if self.vr_desktop_generation != Some(input.reference_space_generation) {
                self.place_vr_desktop(input);
                self.publish_vr_desktop(true);
            }
            self.update_vr_desktop_anchor_pose(input);
            let presence = if keyboard_supported {
                self.keyboard_presence
                    .step(dt_clamped, now_s, input.opacity_available)
            } else {
                empty_presence
            };
            // Raycast both hands once against bubble -> toolbar -> keyboard -> screen so
            // grab, VRChat input blocking, entry masking, and two-handed routing
            // all agree on the exact same hits.
            let initial_shape = self.vr_desktop_shape();
            let initial_anchor = keyboard_supported
                .then(|| KeyboardAnchor::below_quad(self.vr_desktop_pose, self.vr_desktop_size));
            let initial_kbd_hit = initial_anchor
                .filter(|_| presence.accepts_keyboard_input)
                .map(|a| (a.kbd_pose, a.kbd_size));
            let initial_bubble_hit = initial_anchor
                .filter(|_| presence.accepts_bubble_input)
                .and_then(|a| {
                    presence.bubble.map(|b| {
                        let (pose, _, hit_size) = a.rendered_bubble(b);
                        (pose, hit_size)
                    })
                });
            let zen_hit = self.zen_bubble_visible().then(|| {
                let (pose, diameter) = zen::bubble_beside(initial_shape);
                (pose, [diameter; 2])
            });
            let base_tb_quad = self.vr_desktop_toolbar_quad();
            let (reveal_pose, reveal_size) = self.vr_desktop_toolbar_reveal_quad();
            let prev_tb_snapshot = self.toolbar_state();
            let mut top_zone_hover = false;
            let mut anchor_hover = false;
            let mut screen_hover = false;
            if input.focused {
                for hand in [LEFT, RIGHT] {
                    let Some(aim) = input.aim[hand] else {
                        continue;
                    };
                    let dir = geometry::rotate(aim.orientation, [0.0, 0.0, -1.0]);
                    let screen_hit = geometry::ray_hit_desktop(aim.position, dir, initial_shape);
                    if geometry::ray_hit_quad(aim.position, dir, reveal_pose, reveal_size)
                        .filter(|h| h.inside)
                        .is_some_and(|h| {
                            screen_hit.is_none_or(|s| h.distance <= s.distance + 0.005)
                        })
                    {
                        top_zone_hover = true;
                    }
                    if self.toolbar_frame.accepts_input {
                        if let Some(hit) = geometry::ray_hit_quad(
                            aim.position,
                            dir,
                            base_tb_quad.0,
                            base_tb_quad.1,
                        )
                        .filter(|h| h.inside)
                        .filter(|h| screen_hit.is_none_or(|s| h.distance <= s.distance + 0.005))
                        {
                            let px = geometry::local_to_pixel(
                                hit.local,
                                base_tb_quad.1,
                                [
                                    desktop_toolbar::TOOLBAR_WIDTH,
                                    desktop_toolbar::TOOLBAR_HEIGHT,
                                ],
                            );
                            if desktop_toolbar::pointer_hits_surface_frame(
                                &prev_tb_snapshot,
                                self.toolbar_frame,
                                px[0],
                                px[1],
                            ) {
                                top_zone_hover = true;
                            }
                            match desktop_toolbar::hit_test_frame(
                                &prev_tb_snapshot,
                                self.toolbar_frame,
                                px[0],
                                px[1],
                            ) {
                                Some(
                                    desktop_toolbar::ToolbarHover::AnchorValve
                                    | desktop_toolbar::ToolbarHover::AnchorBridge
                                    | desktop_toolbar::ToolbarHover::Action(
                                        desktop_toolbar::ToolbarAction::SetAnchor(_),
                                    ),
                                ) => {
                                    anchor_hover = true;
                                }
                                Some(
                                    desktop_toolbar::ToolbarHover::ScreenValve
                                    | desktop_toolbar::ToolbarHover::ScreenBridge
                                    | desktop_toolbar::ToolbarHover::Action(
                                        desktop_toolbar::ToolbarAction::ToggleRotate
                                        | desktop_toolbar::ToolbarAction::ToggleLock
                                        | desktop_toolbar::ToolbarAction::ToggleCurve
                                        | desktop_toolbar::ToolbarAction::SetOpacity(_),
                                    ),
                                ) => {
                                    screen_hover = true;
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
            screen_hover = screen_hover || self.toolbar_dragging_opacity.iter().any(|&d| d);
            let tb_active = top_zone_hover
                || self.vr_desktop_grab.is_some()
                || self.toolbar_dragging_opacity.iter().any(|&d| d);
            let tb_frame = self.toolbar_presence.step(
                tb_active,
                anchor_hover,
                screen_hover,
                dt_clamped,
                now_s,
            );
            self.toolbar_frame = tb_frame;
            let current_tb_snapshot = self.toolbar_state();
            let initial_toolbar_hit = tb_frame.accepts_input.then_some((
                base_tb_quad.0,
                base_tb_quad.1,
                &current_tb_snapshot,
                tb_frame,
            ));
            let dock = self.place_dock(initial_shape);
            let targets = classify_desktop_targets(
                input,
                initial_shape,
                initial_kbd_hit,
                initial_bubble_hit,
                zen_hit,
                initial_toolbar_hit,
                dock,
            );

            self.zen_hovered = targets
                .iter()
                .any(|target| matches!(target, DesktopTarget::Zen(_)));

            // Update Grab state (rising-edge grip while aiming at screen, keyboard
            // or bubble; release below GRAB_RELEASE). Defer beam emission until
            // after KEYBOARD / KEYBOARD_BUBBLE are pushed so the beam stays on top.
            let mut grab_beam: Option<OverlayQuad> = None;
            if let Some(mut grab) = self.vr_desktop_grab {
                let grip = input.inputs[grab.hand].map_or(0.0, |c| c.grip);
                let aim = input.aim[grab.hand].filter(|_| input.focused);
                if grip < GRAB_RELEASE || aim.is_none() {
                    self.vr_desktop_grab = None;
                    self.capture_vr_desktop_anchor_offset(input);
                    self.publish_vr_desktop(true);
                } else if let Some(aim) = aim {
                    if let Some(ctrl) = input.inputs[grab.hand].filter(|_| !grab.optical) {
                        let stick_y = ctrl.thumbstick[1];
                        let defl_y = ((stick_y.abs() - 0.25) / 0.75).max(0.0);
                        if defl_y > 0.0 {
                            grab.distance = (grab.distance
                                + stick_y.signum() * defl_y * GRAB_DISTANCE_SPEED * dt_clamped)
                                .clamp(VR_DESKTOP_MIN_DIST, VR_DESKTOP_MAX_DIST);
                        }
                        let stick_x = ctrl.thumbstick[0];
                        let defl_x = ((stick_x.abs() - 0.25) / 0.75).max(0.0);
                        if defl_x > 0.0 {
                            if grab.free_rotate {
                                let roll_delta =
                                    -stick_x.signum() * defl_x * GRAB_ROLL_SPEED * dt_clamped;
                                grab.aim_to_screen_orient =
                                    geometry::normalize_quat(geometry::mul_quat(
                                        grab.aim_to_screen_orient,
                                        geometry::roll_rotation(roll_delta),
                                    ));
                            } else if self.vr_desktop_size[0] > 1e-3
                                && self.vr_desktop_size[1] > 1e-3
                            {
                                let old_w = self.vr_desktop_size[0];
                                let aspect = old_w / self.vr_desktop_size[1];
                                // Growing is capped by how close the screen is to the head.
                                let head_pos = input.head.map_or([0.0; 3], |h| h.position);
                                let near = geometry::length(geometry::sub(
                                    self.vr_desktop_pose.position,
                                    head_pos,
                                ));
                                let widest = (near * VR_DESKTOP_MAX_WIDTH_PER_M)
                                    .clamp(VR_DESKTOP_MIN_WIDTH, VR_DESKTOP_MAX_WIDTH)
                                    .max(old_w.min(VR_DESKTOP_MAX_WIDTH));
                                let new_w = (old_w
                                    + stick_x.signum() * defl_x * GRAB_RESIZE_SPEED * dt_clamped)
                                    .clamp(VR_DESKTOP_MIN_WIDTH, widest);
                                let scale = new_w / old_w;
                                self.vr_desktop_size = [new_w, new_w / aspect];
                                for component in &mut grab.local_offset {
                                    *component *= scale;
                                }
                            }
                        }
                    }
                    let dir = geometry::rotate(aim.orientation, [0.0, 0.0, -1.0]);
                    let target_hit =
                        geometry::add(aim.position, geometry::scale(dir, grab.distance));
                    let head = input.head.unwrap_or(RigidPose::IDENTITY);
                    let min_head_dist = vr_desktop_min_head_dist(self.vr_desktop_size[0]);
                    self.vr_desktop_pose = if grab.free_rotate {
                        let new_orient = geometry::normalize_quat(geometry::mul_quat(
                            aim.orientation,
                            grab.aim_to_screen_orient,
                        ));
                        let offset_world = geometry::rotate(new_orient, grab.local_offset);
                        let mut new_pos = geometry::sub(target_hit, offset_world);
                        let from_head = geometry::sub(new_pos, head.position);
                        let head_dist = geometry::length(from_head);
                        if head_dist < min_head_dist {
                            let push_dir = geometry::normalize(from_head)
                                .or_else(|| {
                                    geometry::normalize(geometry::sub(
                                        self.vr_desktop_pose.position,
                                        head.position,
                                    ))
                                })
                                .unwrap_or([0.0, 0.0, -1.0]);
                            new_pos = geometry::add(
                                head.position,
                                geometry::scale(push_dir, min_head_dist),
                            );
                        }
                        RigidPose {
                            position: new_pos,
                            orientation: new_orient,
                        }
                    } else {
                        geometry::solve_head_facing_grab(
                            target_hit,
                            head,
                            grab.local_offset,
                            min_head_dist,
                            geometry::sub(self.vr_desktop_pose.position, head.position),
                        )
                    };
                    self.vr_desktop_grab = Some(grab);
                    self.publish_vr_desktop(false);

                    let eye = input.head.map_or([0.0; 3], |h| h.position);
                    if let Some((pose, length)) = geometry::beam_pose(aim.position, target_hit, eye)
                    {
                        grab_beam = Some(OverlayQuad::new(BEAM, pose, [BEAM_WIDTH, length]));
                    }
                }
            } else if input.focused && !self.vr_desktop_locked {
                for hand in [RIGHT, LEFT] {
                    // Rising-edge grip prevents sweeping a VRChat Fist gesture across
                    // the screen, keyboard or bubble from unintentionally yanking them.
                    if grip_pressed[hand] && !self.prev_grip_pressed[hand] {
                        if let Some((distance, point)) = targets[hand].grab_hit() {
                            let local_offset = geometry::rotate(
                                geometry::conjugate(self.vr_desktop_pose.orientation),
                                geometry::sub(point, self.vr_desktop_pose.position),
                            );
                            let aim_to_screen_orient =
                                input.aim[hand].map_or([0.0, 0.0, 0.0, 1.0], |aim| {
                                    geometry::normalize_quat(geometry::mul_quat(
                                        geometry::conjugate(aim.orientation),
                                        self.vr_desktop_pose.orientation,
                                    ))
                                });
                            self.vr_desktop_grab = Some(VrDesktopGrab {
                                hand,
                                distance: distance.clamp(VR_DESKTOP_MIN_DIST, VR_DESKTOP_MAX_DIST),
                                local_offset,
                                aim_to_screen_orient,
                                free_rotate: self.vr_desktop_free_orient,
                                optical: input.optical_hands[hand].is_some(),
                            });
                            self.release_desktop_pointer();
                            self.release_keyboard();
                            let controller = if hand == LEFT {
                                ControllerId::LEFT
                            } else {
                                ControllerId::RIGHT
                            };
                            self.emit_haptic(output, controller, 0.22, 10);
                            if let Some(aim) = input.aim[hand] {
                                let eye = input.head.map_or([0.0; 3], |h| h.position);
                                if let Some((pose, length)) =
                                    geometry::beam_pose(aim.position, point, eye)
                                {
                                    grab_beam =
                                        Some(OverlayQuad::new(BEAM, pose, [BEAM_WIDTH, length]));
                                }
                            }
                            break;
                        }
                    }
                }
            }

            let grabbing_hand = self.vr_desktop_grab.map(|g| g.hand);
            let click_active_hand = (self.desktop_left
                || self.desktop_right
                || self.desktop_middle
                || self.click.is_engaged())
            .then_some(self.click_hand)
            .flatten();
            let gates = watch.gates();
            let gates = [LEFT, RIGHT].map(|hand| {
                if targets[hand].is_any_hit()
                    || grabbing_hand == Some(hand)
                    || click_active_hand == Some(hand)
                    || self.toolbar_dragging_opacity[hand]
                {
                    HandGate::Blocked
                } else {
                    gates[hand]
                }
            });
            output.forwarded_inputs = self.gate.forward_gated(raw.inputs, gates);

            // Recompute keyboard & bubble anchor after any grab movement so both
            // stay rigidly anchored beneath the desktop screen on the same frame,
            // and compose KEYBOARD / KEYBOARD_BUBBLE before BEAM/CURSOR.
            let post_anchor = keyboard_supported
                .then(|| KeyboardAnchor::below_quad(self.vr_desktop_pose, self.vr_desktop_size));
            if let Some(anchor) = post_anchor {
                Self::push_keyboard_and_bubble_quads(anchor, presence, self.glass_blur, output);
            }
            if self.zen_bubble_visible() {
                let (pose, diameter) = zen::bubble_beside(self.vr_desktop_shape());
                output
                    .quads
                    .push(OverlayQuad::new(ZEN_BUBBLE, pose, [diameter; 2]));
            }
            if tb_frame.visible {
                let (base_tb_pose, base_tb_size) = self.vr_desktop_toolbar_quad();
                if use_goo_toolbar {
                    if let Some(atlas) = &self.toolbar_atlas {
                        let key = (
                            atlas.image.revision,
                            tb_frame.reveal_step,
                            tb_frame.anchor_step,
                            tb_frame.screen_step,
                        );
                        let tb_animating = self.toolbar_presence.animating(now_s);
                        let uniforms = match self.toolbar_uniforms {
                            Some((cached_key, u)) if cached_key == key && !tb_animating => u,
                            _ => {
                                let u = desktop_toolbar::scene(
                                    &current_tb_snapshot,
                                    &atlas.layout,
                                    tb_frame,
                                )
                                .uniforms();
                                if !tb_animating {
                                    self.toolbar_uniforms = Some((key, u));
                                } else {
                                    self.toolbar_uniforms = None;
                                }
                                u
                            }
                        };
                        output.goo.push(GooQuad {
                            layer: GOO_TOOLBAR,
                            pose: base_tb_pose,
                            size: base_tb_size,
                            uniforms,
                            brightness: 1.0,
                        });
                    } else {
                        output
                            .quads
                            .push(OverlayQuad::new(TOOLBAR, base_tb_pose, base_tb_size));
                    }
                } else {
                    output
                        .quads
                        .push(OverlayQuad::new(TOOLBAR, base_tb_pose, base_tb_size));
                }
                if self.glass_blur && tb_frame.reveal > 0.25 {
                    let tb_state = self.toolbar_state();
                    for (rect, r) in vision_toolbar::blur_rects(&tb_state, tb_frame) {
                        if output.glass_blur_quads.len() < MAX_GLASS_BLUR_QUADS {
                            output.glass_blur_quads.push(Self::subrect_blur_quad(
                                base_tb_pose,
                                base_tb_size,
                                (
                                    desktop_toolbar::TOOLBAR_WIDTH,
                                    desktop_toolbar::TOOLBAR_HEIGHT,
                                ),
                                rect,
                                r,
                            ));
                        }
                    }
                }
            }
            if !presence.accepts_keyboard_input {
                self.release_keyboard();
            }
            if let Some(beam) = grab_beam {
                output.quads.push(beam);
            }

            if self.vr_desktop_grab.is_none() {
                for hand in [LEFT, RIGHT] {
                    let aiming = targets[hand].is_any_hit() || self.toolbar_dragging_opacity[hand];
                    let raw_mask = entry_button_mask(input.inputs[hand]);
                    if aiming && !self.vr_was_aiming[hand] {
                        self.vr_entry_blocked_mask[hand] = raw_mask;
                    } else if aiming {
                        self.vr_entry_blocked_mask[hand] &= raw_mask;
                    } else {
                        self.vr_entry_blocked_mask[hand] = 0;
                    }
                    self.vr_was_aiming[hand] = aiming;
                }
                self.point_desktop(
                    input,
                    post_anchor,
                    presence,
                    targets,
                    dt,
                    now_s,
                    output,
                    true,
                );
            } else {
                self.vr_was_aiming = [false; 2];
                self.vr_entry_blocked_mask = [0; 2];
                self.hand_triggers = [TriggerLatch::default(); 2];
                self.toolbar_dragging_opacity = [false; 2];
                self.toolbar_hovered = [None; 2];
                self.keyboard_presence.set_bubble_hovered(false, now_s);
                self.sync_keyboard_bubble_visual(false, 0.0);
                self.release_desktop_pointer();
                self.release_keyboard();
            }
            self.sync_toolbar_visual(use_goo_toolbar);
        } else {
            self.vr_was_aiming = [false; 2];
            self.vr_entry_blocked_mask = [0; 2];
            self.hand_triggers = [TriggerLatch::default(); 2];
            self.toolbar_dragging_opacity = [false; 2];
            self.toolbar_hovered = [None; 2];
            self.toolbar_pressed = [None; 2];
            self.keyboard_presence.set_bubble_hovered(false, now_s);
            self.sync_keyboard_bubble_visual(false, 0.0);
            output.forwarded_inputs = self.gate.forward_gated(raw.inputs, watch.gates());
            self.release_desktop_pointer();
            self.release_keyboard();
            self.aim_filter.reset();
        }
        self.prev_grip_pressed = grip_pressed;
        if let Some(fill) = gesture.ring {
            self.ring(raw, fill, output);
        }
        if self.open {
            output.goo.extend(streamers.quad);
        }
        output.foreground_goo.extend(watch.quad);
        if self.glass_blur {
            if let Some(wq) = watch.quad {
                let appear = self.watch.appear_progress(now_s);
                let morph = self.watch.morph_progress(now_s);
                let expanded = self.watch.is_expanded();
                let inbox_open = self.watch.is_inbox_open();
                let inbox = self.watch.inbox_progress(now_s);
                let blur_ready = appear > 0.72
                    && ((!expanded && morph < 0.15)
                        || (expanded
                            && morph > 0.78
                            && ((inbox_open && inbox > 0.75) || (!inbox_open && inbox < 0.25))));
                if blur_ready {
                    let has_media = self
                        .overlay_ex
                        .as_ref()
                        .is_some_and(|ex| ex.telemetry().has_media());
                    for (rect, r) in vision_watch::blur_rects(
                        expanded,
                        inbox_open,
                        self.watch.is_perf_open(),
                        self.watch.is_perf_pinned(),
                        self.watch.config().layout,
                        has_media,
                    ) {
                        if output.glass_blur_quads.len() < MAX_GLASS_BLUR_QUADS {
                            output.glass_blur_quads.push(Self::subrect_blur_quad(
                                wq.pose,
                                wq.size,
                                watch::WATCH_SIZE_PX,
                                rect,
                                r,
                            ));
                        }
                    }
                }
            }
        }
        if !self.open
            && input.opacity_available
            && self.arpa.is_some()
            && arpa::vision_draw::ENABLED
        {
            let p = if self.panel_presence.is_settled(now_s, 0.002) {
                self.panel_presence.target()
            } else {
                self.panel_presence.value(now_s).clamp(0.0, 1.0)
            };
            if p > 0.01 {
                let sc = 0.95 + 0.05 * p;
                let dz = -0.022 * (1.0 - p);
                let normal = geometry::rotate(self.panel_pose.orientation, [0.0, 0.0, 1.0]);
                let pose = RigidPose {
                    position: geometry::add(self.panel_pose.position, geometry::scale(normal, dz)),
                    orientation: self.panel_pose.orientation,
                };
                let size = [arpa::stage::PANEL_M[0] * sc, arpa::stage::PANEL_M[1] * sc];
                output
                    .quads
                    .push(OverlayQuad::new(PANEL, pose, size).with_opacity(p));
                if self.glass_blur {
                    Self::push_arpa_blur_quads(pose, size, sc, p, &mut output.glass_blur_quads);
                }
            }
        }
        if let Some(motion) = self.toast_ctrl.motion(now_s, self.reduce_motion) {
            if motion.opacity > 0.01 {
                if let Some(head) = raw.head {
                    let offset =
                        geometry::rotate(head.orientation, [0.0, 0.25 + motion.slide_y_m, -1.05]);
                    let pos = geometry::add(head.position, offset);
                    if let Some(pose) = geometry::billboard(pos, head.position) {
                        let size = [
                            toast::TOAST_SIZE_M[0] * motion.scale,
                            toast::TOAST_SIZE_M[1] * motion.scale,
                        ];
                        output
                            .foreground_quads
                            .push(OverlayQuad::new(TOAST, pose, size).with_opacity(motion.opacity));
                        if self.glass_blur
                            && motion.opacity > 0.25
                            && output.glass_blur_quads.len() < MAX_GLASS_BLUR_QUADS
                        {
                            output.glass_blur_quads.push(Self::subrect_blur_quad(
                                pose,
                                size,
                                (toast::TOAST_WIDTH, toast::TOAST_HEIGHT),
                                Rect::new(
                                    10.0,
                                    10.0,
                                    toast::TOAST_WIDTH as f32 - 20.0,
                                    toast::TOAST_HEIGHT as f32 - 20.0,
                                ),
                                28.0,
                            ));
                        }
                    }
                }
            }
        }
        self.frame_zen(dt_clamped, input, output);
        // The system asks for leave the first time the wireframe is on.
        let measured = self.room_depth
            && self.passthrough.mode == crate::settings::RoomMode::Wireframe
            && permission::granted(Permission::Scene, self.room_mix.is_on());
        let room = room_mix::RoomFrame {
            depth: measured,
            allowed: self.room_available && self.sleep_dim.target.is_none(),
            windows: self.room_windows,
            head: input.head,
            placing: self.watch.is_expanded(),
        };
        self.room_mix
            .step(dt_clamped, &self.passthrough, room, output);
        self.request_desktop_layer(input, output);
        self.append_space_drag_bits(now, output);
        self.apply_brightness(dt, output);
    }

    fn surface_layer_created(
        &mut self,
        window: snail_openxr_client::NativeWindow,
        width: u32,
        height: u32,
    ) {
        if let Some(desktop) = &self.desktop {
            desktop.layer().set_window(Some((window, width, height)));
        }
    }

    fn surface_layer_destroyed(&mut self) {
        if let Some(desktop) = &self.desktop {
            if !desktop
                .layer()
                .clear_window_and_wait(std::time::Duration::from_millis(100))
            {
                log::warn!("SnailXR desktop layer decoder did not release window within 100 ms");
            }
        }
    }

    fn surface_layer_unavailable(&mut self) {
        if let Some(desktop) = &self.desktop {
            log::warn!("SnailXR OpenXR surface layer unavailable; falling back to PC compositing");
            desktop.layer().mark_unavailable();
        }
    }

    /// The standalone desktop recentres where the user looks, like the
    /// in-VR screen and the menu (gaze recenter plan §2): upright it keeps
    /// the head's heading on the horizon, lying down it follows the gaze.
    fn desktop_anchor(&self, head: RigidPose) -> RigidPose {
        RigidPose {
            position: head.position,
            orientation: geometry::place_in_gaze(head, 1.0, 0.0).orientation,
        }
    }

    fn latest_image(&mut self, layer: usize, uploaded_revision: u64) -> Option<Arc<OverlayImage>> {
        let newer =
            |image: Arc<OverlayImage>| (image.revision > uploaded_revision).then_some(image);
        match layer {
            PANEL => self.renderer.panel_image().and_then(newer),
            RING => self
                .renderer
                .ring_image()
                .and_then(|(_, image)| newer(image)),
            BEAM | BEAM_2 => newer(self.beam.clone()),
            CURSOR | CURSOR_2 => newer(self.cursor.clone()),
            KEYBOARD => self.renderer.keyboard_image().and_then(newer),
            KEYBOARD_BUBBLE => self.renderer.keyboard_bubble_image().and_then(newer),
            TOOLBAR => self.renderer.toolbar_image().and_then(newer),
            TOAST => self.renderer.toast_image().and_then(newer),
            ZEN_BUBBLE => self.renderer.zen_bubble_image().and_then(newer),
            DOCK => self.renderer.workspace_dock_image().and_then(newer),
            _ => {
                let images = self.arpa.as_ref()?.strokes.images()?;
                let image = images.get(layer.checked_sub(STROKES)?)?;
                newer(image.clone())
            }
        }
    }
}

fn image_from(canvas: &Canvas) -> OverlayImage {
    let bounds = canvas.bounds();
    OverlayImage {
        width: bounds.w as u32,
        height: bounds.h as u32,
        revision: 1,
        rgba: canvas.as_bytes().to_vec(),
    }
}

/// Soft white line, brightest at the tip (row 0) and fading to the controller.
fn beam_image() -> OverlayImage {
    let [width, height] = BEAM_PIXELS;
    let mut canvas = Canvas::new(width, height);
    let half = width as f32 * 0.5;
    for y in 0..height {
        let along = 1.0 - y as f32 / (height - 1) as f32;
        let row_alpha = 0.15 + 0.75 * along;
        for x in 0..width {
            let across = 1.0 - ((x as f32 + 0.5 - half).abs() / half);
            let alpha = row_alpha * across.max(0.0).powf(1.5);
            let color = Color::WHITE.with_alpha((alpha * 255.0).round() as u8);
            canvas.fill_rect(Rect::new(x as f32, y as f32, 1.0, 1.0), color);
        }
    }
    image_from(&canvas)
}

/// White dot with a dark rim, readable on light and dark widgets.
fn cursor_image() -> OverlayImage {
    let mut canvas = Canvas::new(CURSOR_PIXELS, CURSOR_PIXELS);
    let center = Point::new(CURSOR_PIXELS as f32 * 0.5, CURSOR_PIXELS as f32 * 0.5);
    canvas.fill_circle(center, 20.0, Color::BLACK.with_alpha(150));
    canvas.fill_circle(center, 14.0, Color::WHITE);
    image_from(&canvas)
}

#[cfg(test)]
mod tests {
    use snail_core::{ClockDomain, ControllerInputSnapshot, TimestampNs};

    use super::*;
    use crate::settings::{MenuHold, QuestSettings};

    /// The right stick click: the menu gesture.
    const B: u16 = touch_plus_buttons::THUMBSTICK_CLICK as u16;

    fn overlay(hold_seconds: f32) -> MenuOverlay {
        overlay_with(hold_seconds, QuestSettings::default())
    }

    fn overlay_with(hold_seconds: f32, settings: QuestSettings) -> MenuOverlay {
        MenuOverlay::new(MenuSetup {
            settings: QuestSettings {
                menu_hold: MenuHold::from_seconds(hold_seconds).unwrap(),
                ..settings
            },
            settings_dir: None,
            links: None,
            open_at_start: false,
            battery: None,
        })
        .unwrap()
    }

    fn input(ms: u64, right_buttons: u16, trigger: f32) -> OverlayFrameInput {
        // Head at 1.6 m looking down -Z; right controller aiming at the panel.
        OverlayFrameInput {
            display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
            reference_space_generation: ReferenceSpaceGeneration::INITIAL,
            focused: true,
            head: Some(RigidPose {
                position: [0.0, 1.6, 0.0],
                orientation: [0.0, 0.0, 0.0, 1.0],
            }),
            aim: [
                None,
                Some(RigidPose {
                    position: [0.2, 1.3, -0.3],
                    orientation: [0.0, 0.0, 0.0, 1.0],
                }),
            ],
            inputs: [
                Some(ControllerInputSnapshot::ZERO),
                Some(ControllerInputSnapshot {
                    buttons_pressed: right_buttons,
                    buttons_touched: right_buttons,
                    trigger,
                    ..ControllerInputSnapshot::ZERO
                }),
            ],
            display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0, 90.0, 120.0]),
            desktop_shape: None,
            grip: [None; 2],
            goo_available: false,
            opacity_available: true,
            optical_hands: [None; 2],
            glass_blur_gpu_us: 0,
            glass_blur_source: false,
        }
    }

    fn step(menu: &mut MenuOverlay, frame: &OverlayFrameInput) -> OverlayFrameOutput {
        let mut output = OverlayFrameOutput {
            forwarded_inputs: frame.inputs,
            ..OverlayFrameOutput::default()
        };
        menu.frame(frame, &mut output);
        output
    }

    fn layers(output: &OverlayFrameOutput) -> Vec<usize> {
        output.quads.iter().map(|quad| quad.layer).collect()
    }

    /// Lying on the back at 0.5 m: the face looks up (+Y), the top of the
    /// head points toward -Z.
    fn lying_on_the_back(mut frame: OverlayFrameInput) -> OverlayFrameInput {
        frame.head = Some(RigidPose {
            position: [0.0, 0.5, 0.0],
            orientation: geometry::from_axes([-1.0, 0.0, 0.0], [0.0, 0.0, -1.0], [0.0, -1.0, 0.0]),
        });
        frame
    }

    fn near(a: [f32; 3], b: [f32; 3]) -> bool {
        (0..3).all(|i| (a[i] - b[i]).abs() < 1e-3)
    }

    #[test]
    fn menu_opens_where_the_user_looks_lying_on_the_back() {
        let mut menu = overlay(3.0);
        let mut output = OverlayFrameOutput::default();
        menu.open(&lying_on_the_back(input(0, 0, 0.0)), &mut output);
        let pose = menu.panel_pose;
        // On the ceiling, nudged toward the chin, facing down at the eyes.
        assert!(
            near(pose.position, [0.0, 0.5 + PANEL_DISTANCE, PANEL_DROP]),
            "{pose:?}"
        );
        assert!(near(
            geometry::rotate(pose.orientation, [0.0, 0.0, 1.0]),
            [0.0, -1.0, 0.0]
        ));
        assert!(near(
            geometry::rotate(pose.orientation, geometry::UP),
            [0.0, 0.0, -1.0]
        ));

        // Pointing up from the lying pose hits the ceiling panel and places CURSOR + BEAM.
        let mut pointing = lying_on_the_back(input(10, 0, 0.0));
        pointing.aim[RIGHT] = pointing.head;
        let frame_out = step(&mut menu, &pointing);
        let cursor = frame_out
            .quads
            .iter()
            .find(|quad| quad.layer == CURSOR)
            .expect("laser hits ceiling panel");
        assert!(cursor.pose.position[1] > 1.5, "{:?}", cursor.pose);
        assert!(frame_out.quads.iter().any(|quad| quad.layer == BEAM));

        // Upright, the menu still opens on the horizon as before.
        let mut menu = overlay(3.0);
        menu.open(&input(0, 0, 0.0), &mut output);
        let head = input(0, 0, 0.0).head.unwrap();
        assert_eq!(
            menu.panel_pose,
            geometry::place_in_front(head, PANEL_DISTANCE, PANEL_DROP)
        );
    }

    #[test]
    fn a_left_hand_pinch_facing_the_face_toggles_the_monitor() {
        let mut menu = overlay(3.0);
        // Left palm (wrist -Y) turned to +Z, 40 cm in front of the head.
        let frame = |ms: u64, pinch: u8| {
            let mut frame = input(ms, 0, 0.0);
            let eighth = std::f32::consts::FRAC_PI_4;
            let hand = snail_core::HandTrackingHand {
                flags: snail_core::HAND_FLAG_TRACKED | snail_core::HAND_FLAG_PINCH_VALID,
                pinch_strength: [pinch, 0, 0, 0],
                wrist_position: [0.0, 1.6, -0.4],
                wrist_orientation: [(-eighth).sin(), 0.0, 0.0, eighth.cos()],
                ..snail_core::HandTrackingHand::default()
            };
            frame.optical_hands[LEFT] = Some(hand);
            frame.inputs[LEFT] = Some(ControllerInputSnapshot {
                trigger: f32::from(pinch) / 255.0,
                ..ControllerInputSnapshot::ZERO
            });
            frame
        };
        step(&mut menu, &frame(0, 0));
        let closing = step(&mut menu, &frame(10, 255));
        assert!(closing.pinch_claimed[LEFT] && !menu.vr_desktop_open);
        step(&mut menu, &frame(400, 255));
        assert!(menu.vr_desktop_open);
        step(&mut menu, &frame(800, 255));
        assert!(menu.vr_desktop_open, "one toggle per pinch");
        step(&mut menu, &frame(900, 0));
        step(&mut menu, &frame(1_000, 255));
        step(&mut menu, &frame(1_400, 255));
        assert!(!menu.vr_desktop_open);
    }

    #[test]
    fn menu_tap_opens_the_screen_where_the_user_looks_lying_on_the_back() {
        let mut menu = overlay(3.0);
        let lying = |ms: u64, left: u16| {
            let mut frame = lying_on_the_back(input(ms, 0, 0.0));
            frame.inputs[LEFT] = Some(ControllerInputSnapshot {
                buttons_pressed: left,
                buttons_touched: left,
                ..ControllerInputSnapshot::ZERO
            });
            frame
        };
        for (ms, left) in [(0, MENU), (60, 0)] {
            step(&mut menu, &lying(ms, left));
        }
        assert!(menu.vr_desktop_open);
        let pose = menu.vr_desktop_pose;
        assert!(
            near(
                pose.position,
                [
                    0.0,
                    0.5 + VR_DESKTOP_DEFAULT_DISTANCE,
                    VR_DESKTOP_DEFAULT_DROP
                ]
            ),
            "{pose:?}"
        );
        // Faces the eyes (from just below their line), upright like the head.
        let normal = geometry::rotate(pose.orientation, [0.0, 0.0, 1.0]);
        assert!(normal[1] < -0.99, "{normal:?}");
        assert!(geometry::rotate(pose.orientation, geometry::UP)[2] < -0.99);

        // Keyboard and bubble stay anchored beneath the ceiling monitor (toward the chin).
        let anchor = KeyboardAnchor::below_quad(pose, menu.vr_desktop_size);
        assert!(anchor.kbd_pose.position[2] > pose.position[2]);
        assert!(anchor.bubble_pose.position[2] > pose.position[2]);
        assert!(geometry::rotate(anchor.kbd_pose.orientation, [0.0, 0.0, 1.0])[1] < -0.5);

        // The watch's Monitor button produces the exact same ceiling pose.
        let desktop = DesktopHandle::default();
        desktop.begin_session(true);
        desktop.set_overlay_available(true);
        let mut watch_menu = MenuOverlay::new(MenuSetup {
            settings: QuestSettings::default(),
            settings_dir: None,
            links: Some(MenuLinks {
                connection: crate::connection::ConnectionStatusHandle::new(None),
                remote: crate::remote_settings::RemoteSettingsHandle::default(),
                target: crate::connection::ServerTargetHandle::new(None),
                discovery: None,
                video: None,
                desktop: Some(desktop),
                overlay_ex: None,
                pairing: None,
            }),
            open_at_start: false,
            battery: None,
        })
        .unwrap();
        let mut watch_out = OverlayFrameOutput::default();
        watch_menu.press_monitor(&lying(0, 0), true, &mut watch_out);
        assert!(watch_menu.vr_desktop_open);
        assert_eq!(watch_menu.vr_desktop_pose, pose);
        watch_out = OverlayFrameOutput::default();
        watch_menu.press_monitor(&lying(100, 0), true, &mut watch_out);
        assert!(
            !watch_menu.vr_desktop_open,
            "pressing Monitor a second time closes the in-VR desktop"
        );

        // Closing and reopening with the head turned recentres again.
        for (ms, left) in [(1_000, MENU), (1_060, 0)] {
            step(&mut menu, &lying(ms, left));
        }
        assert!(
            !menu.vr_desktop_open,
            "a Menu tap on an open screen closes it"
        );
        let upright = |ms: u64, left: u16| {
            let mut frame = input(ms, 0, 0.0);
            frame.inputs[LEFT] = lying(ms, left).inputs[LEFT];
            frame
        };
        for (ms, left) in [(2_000, MENU), (2_060, 0)] {
            step(&mut menu, &upright(ms, left));
        }
        assert!(menu.vr_desktop_open);
        assert!(
            menu.vr_desktop_pose.position[2] < -1.0,
            "back in front of the eyes"
        );
    }

    #[test]
    fn standalone_desktop_recentres_where_the_user_looks() {
        let menu = overlay(3.0);
        let layout = snail_openxr_client::DesktopLayout {
            curved: false,
            ..snail_openxr_client::DesktopLayout::default()
        };
        let head = lying_on_the_back(input(0, 0, 0.0)).head.unwrap();
        let anchor = menu.desktop_anchor(head);
        assert_eq!(anchor.position, head.position);
        // The cylinder (default) is centred on the anchor and faces along its -Z.
        assert!(near(
            geometry::rotate(anchor.orientation, [0.0, 0.0, -1.0]),
            geometry::UP
        ));
        let shape = snail_openxr_client::desktop_shape(anchor, layout, [1920, 1080]);
        let snail_openxr_client::DesktopShape::Quad { pose, .. } = shape else {
            panic!("flat by default: {shape:?}");
        };
        assert!(
            near(pose.position, [0.0, 0.5 + layout.distance_m, 0.0]),
            "{pose:?}"
        );
        assert!(near(
            geometry::rotate(pose.orientation, [0.0, 0.0, 1.0]),
            [0.0, -1.0, 0.0]
        ));

        // Default curved layout (cylinder) also lands overhead and hits cleanly along +Y.
        let curved_layout = snail_openxr_client::DesktopLayout::default();
        let curved_shape = snail_openxr_client::desktop_shape(anchor, curved_layout, [1920, 1080]);
        let hit = geometry::ray_hit_desktop([0.0, 0.5, 0.0], geometry::UP, curved_shape)
            .expect("upward ray hits ceiling cylinder");
        assert!(
            (hit.uv[0] - 0.5).abs() < 1e-3 && (hit.uv[1] - 0.5).abs() < 1e-3,
            "{:?}",
            hit.uv
        );
        assert!(
            near(hit.point, [0.0, 0.5 + curved_layout.distance_m, 0.0]),
            "{:?}",
            hit.point
        );
        let (kbd_pose, _) =
            geometry::keyboard_below_desktop(curved_shape, keyboard::KEYBOARD_ASPECT);
        assert!(kbd_pose.position[2] > 0.0);
        assert!(geometry::rotate(kbd_pose.orientation, [0.0, 0.0, 1.0])[1] < -0.5);

        // Upright, the anchor is the head's heading, as before.
        let head = input(0, 0, 0.0).head.unwrap();
        let anchor = menu.desktop_anchor(head);
        let before = snail_openxr_client::desktop_anchor(head);
        assert_eq!(anchor.position, before.position);
        for axis in [[1.0, 0.0, 0.0], geometry::UP, [0.0, 0.0, 1.0]] {
            assert!(near(
                geometry::rotate(anchor.orientation, axis),
                geometry::rotate(before.orientation, axis)
            ));
        }
    }

    #[test]
    fn brightness_dims_content_keyboard_and_toolbar_but_never_the_menu() {
        let mut menu = overlay(3.0);
        let output = step(&mut menu, &input(0, 0, 0.0));
        assert_eq!(output.brightness.dimmed(), None, "100 % by default");

        let half = crate::settings::Brightness::from_percent(50.0).unwrap();
        menu.brightness = half;
        let pose = RigidPose::IDENTITY;
        let uniforms = snail_ui::GooScene::new(
            snail_ui::GooField::new(10.0),
            snail_ui::Appearance::Nacar.liquid(),
        )
        .uniforms();
        let mut output = OverlayFrameOutput {
            quads: [
                PANEL,
                BEAM,
                CURSOR,
                KEYBOARD,
                KEYBOARD_BUBBLE,
                TOOLBAR,
                BEAM_2,
                CURSOR_2,
            ]
            .map(|layer| OverlayQuad::new(layer, pose, [1.0, 1.0]))
            .to_vec(),
            goo: [GOO_MENU, GOO_TOOLBAR, GOO_WATCH]
                .map(|layer| GooQuad {
                    layer,
                    pose,
                    size: [1.0, 1.0],
                    uniforms,
                    brightness: 1.0,
                })
                .to_vec(),
            ..OverlayFrameOutput::default()
        };
        menu.apply_brightness(0.0, &mut output);
        assert_eq!(output.brightness.scale(), half.color_scale());
        for quad in &output.quads {
            let expected = if matches!(quad.layer, KEYBOARD | KEYBOARD_BUBBLE | TOOLBAR) {
                half.color_scale()
            } else {
                1.0
            };
            assert_eq!(quad.brightness, expected, "layer {}", quad.layer);
        }
        for quad in &output.goo {
            let expected = if quad.layer == GOO_TOOLBAR {
                half.color_scale()
            } else {
                1.0
            };
            assert_eq!(quad.brightness, expected, "goo layer {}", quad.layer);
        }
    }

    #[test]
    fn holding_the_right_stick_opens_after_the_threshold_and_blocks_input() {
        let mut menu = overlay(1.0);
        // The click never reaches the PC while the overlay owns it, and a
        // press longer than a tap but shorter than the hold opens nothing.
        let mut ms = 0;
        while ms <= 800 {
            let output = step(&mut menu, &input(ms, B, 0.0));
            assert_eq!(output.forwarded_inputs[1].unwrap().buttons_pressed, 0);
            ms += 10;
        }
        step(&mut menu, &input(ms, 0, 0.0));
        assert!(!menu.open && !menu.desktop_mode);

        let start = ms + 100;
        let mut opened_at = None;
        for t in (start..start + 1_200).step_by(10) {
            let output = step(&mut menu, &input(t, B, 0.0));
            if menu.open && opened_at.is_none() {
                opened_at = Some(t - start);
                assert_eq!(
                    output.forwarded_inputs[1],
                    Some(ControllerInputSnapshot::ZERO)
                );
                assert_eq!(output.haptics.len(), 1);
                assert_eq!(layers(&output)[0], PANEL);
            }
        }
        assert_eq!(opened_at, Some(1_000));
        // Still holding after opening: neither closes nor leaks the click.
        let output = step(&mut menu, &input(start + 1_300, B, 0.0));
        assert!(menu.open);
        assert_eq!(
            output.forwarded_inputs[1],
            Some(ControllerInputSnapshot::ZERO)
        );
        // Releasing that click does not close it (it fired, it was not a tap),
        // nor does it switch desktop mode.
        step(&mut menu, &input(start + 1_400, 0, 0.0));
        assert!(menu.open && !menu.desktop_mode);
    }

    #[test]
    fn the_grip_carries_the_menu_softly_and_it_settles_after_release() {
        let mut menu = overlay(1.0);
        for t in (0..=1_200).step_by(10) {
            step(&mut menu, &input(t, B, 0.0));
        }
        assert!(menu.open && menu.arpa.is_some());
        step(&mut menu, &input(1_300, 0, 0.0));
        let open = menu.panel_pose;

        // Low on the main window, from panel pixels to the world.
        let window = arpa::vision_draw::MAIN_WINDOW_RECT;
        let (width, height) = arpa::PANEL_PX;
        let local = [
            ((window.x + window.w * 0.5) / width as f32 - 0.5) * arpa::stage::PANEL_M[0],
            (0.5 - (window.bottom() - 40.0) / height as f32) * arpa::stage::PANEL_M[1],
        ];
        let point = geometry::add(
            open.position,
            geometry::rotate(open.orientation, [local[0], local[1], 0.0]),
        );
        let aim = aim_at_point(open, point, 0.8);
        let frame = |ms, aim, grip, trigger| {
            let mut frame = input(ms, 0, trigger);
            frame.aim = [None, Some(aim)];
            if let Some(right) = &mut frame.inputs[1] {
                right.grip = grip;
            }
            frame
        };
        // A fist closed away from the menu and swept onto it does not take it.
        let away = RigidPose {
            orientation: [0.0, 1.0, 0.0, 0.0],
            ..aim
        };
        step(&mut menu, &frame(1_393, away, 1.0, 0.0));
        step(&mut menu, &frame(1_396, aim, 1.0, 0.0));
        assert!(menu.panel_grab.is_none());
        step(&mut menu, &frame(1_398, aim, 0.0, 0.0));
        // The trigger alone does not take it.
        step(&mut menu, &frame(1_400, aim, 0.0, 0.0));
        step(&mut menu, &frame(1_407, aim, 0.0, 1.0));
        assert!(menu.panel_grab.is_none());
        step(&mut menu, &frame(1_410, aim, 0.0, 0.0));
        step(&mut menu, &frame(1_414, aim, 1.0, 0.0));
        assert!(menu.panel_grab.is_some());
        step(&mut menu, &frame(1_428, aim, 1.0, 0.0));
        let still = geometry::sub(menu.panel_pose.position, open.position);
        assert!(geometry::length(still) < 1e-3, "no jump: {still:?}");

        let mut moved = aim;
        moved.position[0] += 0.4;
        step(&mut menu, &frame(1_442, moved, 1.0, 0.0));
        let first = menu.panel_pose.position[0] - open.position[0];
        assert!(first > 0.01 && first < 0.2, "it eases: {first}");

        // Released early, it still gets where the hand left it.
        step(&mut menu, &frame(1_456, moved, 0.0, 0.0));
        assert!(menu.panel_grab.is_none());
        let target = menu.panel_settle.expect("still settling");
        for ms in (1_470..3_000).step_by(14) {
            step(&mut menu, &frame(ms, moved, 0.0, 0.0));
        }
        assert!(menu.panel_settle.is_none());
        assert_eq!(menu.panel_pose.position, target.position);
    }

    #[test]
    fn open_menu_shows_laser_and_cursor_and_a_tap_closes() {
        let mut menu = overlay(2.0);
        for t in (0..=2_000).step_by(10) {
            step(&mut menu, &input(t, B, 0.0));
        }
        assert!(menu.open);
        step(&mut menu, &input(2_100, 0, 0.0));
        let output = step(&mut menu, &input(2_110, 0, 0.0));
        // The right controller points straight ahead at the panel.
        assert_eq!(layers(&output), [PANEL, BEAM, CURSOR]);
        let cursor = output.quads[2];
        assert!(cursor.pose.position[2] < -1.0);

        // A tap closes: laser/cursor disappear at once, fade settles cleanly, nothing leaks afterwards.
        step(&mut menu, &input(2_200, B, 0.0));
        assert!(menu.open);
        let closing = step(&mut menu, &input(2_300, 0, 0.0));
        assert!(!menu.open);
        assert!(!layers(&closing).contains(&BEAM) && !layers(&closing).contains(&CURSOR));
        let settled = step(&mut menu, &input(2_600, 0, 0.7));
        assert!(settled.quads.is_empty());
        assert_eq!(settled.forwarded_inputs[1].unwrap().trigger, 0.7);
    }

    /// One click of the right stick lasting `ms` from `at`.
    fn click_stick(menu: &mut MenuOverlay, at: u64, ms: u64) -> OverlayFrameOutput {
        for t in (at..at + ms).step_by(10) {
            step(menu, &input(t, B, 0.0));
        }
        step(menu, &input(at + ms, 0, 0.0))
    }

    #[test]
    fn tapping_the_right_stick_toggles_desktop_mode() {
        let mut menu = overlay(1.0);
        step(&mut menu, &input(0, 0, 0.0));
        assert!(!menu.desktop_mode && !menu.vr_desktop_open);

        // A tap well under 250 ms: the screen opens with the keyboard.
        let out = click_stick(&mut menu, 100, 120);
        assert!(menu.desktop_mode && menu.vr_desktop_open && !menu.open);
        assert!(!out.haptics.is_empty());
        // Another tap leaves it and puts the screen back as it was (closed);
        // its click never reached the PC.
        let held = step(&mut menu, &input(1_000, B, 0.0));
        assert_eq!(held.forwarded_inputs[1].unwrap().buttons_pressed, 0);
        step(&mut menu, &input(1_100, 0, 0.0));
        assert!(!menu.desktop_mode && !menu.vr_desktop_open);
    }

    #[test]
    fn desktop_mode_keeps_a_screen_that_was_already_open() {
        let mut menu = overlay(1.0);
        let mut out = OverlayFrameOutput::default();
        menu.open_vr_desktop(&input(0, 0, 0.0), &mut out);
        click_stick(&mut menu, 100, 100);
        assert!(menu.desktop_mode && menu.vr_desktop_open);
        click_stick(&mut menu, 600, 100);
        assert!(!menu.desktop_mode);
        assert!(menu.vr_desktop_open, "it was open before the mode");
    }

    #[test]
    fn closing_the_screen_leaves_desktop_mode() {
        let mut menu = overlay(1.0);
        click_stick(&mut menu, 0, 100);
        assert!(menu.desktop_mode);
        let mut out = OverlayFrameOutput::default();
        menu.close_vr_desktop(&mut out);
        step(&mut menu, &input(500, 0, 0.0));
        assert!(!menu.desktop_mode);
    }

    #[test]
    fn a_hold_opens_the_menu_and_never_toggles_desktop_mode() {
        let mut menu = overlay(1.0);
        for t in (0..1_100).step_by(10) {
            step(&mut menu, &input(t, B, 0.0));
        }
        step(&mut menu, &input(1_200, 0, 0.0));
        assert!(menu.open && !menu.desktop_mode && !menu.vr_desktop_open);
        // With the menu open a tap closes it, and that tap is not a toggle.
        click_stick(&mut menu, 2_000, 100);
        assert!(!menu.open && !menu.desktop_mode);
    }

    #[test]
    fn a_click_between_a_tap_and_a_hold_does_nothing() {
        let mut menu = overlay(1.0);
        click_stick(&mut menu, 0, 600);
        assert!(!menu.open && !menu.desktop_mode);
    }

    #[test]
    fn b_no_longer_opens_the_menu() {
        let mut menu = overlay(1.0);
        let b = touch_plus_buttons::B as u16;
        for t in (0..1_500).step_by(10) {
            let out = step(&mut menu, &input(t, b, 0.0));
            // B belongs to the game again.
            assert_eq!(out.forwarded_inputs[1].unwrap().buttons_pressed, b);
        }
        step(&mut menu, &input(1_600, 0, 0.0));
        assert!(!menu.open && !menu.desktop_mode);
    }

    /// `input` with the «Gota» layer and the right laser aimed from 30 cm
    /// in front of `point` (straight down -Z).
    fn rocio_input(
        ms: u64,
        right_buttons: u16,
        trigger: f32,
        point: [f32; 3],
    ) -> OverlayFrameInput {
        let mut frame = input(ms, right_buttons, trigger);
        frame.goo_available = true;
        frame.aim[RIGHT] = Some(RigidPose {
            position: [point[0], point[1], point[2] + 0.3],
            orientation: [0.0, 0.0, 0.0, 1.0],
        });
        frame
    }

    /// World point of a menu-plane point (metres from the lens centre, y down).
    fn on_menu(menu: &MenuOverlay, point: Point) -> [f32; 3] {
        let local = [
            point.x - rocio::LAYER_CENTER.x,
            -(point.y - rocio::LAYER_CENTER.y),
        ];
        offset_pose(menu.panel_pose, local[0], -local[1]).position
    }

    #[test]
    fn watch_shows_on_a_look_and_its_trigger_stays_out_of_the_game() {
        let mut menu = overlay(3.0);
        // Right controller forearm held across chest, back of wrist angled toward eyes.
        let position = [0.05, 1.32, -0.25];
        let eye = [0.0, 1.6, 0.0];
        let to_eye = geometry::normalize(geometry::sub(eye, position)).unwrap();
        let x = to_eye;
        let z = [1.0, 0.0, 0.0];
        let y = geometry::normalize(geometry::cross(z, x)).unwrap();
        let wrist_aim = RigidPose {
            position,
            orientation: geometry::from_axes(x, y, z),
        };
        let placed = menu
            .watch
            .place(
                wrist_aim,
                RigidPose {
                    position: eye,
                    orientation: [0.0, 0.0, 0.0, 1.0],
                },
            )
            .unwrap();
        // The head looks at the watch.
        let back = geometry::normalize(geometry::sub(eye, placed.plane.position)).unwrap();
        let side = geometry::normalize(geometry::cross([0.0, 1.0, 0.0], back)).unwrap();
        let head = RigidPose {
            position: eye,
            orientation: geometry::from_axes(side, geometry::cross(back, side), back),
        };
        let monitor = offset_pose(
            placed.plane,
            watch::MONITOR_CENTER.x,
            watch::MONITOR_CENTER.y,
        )
        .position;
        let normal = geometry::rotate(placed.plane.orientation, [0.0, 0.0, 1.0]);
        let frame = |ms: u64, aimed: bool, left_trigger: f32| {
            let mut frame = input(ms, 0, 0.0);
            frame.goo_available = true;
            frame.head = Some(head);
            frame.aim[RIGHT] = Some(wrist_aim);
            frame.aim[LEFT] = aimed.then_some(RigidPose {
                position: geometry::add(monitor, geometry::scale(normal, 0.3)),
                orientation: placed.plane.orientation,
            });
            frame.inputs[LEFT] = Some(ControllerInputSnapshot {
                trigger: left_trigger,
                ..ControllerInputSnapshot::ZERO
            });
            frame
        };

        // Not yet: the watch thread paints the face at startup; wait for first atlas + glance.
        assert!(step(&mut menu, &frame(0, false, 0.0))
            .foreground_goo
            .is_empty());
        // The watch thread paints the face at startup; the layer waits for it.
        let mut ms = 300;
        let started = std::time::Instant::now();
        let output = loop {
            let output = step(&mut menu, &frame(ms, false, 0.0));
            if !output.foreground_goo.is_empty() || started.elapsed().as_secs() > 5 {
                break output;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
            ms += 10;
        };
        assert!(!menu.open);
        assert_eq!(output.foreground_goo.len(), 1);
        assert_eq!(output.foreground_goo[0].layer, GOO_WATCH);
        assert_eq!(output.foreground_goo[0].size, watch::WATCH_SIZE_M);

        // Popped in; the left laser arrives with the trigger released.
        ms += 2_000;
        let output = step(&mut menu, &frame(ms, true, 0.0));
        assert!(output.foreground_quads.iter().any(|q| q.layer == BEAM));
        assert!(output.foreground_quads.iter().any(|q| q.layer == CURSOR));
        assert_eq!(output.haptics.len(), 1, "hover tick");
        // Pulling it presses Monitor and the game does not see the pull.
        let output = step(&mut menu, &frame(ms + 10, true, 0.9));
        assert!(output.desktop_recenter, "Monitor recentres the desktop");
        assert_eq!(output.forwarded_inputs[LEFT].unwrap().trigger, 0.0);
        // Leaving with the trigger held keeps it masked until released.
        let output = step(&mut menu, &frame(ms + 20, false, 0.9));
        assert!(!output.desktop_recenter);
        assert_eq!(output.forwarded_inputs[LEFT].unwrap().trigger, 0.0);
        step(&mut menu, &frame(ms + 30, false, 0.0));
        let output = step(&mut menu, &frame(ms + 40, false, 0.8));
        assert_eq!(output.forwarded_inputs[LEFT].unwrap().trigger, 0.8);

        // A trigger already held when the laser arrives is the game's.
        let output = step(&mut menu, &frame(ms + 50, true, 0.8));
        assert!(!output.desktop_recenter);
        assert_eq!(output.forwarded_inputs[LEFT].unwrap().trigger, 0.8);
        assert!(!output.foreground_quads.iter().any(|q| q.layer == BEAM));
    }

    /// Bare hands: the watch sits on the real right wrist and the left index
    /// finger presses it by touching it, with no laser and no pinch.
    #[test]
    fn a_bare_finger_presses_the_watch_on_a_bare_wrist() {
        let mut menu = overlay(3.0);
        let eye = [0.0, 1.6, 0.0];
        // Right forearm across the chest, back of the hand turned to the eyes.
        let wrist_position = [0.05, 1.32, -0.25];
        let to_eye = geometry::normalize(geometry::sub(eye, wrist_position)).unwrap();
        let across = [1.0, 0.0, 0.0];
        let z = geometry::normalize(geometry::sub(
            across,
            geometry::scale(to_eye, geometry::dot(across, to_eye)),
        ))
        .unwrap();
        let wrist = RigidPose {
            position: wrist_position,
            orientation: geometry::from_axes(geometry::cross(to_eye, z), to_eye, z),
        };
        let placed = menu
            .watch
            .place(menu.watch.anchor_from_wrist(wrist), RigidPose::IDENTITY)
            .unwrap();
        let back = geometry::normalize(geometry::sub(eye, placed.plane.position)).unwrap();
        let side = geometry::normalize(geometry::cross([0.0, 1.0, 0.0], back)).unwrap();
        let head = RigidPose {
            position: eye,
            orientation: geometry::from_axes(side, geometry::cross(back, side), back),
        };
        let monitor = offset_pose(
            placed.plane,
            watch::MONITOR_CENTER.x,
            watch::MONITOR_CENTER.y,
        )
        .position;
        let normal = geometry::rotate(placed.plane.orientation, [0.0, 0.0, 1.0]);
        let tracked = snail_core::HAND_FLAG_TRACKED | snail_core::HAND_FLAG_PINCH_VALID;
        // The left index tip `depth` in front of `point` (`None`: far away).
        let frame_at = |ms: u64, point: [f32; 3], depth: Option<f32>| {
            let mut frame = input(ms, 0, 0.0);
            frame.goo_available = true;
            frame.head = Some(head);
            // Bare hands bring no controller aim of their own here.
            frame.aim = [None; 2];
            frame.inputs = [Some(ControllerInputSnapshot::ZERO); 2];
            frame.optical_hands[RIGHT] = Some(snail_core::HandTrackingHand {
                flags: tracked,
                wrist_position: wrist.position,
                wrist_orientation: wrist.orientation,
                ..snail_core::HandTrackingHand::default()
            });
            let tip = depth.map_or([-0.4, 1.0, -0.2], |depth| {
                geometry::add(point, geometry::scale(normal, depth))
            });
            let left_wrist = [-0.2, 1.2, -0.2];
            let mut left = snail_core::HandTrackingHand {
                flags: tracked,
                wrist_position: left_wrist,
                valid_joint_mask: 1 << 10,
                ..snail_core::HandTrackingHand::default()
            };
            left.joints[10] = snail_core::CompactHandJoint::encode(
                geometry::sub(tip, left_wrist),
                [0.0, 0.0, 0.0, 1.0],
            )
            .unwrap();
            frame.optical_hands[LEFT] = Some(left);
            frame
        };
        let frame = |ms: u64, depth: Option<f32>| frame_at(ms, monitor, depth);

        let mut ms = 0;
        let started = std::time::Instant::now();
        loop {
            let output = step(&mut menu, &frame(ms, None));
            if !output.foreground_goo.is_empty() || started.elapsed().as_secs() > 5 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
            ms += 10;
        }
        ms += 2_000;
        let output = step(&mut menu, &frame(ms, None));
        assert_eq!(output.foreground_goo.len(), 1, "the glance shows the watch");

        // Coming close hovers: a cursor under the finger, no beam, no press.
        let output = step(&mut menu, &frame(ms + 10, Some(0.03)));
        assert!(output.foreground_quads.iter().any(|q| q.layer == CURSOR));
        assert!(!output.foreground_quads.iter().any(|q| q.layer == BEAM));
        assert!(!output.desktop_recenter);
        // Touching it presses Monitor.
        let output = step(&mut menu, &frame(ms + 20, Some(0.002)));
        assert!(output.desktop_recenter, "the touch pressed Monitor");
        // Holding the finger there does not press again; lifting and touching does.
        let output = step(&mut menu, &frame(ms + 30, Some(-0.005)));
        assert!(!output.desktop_recenter);
        step(&mut menu, &frame(ms + 40, Some(0.03)));
        step(&mut menu, &frame(ms + 50, None));
        // A finger arriving through the wrist (from behind) presses nothing.
        step(&mut menu, &frame(ms + 60, Some(-0.01)));
        let output = step(&mut menu, &frame(ms + 70, Some(0.002)));
        assert!(!output.desktop_recenter);

        // Touching the face opens the menu, which leaves the wrist and
        // floats about 0.7 m away, by the right arm.
        step(&mut menu, &frame(ms + 80, None));
        step(
            &mut menu,
            &frame_at(ms + 90, placed.plane.position, Some(0.03)),
        );
        step(
            &mut menu,
            &frame_at(ms + 100, placed.plane.position, Some(0.002)),
        );
        assert!(menu.watch.is_expanded(), "the touch opened the menu");
        let mut ms = ms + 110;
        let mut output = step(&mut menu, &frame(ms, None));
        assert!(menu.watch.is_afloat());
        for _ in 0..300 {
            ms += 10;
            output = step(&mut menu, &frame(ms, None));
        }
        let floating = output.foreground_goo[0].pose;
        let away = geometry::length(geometry::sub(floating.position, eye));
        assert!((0.5..=0.7).contains(&away), "{away} m from the eyes");
        assert!(floating.position[0] > eye[0] + 0.1, "by the right arm");
        // Out of reach of the finger, the left hand's ray and pinch work it.
        let ray_from = [-0.2, 1.25, -0.25];
        let to_menu = geometry::normalize(geometry::sub(floating.position, ray_from)).unwrap();
        let ray = |ms: u64, pinch: f32| {
            let mut frame = frame(ms, None);
            frame.aim[LEFT] = Some(RigidPose {
                position: ray_from,
                orientation: geometry::billboard(ray_from, geometry::sub(ray_from, to_menu))
                    .unwrap()
                    .orientation,
            });
            frame.inputs[LEFT] = Some(ControllerInputSnapshot {
                trigger: pinch,
                ..ControllerInputSnapshot::ZERO
            });
            frame
        };
        let output = step(&mut menu, &ray(ms + 10, 0.0));
        assert!(output.foreground_quads.iter().any(|q| q.layer == CURSOR));
        assert!(output.foreground_quads.iter().any(|q| q.layer == BEAM));
        let output = step(&mut menu, &ray(ms + 20, 1.0));
        assert_eq!(
            output.forwarded_inputs[LEFT].map(|input| input.trigger),
            Some(0.0),
            "the pinch stays out of the game"
        );
        // The watch's own hand works it just as well, by its ray and pinch.
        let ray_from = [0.25, 1.25, -0.25];
        let to_menu = geometry::normalize(geometry::sub(floating.position, ray_from)).unwrap();
        let right_ray = |ms: u64, pinch: f32| {
            let mut frame = frame(ms, None);
            frame.aim[RIGHT] = Some(RigidPose {
                position: ray_from,
                orientation: geometry::billboard(ray_from, geometry::sub(ray_from, to_menu))
                    .unwrap()
                    .orientation,
            });
            frame.inputs[RIGHT] = Some(ControllerInputSnapshot {
                trigger: pinch,
                ..ControllerInputSnapshot::ZERO
            });
            frame
        };
        step(&mut menu, &ray(ms + 30, 0.0));
        let output = step(&mut menu, &right_ray(ms + 40, 0.0));
        assert!(output.foreground_quads.iter().any(|q| q.layer == CURSOR));
        let output = step(&mut menu, &right_ray(ms + 50, 1.0));
        assert_eq!(
            output.forwarded_inputs[RIGHT].map(|input| input.trigger),
            Some(0.0),
            "the watch hand's pinch stays out of the game too"
        );
    }

    /// A PC with clips on: the bubble pops in with the menu, a tap unfolds
    /// it and «Save clip» asks the PC for a clip.
    #[test]
    fn streamers_bubble_unfolds_and_saves_a_clip() {
        use snail_protocol::{
            ClipResult, Message, Sequence, SettingApply, SettingDescriptor, SettingId,
            SettingRange, SettingValue, SettingsSnapshot, StreamersFlags, StreamersStatus,
            WireList,
        };
        let remote = crate::remote_settings::RemoteSettingsHandle::default();
        remote.begin_session(true);
        remote.begin_streamers(true);
        let setting = |id, value, range| SettingDescriptor {
            id,
            value,
            range,
            apply: SettingApply::Live,
        };
        let options = |options| SettingRange::Enum { options };
        let settings = [
            setting(
                SettingId::CLIPS_ENABLED,
                SettingValue::Bool(true),
                SettingRange::Bool,
            ),
            setting(SettingId::CLIP_SECONDS, SettingValue::Enum(3), options(11)),
            setting(SettingId::CLIP_QUALITY, SettingValue::Enum(1), options(3)),
            setting(
                SettingId::CLIP_MIC,
                SettingValue::Bool(false),
                SettingRange::Bool,
            ),
            setting(
                SettingId::MIRROR_ENABLED,
                SettingValue::Bool(false),
                SettingRange::Bool,
            ),
            setting(
                SettingId::SPECTATOR_RESOLUTION,
                SettingValue::Enum(1),
                options(3),
            ),
            setting(SettingId::SPECTATOR_VIEW, SettingValue::Enum(0), options(2)),
            setting(SettingId::CLIP_CODEC, SettingValue::Enum(0), options(3)),
        ];
        assert!(remote.receive(&Message::SettingsSnapshot(SettingsSnapshot {
            sequence: Sequence::new(1),
            revision: 1,
            settings: WireList::new(&settings),
        })));
        assert!(remote.receive(&Message::StreamersStatus(StreamersStatus {
            sequence: Sequence::new(0),
            result: ClipResult::Report,
            flags: StreamersFlags::RECORDING,
            codecs: 1,
            buffered_ms: 30_000,
            ram_kib: 80_000,
            last_clip_ms: 0,
            mirror_fps_x10: 0,
            saved_clips: 0,
        })));
        let mut menu = MenuOverlay::new(MenuSetup {
            settings: QuestSettings {
                menu_hold: MenuHold::from_seconds(2.0).unwrap(),
                ..QuestSettings::with_rocio()
            },
            settings_dir: None,
            links: Some(MenuLinks {
                connection: crate::connection::ConnectionStatusHandle::new(None),
                remote: remote.clone(),
                target: crate::connection::ServerTargetHandle::new(None),
                discovery: None,
                video: None,
                desktop: None,
                overlay_ex: None,
                pairing: None,
            }),
            open_at_start: false,
            battery: None,
        })
        .unwrap();
        let away = [5.0, 5.0, 5.0];
        for t in (0..=2_000).step_by(10) {
            step(&mut menu, &rocio_input(t, B, 0.0, away));
        }
        assert!(menu.open);
        let mut ms = 2_100;
        let started = std::time::Instant::now();
        loop {
            let output = step(&mut menu, &rocio_input(ms, 0, 0.0, away));
            if output.goo.iter().any(|goo| goo.layer == GOO_SIDE) {
                break;
            }
            assert!(started.elapsed().as_secs() < 5, "the bubble never showed");
            std::thread::sleep(std::time::Duration::from_millis(5));
            ms += 10;
        }
        // Settle, point at the folded drop and pull: it unfolds.
        for _ in 0..200 {
            ms += 10;
            step(&mut menu, &rocio_input(ms, 0, 0.0, away));
        }
        let drop = on_menu(&menu, Side::Streamers.bubble_center());
        ms += 10;
        let hovering = step(&mut menu, &rocio_input(ms, 0, 0.0, drop));
        assert!(
            layers(&hovering).contains(&CURSOR),
            "the laser is on the bubble"
        );
        ms += 10;
        step(&mut menu, &rocio_input(ms, 0, 1.0, drop));
        assert!(menu.streamers.bubble.animating(ms as f64 * 1e-3));
        ms += 10;
        step(&mut menu, &rocio_input(ms, 0, 0.0, drop));
        for _ in 0..200 {
            ms += 10;
            step(&mut menu, &rocio_input(ms, 0, 0.0, away));
        }
        // The panel covers the lens: no Rocío lens screen or drops meanwhile.
        ms += 10;
        let open = step(&mut menu, &rocio_input(ms, 0, 0.0, away));
        assert!(open.goo.iter().any(|goo| goo.layer == GOO_SIDE));
        assert!(!open.goo.iter().any(|goo| goo.layer == GOO_MENU));
        assert!(!layers(&open).contains(&PANEL));
        // «Save clip» (panel picture 192, 240).
        let save = on_menu(
            &menu,
            SideBubbles::panel_point(Side::Streamers, Point::new(192.0, 240.0)),
        );
        ms += 10;
        step(&mut menu, &rocio_input(ms, 0, 0.0, save));
        assert_eq!(menu.streamers.hover, Some(Control::Save));
        ms += 10;
        step(&mut menu, &rocio_input(ms, 0, 1.0, save));
        assert!(
            remote.snapshot().streamers.save.is_some(),
            "a save was queued"
        );
        assert_eq!(menu.streamers.save, SaveView::Saving);

        // Deliver Saved status, release trigger, and verify toast expires after 6s.
        assert_eq!(
            remote.take_outgoing(Sequence::new(1)),
            Some(crate::remote_settings::Outgoing::Query)
        );
        let save_seq = Sequence::new(42);
        assert!(remote.take_outgoing(save_seq).is_some());
        assert!(remote.receive(&Message::StreamersStatus(StreamersStatus {
            sequence: save_seq,
            result: ClipResult::Saved,
            flags: StreamersFlags::RECORDING,
            codecs: 1,
            buffered_ms: 30_000,
            ram_kib: 80_000,
            last_clip_ms: 30_000,
            mirror_fps_x10: 0,
            saved_clips: 1,
        })));
        ms += 10;
        step(&mut menu, &rocio_input(ms, 0, 0.0, save));
        assert_eq!(menu.streamers.save, SaveView::Saved(30));
        ms += 6_100;
        step(&mut menu, &rocio_input(ms, 0, 0.0, away));
        assert_eq!(menu.streamers.save, SaveView::Idle);

        // Dragging the slider off-panel still commits CLIP_SECONDS on trigger release.
        let slider_start = on_menu(
            &menu,
            SideBubbles::panel_point(Side::Streamers, Point::new(50.0, 190.0)),
        );
        ms += 10;
        step(&mut menu, &rocio_input(ms, 0, 0.0, slider_start));
        ms += 10;
        step(&mut menu, &rocio_input(ms, 0, 1.0, slider_start));
        assert!(menu.streamers.dragging.is_some());
        ms += 10;
        step(&mut menu, &rocio_input(ms, 0, 1.0, away));
        assert!(menu.streamers.dragging.is_some());
        ms += 10;
        step(&mut menu, &rocio_input(ms, 0, 0.0, away));
        assert!(menu.streamers.dragging.is_none());
        assert!(remote.snapshot().pending.is_some());

        // Session restart resets local/save state cleanly.
        remote.end_session();
        remote.begin_session(false);
        ms += 10;
        step(&mut menu, &rocio_input(ms, 0, 0.0, away));
        assert!(!menu.streamers.available);
        assert!(menu.streamers.local.is_none());
        assert_eq!(menu.streamers.save, SaveView::Idle);
    }

    #[test]
    fn tracking_drop_opens_over_the_lens_and_picks_a_source() {
        use snail_protocol::{
            Message, Sequence, SettingApply, SettingDescriptor, SettingId, SettingRange,
            SettingValue, SettingsSnapshot, WireList,
        };
        let remote = crate::remote_settings::RemoteSettingsHandle::default();
        remote.begin_session(true);
        remote.begin_body_session(true);
        remote.begin_tracking(true);
        let settings = [
            SettingDescriptor {
                id: SettingId::BODY_SOURCE,
                value: SettingValue::Enum(0),
                range: SettingRange::Enum { options: 3 },
                apply: SettingApply::Live,
            },
            SettingDescriptor {
                id: SettingId::BODY_AUTO_REAL,
                value: SettingValue::Bool(true),
                range: SettingRange::Bool,
                apply: SettingApply::Live,
            },
        ];
        assert!(remote.receive(&Message::SettingsSnapshot(SettingsSnapshot {
            sequence: Sequence::new(1),
            revision: 1,
            settings: WireList::new(&settings),
        })));
        let mut menu = MenuOverlay::new(MenuSetup {
            settings: QuestSettings {
                menu_hold: MenuHold::from_seconds(2.0).unwrap(),
                ..QuestSettings::with_rocio()
            },
            settings_dir: None,
            links: Some(MenuLinks {
                connection: crate::connection::ConnectionStatusHandle::new(None),
                remote: remote.clone(),
                target: crate::connection::ServerTargetHandle::new(None),
                discovery: None,
                video: None,
                desktop: None,
                overlay_ex: None,
                pairing: None,
            }),
            open_at_start: false,
            battery: None,
        })
        .unwrap();
        let away = [5.0, 5.0, 5.0];
        for t in (0..=2_000).step_by(10) {
            step(&mut menu, &rocio_input(t, B, 0.0, away));
        }
        assert!(menu.open);
        let mut ms = 2_100;
        let started = std::time::Instant::now();
        loop {
            let output = step(&mut menu, &rocio_input(ms, 0, 0.0, away));
            if output.goo.iter().any(|goo| goo.layer == GOO_SIDE) {
                break;
            }
            assert!(started.elapsed().as_secs() < 5, "the drop never showed");
            std::thread::sleep(std::time::Duration::from_millis(5));
            ms += 10;
        }
        assert!(!menu.streamers.bubble.available(Side::Streamers));
        assert!(menu.streamers.bubble.available(Side::Tracking));
        for _ in 0..200 {
            ms += 10;
            step(&mut menu, &rocio_input(ms, 0, 0.0, away));
        }
        let drop = on_menu(&menu, Side::Tracking.bubble_center());
        for (trigger, point) in [(0.0, drop), (1.0, drop), (0.0, drop)] {
            ms += 10;
            step(&mut menu, &rocio_input(ms, 0, trigger, point));
        }
        for _ in 0..200 {
            ms += 10;
            step(&mut menu, &rocio_input(ms, 0, 0.0, away));
        }
        assert_eq!(menu.streamers.bubble.active(), Some(Side::Tracking));
        ms += 10;
        let open = step(&mut menu, &rocio_input(ms, 0, 0.0, away));
        assert!(
            !open.goo.iter().any(|goo| goo.layer == GOO_MENU),
            "lens hidden"
        );

        // «Estimated» chip.
        let content = menu
            .streamers
            .tracking
            .content(snail_ui::Language::English, 0.0)
            .unwrap();
        let chip = tracking_face::control_rect(&content, tracking_face::TrackingControl::Source(1))
            .unwrap();
        let px = Point::new(chip.x + chip.w * 0.5, chip.y + chip.h * 0.5);
        let point = on_menu(&menu, SideBubbles::panel_point(Side::Tracking, px));
        ms += 10;
        step(&mut menu, &rocio_input(ms, 0, 0.0, point));
        assert_eq!(
            menu.streamers.tracking.hover,
            Some(tracking_face::TrackingControl::Source(1))
        );
        ms += 10;
        step(&mut menu, &rocio_input(ms, 0, 1.0, point));
        let pending = remote.snapshot().pending.expect("an update was queued");
        assert!(pending
            .changes
            .iter()
            .any(|c| c.id == SettingId::BODY_SOURCE && c.value == SettingValue::Enum(1)));
    }

    #[test]
    fn rocio_menu_swaps_the_chosen_drop_into_the_lens() {
        let mut menu = overlay_with(2.0, QuestSettings::with_rocio());
        let away = [5.0, 5.0, 5.0];
        for t in (0..=2_000).step_by(10) {
            step(&mut menu, &rocio_input(t, B, 0.0, away));
        }
        assert!(menu.open);
        // The menu thread paints the atlas at startup; the liquid waits for it.
        let mut ms = 2_100;
        let started = std::time::Instant::now();
        let output = loop {
            let output = step(&mut menu, &rocio_input(ms, 0, 0.0, away));
            if !output.goo.is_empty() || started.elapsed().as_secs() > 5 {
                break output;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
            ms += 10;
        };
        assert_eq!(output.goo.len(), 1);
        assert_eq!(output.goo[0].layer, GOO_MENU);
        assert_eq!(output.goo[0].pose, menu.panel_pose);
        let panel = output
            .quads
            .iter()
            .find(|quad| quad.layer == PANEL)
            .unwrap();
        let shift = geometry::sub(panel.pose.position, menu.panel_pose.position);
        assert!(
            (shift[0] + rocio::LAYER_CENTER.x).abs() < 1e-4,
            "lens right of the drops"
        );

        // Let the opening pop settle, then point at Audio and pull.
        ms += 2_000;
        step(&mut menu, &rocio_input(ms, 0, 0.0, away));
        let now = ms as f64 * 1e-3;
        let audio = on_menu(&menu, menu.rocio.motion(Bubble::Audio, now).center);
        ms += 10;
        let hovering = step(&mut menu, &rocio_input(ms, 0, 0.0, audio));
        assert_eq!(menu.rocio.hovered(), Some(Bubble::Audio));
        assert_eq!(
            layers(&hovering),
            [PANEL, BEAM, CURSOR],
            "PANEL must compose before BEAM and CURSOR so the laser dot stays visible"
        );
        // Trigger hysteresis survives across open-menu frames (pointer is not reset every frame).
        ms += 10;
        let choose_out = step(&mut menu, &rocio_input(ms, 0, 1.0, audio));
        assert_eq!(menu.rocio.active(), Bubble::Audio);
        ms += 10;
        let hold_out = step(&mut menu, &rocio_input(ms, 0, 0.5, away));
        assert!(
            menu.rocio_primary,
            "trigger at 0.5 (> 0.4 release) stays held"
        );

        let mut haptics = choose_out.haptics.len() + hold_out.haptics.len();
        let mut hidden = false;
        for _ in 0..150 {
            ms += 10;
            let output = step(&mut menu, &rocio_input(ms, 0, 0.0, away));
            haptics += output.haptics.len();
            hidden |= !output.quads.iter().any(|quad| quad.layer == PANEL);
        }
        assert_eq!(haptics, 2, "anticipation and landing");
        assert!(hidden, "the lens screen hides while it changes");
        assert_eq!(menu.shown_bubble, Some(Bubble::Audio));
        assert!(menu.open, "choosing a drop does not close the menu");
    }

    /// Steps with the same input until the menu thread has answered.
    fn step_until(
        menu: &mut MenuOverlay,
        ms: &mut u64,
        frame: impl Fn(u64) -> OverlayFrameInput,
        done: impl Fn(&MenuOverlay, &OverlayFrameOutput) -> bool,
    ) -> OverlayFrameOutput {
        for _ in 0..3_000 {
            *ms += 10;
            let output = step(menu, &frame(*ms));
            if done(menu, &output) {
                return output;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("the menu thread never answered");
    }

    #[test]
    fn arpa_lays_its_strokes_behind_the_panel_with_the_laser_on_top() {
        let mut menu = overlay(3.0);
        menu.open(&input(0, 0, 0.0), &mut OverlayFrameOutput::default());
        let mut ms = 1_000;
        let output = step_until(
            &mut menu,
            &mut ms,
            |ms| input(ms, 0, 0.0),
            |menu, output| {
                menu.renderer.panel_image().is_some()
                    && if arpa::vision_draw::ENABLED {
                        layers(output).contains(&PANEL)
                    } else {
                        layers(output).contains(&(STROKES + 2))
                    }
            },
        );
        if arpa::vision_draw::ENABLED {
            assert_eq!(layers(&output), [PANEL, BEAM, CURSOR]);
        } else {
            assert_eq!(
                layers(&output),
                [STROKES, STROKES + 1, STROKES + 2, PANEL, BEAM, CURSOR]
            );
            let distance = |quad: &OverlayQuad| -quad.pose.position[2];
            for pair in output.quads[..4].windows(2) {
                assert!(distance(&pair[0]) > distance(&pair[1]) + 0.02);
            }
        }
        assert!(output.goo.is_empty(), "no liquid layer of its own");
        // Every picture has the size its layer was made with.
        let specs = menu.layer_specs();
        let check_layers: &[usize] = if arpa::vision_draw::ENABLED {
            &[PANEL]
        } else {
            &[PANEL, STROKES, STROKES + 1, STROKES + 2]
        };
        for &layer in check_layers {
            let image = menu.latest_image(layer, 0).unwrap();
            assert!(image.matches(specs[layer]), "{layer}");
            assert!(menu.latest_image(layer, image.revision).is_none());
        }
    }

    #[test]
    fn arpa_ignores_drifting_sticks_and_uses_their_click() {
        let mut menu = overlay(3.0);
        menu.open(&input(0, 0, 0.0), &mut OverlayFrameOutput::default());
        let frame = |ms: u64, left: u64, axis: f32| {
            let mut frame = input(ms, 0, 0.0);
            for hand in [LEFT, RIGHT] {
                frame.inputs[hand] = Some(ControllerInputSnapshot {
                    thumbstick: [axis, axis],
                    buttons_pressed: if hand == LEFT { left as u16 } else { 0 },
                    ..ControllerInputSnapshot::ZERO
                });
            }
            frame
        };
        let mut ms = 1_000;
        step_until(
            &mut menu,
            &mut ms,
            |ms| frame(ms, 0, 0.0),
            |menu, _| menu.renderer.panel_image().is_some(),
        );
        for axis in [0.3, 1.0, -1.0, 0.9] {
            ms += 10;
            let output = step(&mut menu, &frame(ms, 0, axis));
            assert_eq!(menu.last_pointer.unwrap().scroll, 0.0);
            assert!(output.haptics.is_empty(), "{axis}");
            // The game sees no stick either.
            let forwarded = output.forwarded_inputs[LEFT].unwrap();
            assert_eq!(forwarded.thumbstick, [0.0, 0.0]);
        }
        assert_eq!(menu.appearance, Appearance::Nacar);
        // Under the visionOS redesign, clicking the left stick does not cycle
        // color themes or show the phantom Undo Color toast.
        let click = touch_plus_buttons::THUMBSTICK_CLICK;
        for _ in 0..20 {
            ms += 10;
            step(&mut menu, &frame(ms, click, 0.0));
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(menu.appearance, Appearance::Nacar);
    }

    #[test]
    fn the_alarm_opens_the_menu_calls_and_closes_it_again() {
        let mut menu = overlay(3.0);
        let b = touch_plus_buttons::B as u16;
        step(&mut menu, &input(1_000, 0, 0.0));
        let mut out = OverlayFrameOutput::default();
        menu.alarm_rings(true, &mut out);
        // Without the focus of the headset it waits, calling all the same.
        let mut away = input(1_010, 0, 0.0);
        away.focused = false;
        assert_eq!(step(&mut menu, &away).haptics.len(), 2);
        assert!(!menu.open);
        // Lying down it comes where the user looks.
        let output = step(&mut menu, &lying_on_the_back(input(1_020, 0, 0.0)));
        assert!(menu.open && layers(&output).contains(&PANEL));
        assert!(menu.panel_pose.position[1] > 1.0, "{:?}", menu.panel_pose);
        let calls = |menu: &mut MenuOverlay, from: u64| {
            (0..30)
                .map(|i| step(menu, &input(from + i * 100, 0, 0.0)).haptics)
                .filter(|haptics| haptics.iter().any(|h| h.amplitude > 0.6))
                .count()
        };
        assert_eq!(calls(&mut menu, 1_100), 2, "every 1.2 s");
        // B does not close a menu that still rings: it turns the alarm off.
        step(&mut menu, &input(4_100, b, 0.0));
        step(&mut menu, &input(4_200, 0, 0.0));
        assert!(menu.open);
        menu.alarm_rings(false, &mut out);
        assert!(!menu.open);
        assert_eq!(calls(&mut menu, 5_000), 0);

        // A menu the user had open stays open.
        menu.open(&input(9_000, 0, 0.0), &mut out);
        menu.alarm_rings(true, &mut out);
        step(&mut menu, &input(9_010, 0, 0.0));
        menu.alarm_rings(false, &mut out);
        assert!(menu.open);
    }

    #[test]
    fn sleep_mode_dims_without_steps_and_gives_the_brightness_back() {
        let mut menu = overlay(3.0);
        menu.brightness = crate::settings::Brightness::from_percent(80.0).unwrap();
        let scale = |menu: &mut MenuOverlay, dt: f32| {
            let mut output = OverlayFrameOutput::default();
            menu.apply_brightness(dt, &mut output);
            output.brightness.scale()
        };
        let own = scale(&mut menu, 0.011);
        assert_eq!(own, menu.brightness.color_scale());
        // One percent per message, as the menu thread sends them.
        let mut last = own;
        for percent in (5..80).rev() {
            menu.sleep_dim.target = Some(percent as f32);
            for _ in 0..20 {
                let next = scale(&mut menu, 0.011);
                assert!(next <= last && last - next < 0.004, "{last} {next}");
                last = next;
            }
        }
        for _ in 0..400 {
            last = scale(&mut menu, 0.011);
        }
        // Below the 20 % of the user's slider.
        let asleep = crate::settings::Brightness::scale_of(5.0);
        assert!((last - asleep).abs() < 1e-5 && last > 0.0);
        menu.sleep_dim.target = None;
        for _ in 0..400 {
            last = scale(&mut menu, 0.011);
        }
        assert_eq!(last, own);
        assert!(menu.sleep_dim.shown.is_none());
    }

    #[test]
    fn arpa_taps_the_hand_that_points() {
        let mut menu = overlay(3.0);
        menu.open(&input(0, 0, 0.0), &mut OverlayFrameOutput::default());
        let mut ms = 1_000;
        // Pointing at a bubble is felt once, in the hand of the laser.
        let on_audio = |ms: u64| {
            let mut frame = input(ms, 0, 0.0);
            frame.aim[RIGHT] = Some(RigidPose {
                position: [-0.47, 1.537, -0.3],
                orientation: [0.0, 0.0, 0.0, 1.0],
            });
            frame
        };
        let output = step_until(&mut menu, &mut ms, on_audio, |_, output| {
            !output.haptics.is_empty()
        });
        assert_eq!(output.haptics.len(), 1);
        assert_eq!(output.haptics[0].controller_id, ControllerId::RIGHT);
        assert!(output.haptics[0].amplitude < 0.2);
    }

    #[test]
    fn a_light_appearance_of_before_shows_as_the_closest_one() {
        let menu = overlay_with(
            3.0,
            QuestSettings {
                appearance: Appearance::FrutigerAereo,
                ..QuestSettings::default()
            },
        );
        assert_eq!(menu.appearance, Appearance::Azul);
        let previous = overlay_with(
            3.0,
            QuestSettings {
                appearance: Appearance::FrutigerAereo,
                ..QuestSettings::with_rocio()
            },
        );
        assert_eq!(previous.appearance, Appearance::FrutigerAereo);
    }

    #[test]
    fn without_the_gota_layer_the_menu_is_the_classic_panel() {
        let mut menu = overlay_with(2.0, QuestSettings::with_rocio());
        for t in (0..=2_000).step_by(10) {
            step(&mut menu, &input(t, B, 0.0));
        }
        let output = step(&mut menu, &input(2_100, 0, 0.0));
        assert!(output.goo.is_empty());
        assert_eq!(output.quads[0].pose, menu.panel_pose);
        assert_eq!(menu.rocio_layout, Some(false));
    }

    #[test]
    fn ring_appears_after_a_tap_of_the_right_stick() {
        let mut menu = overlay(3.0);
        for t in (0..250).step_by(10) {
            assert!(step(&mut menu, &input(t, B, 0.0)).quads.is_empty(), "{t}");
        }
        step(&mut menu, &input(500, B, 0.0));
        // The menu thread paints the ring asynchronously (after its first panel).
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while menu.renderer.ring_image().is_none() {
            assert!(std::time::Instant::now() < deadline, "ring never painted");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let output = step(&mut menu, &input(510, B, 0.0));
        assert_eq!(layers(&output), [RING]);
        let ring = output.quads[0];
        assert!((ring.pose.position[1] - (1.3 + RING_LIFT)).abs() < 1e-5);
    }

    #[test]
    fn lost_focus_resets_the_gesture() {
        let mut menu = overlay(2.0);
        for t in (0..1_500).step_by(10) {
            step(&mut menu, &input(t, B, 0.0));
        }
        let mut unfocused = input(1_500, B, 0.0);
        unfocused.focused = false;
        step(&mut menu, &unfocused);
        for t in (1_510..3_000).step_by(10) {
            step(&mut menu, &input(t, B, 0.0));
        }
        assert!(!menu.open, "the count restarted when focus came back");
        step(&mut menu, &input(3_600, B, 0.0));
        assert!(menu.open);
    }

    #[test]
    fn opens_by_itself_when_asked_and_requests_the_saved_refresh_rate() {
        let mut menu = MenuOverlay::new(MenuSetup {
            settings: QuestSettings {
                refresh_hz: Some(90),
                ..QuestSettings::default()
            },
            settings_dir: None,
            links: None,
            open_at_start: true,
            battery: None,
        })
        .unwrap();
        let mut unfocused = input(0, 0, 0.0);
        unfocused.focused = false;
        let output = step(&mut menu, &unfocused);
        assert!(!menu.open, "waits for focus");
        // The rate is asked for as soon as the runtime lists its rates.
        assert_eq!(output.request_refresh_hz, Some(90.0));
        let output = step(&mut menu, &input(10, 0, 0.0));
        assert!(menu.open);
        assert_eq!(output.request_refresh_hz, None, "asked once");
        // A short B press closes it like any other opening.
        step(&mut menu, &input(30, B, 0.0));
        step(&mut menu, &input(130, 0, 0.0));
        assert!(!menu.open);
    }

    #[test]
    fn a_pairing_request_opens_the_menu_once() {
        use crate::pairing::PairingPhase;

        let pairing = PairingHandle::new(None);
        let mut menu = MenuOverlay::new(MenuSetup {
            settings: QuestSettings::default(),
            settings_dir: None,
            links: Some(MenuLinks {
                connection: crate::connection::ConnectionStatusHandle::new(None),
                remote: crate::remote_settings::RemoteSettingsHandle::default(),
                target: crate::connection::ServerTargetHandle::new(None),
                discovery: None,
                video: None,
                desktop: None,
                overlay_ex: None,
                pairing: Some(pairing.clone()),
            }),
            open_at_start: false,
            battery: None,
        })
        .unwrap();
        step(&mut menu, &input(0, 0, 0.0));
        assert!(!menu.open, "nothing to pair");

        pairing.publish(PairingPhase::Required(None), false);
        let mut unfocused = input(10, 0, 0.0);
        unfocused.focused = false;
        step(&mut menu, &unfocused);
        assert!(!menu.open, "waits for focus");
        step(&mut menu, &input(20, 0, 0.0));
        assert!(menu.open);

        // Closed by the user: the same request does not open it again, not
        // even when it moves on.
        step(&mut menu, &input(30, B, 0.0));
        step(&mut menu, &input(130, 0, 0.0));
        assert!(!menu.open);
        pairing.publish(PairingPhase::EnterCode(None), false);
        step(&mut menu, &input(140, 0, 0.0));
        assert!(!menu.open);

        // Paired, and later asked again: a new request.
        pairing.publish(PairingPhase::Paired, true);
        step(&mut menu, &input(150, 0, 0.0));
        assert!(!menu.open);
        pairing.publish(PairingPhase::Required(None), true);
        step(&mut menu, &input(160, 0, 0.0));
        assert!(menu.open);
    }

    #[test]
    fn static_layers_upload_once() {
        let mut menu = overlay(3.0);
        let specs = menu.layer_specs();
        assert_eq!(specs.len(), STROKES + 3);
        let previous = overlay_with(3.0, QuestSettings::with_rocio());
        assert_eq!(previous.layer_specs().len(), STROKES);
        assert!(specs.len() <= snail_openxr_client::MAX_OVERLAY_LAYERS);
        for layer in [BEAM, CURSOR, BEAM_2, CURSOR_2] {
            let image = menu.latest_image(layer, 0).unwrap();
            assert!(image.matches(specs[layer]));
            assert!(menu.latest_image(layer, image.revision).is_none());
        }
        assert!(menu.latest_image(specs.len(), 0).is_none());
    }

    #[test]
    fn menu_tap_toggles_vr_desktop_blocks_aiming_hand_and_grabs() {
        const Y: u16 = touch_plus_buttons::Y as u16;
        let mut menu = overlay(3.0);

        let frame_with = |ms: u64,
                          left_btn: u16,
                          right_aim: RigidPose,
                          right_trigger: f32,
                          right_grip: f32|
         -> OverlayFrameInput {
            OverlayFrameInput {
                display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
                reference_space_generation: ReferenceSpaceGeneration::INITIAL,
                focused: true,
                head: Some(RigidPose {
                    position: [0.0, 1.6, 0.0],
                    orientation: [0.0, 0.0, 0.0, 1.0],
                }),
                aim: [
                    Some(RigidPose {
                        position: [-0.2, 1.2, -0.3],
                        // Point left hand away (+X) so it does not hit the screen.
                        orientation: geometry::yaw_rotation(-core::f32::consts::FRAC_PI_2),
                    }),
                    Some(right_aim),
                ],
                inputs: [
                    Some(ControllerInputSnapshot {
                        buttons_pressed: left_btn,
                        buttons_touched: left_btn,
                        ..ControllerInputSnapshot::ZERO
                    }),
                    Some(ControllerInputSnapshot {
                        trigger: right_trigger,
                        grip: right_grip,
                        ..ControllerInputSnapshot::ZERO
                    }),
                ],
                display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0, 90.0]),
                desktop_shape: None,
                grip: [None; 2],
                goo_available: false,
                opacity_available: true,
                optical_hands: [None; 2],
                glass_blur_gpu_us: 0,
                glass_blur_source: false,
            }
        };

        let aim_at_screen = RigidPose {
            position: [0.1, 1.5, -0.3],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        let aim_away = RigidPose {
            position: [0.1, 1.5, -0.3],
            orientation: geometry::yaw_rotation(core::f32::consts::FRAC_PI_2),
        };

        // A left Menu tap opens the in-VR desktop overlay; Y alone does nothing.
        step(&mut menu, &frame_with(0, Y, aim_at_screen, 0.0, 0.0));
        step(&mut menu, &frame_with(60, 0, aim_at_screen, 0.0, 0.0));
        step(&mut menu, &frame_with(160, Y, aim_at_screen, 0.0, 0.0));
        step(&mut menu, &frame_with(220, 0, aim_at_screen, 0.0, 0.0));
        step(&mut menu, &frame_with(260, Y, aim_at_screen, 0.0, 0.0));
        assert!(!menu.vr_desktop_open, "Y no longer opens the monitor");
        step(&mut menu, &frame_with(280, 0, aim_at_screen, 0.0, 0.0));
        let opened = step(
            &mut menu,
            &frame_with(320, MENU | Y, aim_at_screen, 0.8, 0.0),
        );
        assert!(menu.vr_desktop_open);
        // Right hand aims at the screen -> blocked from VRChat, keyboard + laser + cursor shown.
        assert_eq!(
            opened.forwarded_inputs[RIGHT],
            Some(ControllerInputSnapshot::ZERO)
        );
        assert_eq!(layers(&opened), [KEYBOARD, TOOLBAR, BEAM, CURSOR]);
        // Left hand aims away -> passes through to VRChat, minus Menu.
        assert_eq!(opened.forwarded_inputs[LEFT].unwrap().buttons_pressed, Y);

        // Aim right hand away -> trigger passes through to VRChat (after release);
        // the anchored keyboard and toolbar quads remain visible.
        step(&mut menu, &frame_with(360, 0, aim_away, 0.0, 0.0));
        let away = step(&mut menu, &frame_with(400, 0, aim_away, 0.9, 0.0));
        assert_eq!(away.forwarded_inputs[RIGHT].unwrap().trigger, 0.9);
        assert_eq!(layers(&away), [KEYBOARD, TOOLBAR]);

        // Grab with right grip while aiming at screen and move it to the right.
        let before_pos = menu.vr_desktop_pose.position;
        let kbd_before = away.quads[0].pose.position;
        let grab_start = step(&mut menu, &frame_with(450, 0, aim_at_screen, 0.0, 0.8));
        assert!(menu.vr_desktop_grab.is_some());
        assert_eq!(
            layers(&grab_start),
            [KEYBOARD, TOOLBAR, BEAM],
            "anchored keyboard renders before grab beam so the laser stays visible on top"
        );
        let moved_aim = RigidPose {
            position: [0.6, 1.5, -0.3],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        let grabbing = step(&mut menu, &frame_with(480, 0, moved_aim, 0.0, 0.8));
        assert_eq!(
            grabbing.forwarded_inputs[RIGHT],
            Some(ControllerInputSnapshot::ZERO)
        );
        assert!(menu.vr_desktop_pose.position[0] > before_pos[0] + 0.3);
        let kbd_after = grabbing
            .quads
            .iter()
            .find(|q| q.layer == KEYBOARD)
            .unwrap()
            .pose
            .position;
        assert!(
            kbd_after[0] > kbd_before[0] + 0.3,
            "anchored keyboard must follow the grabbed screen"
        );
        // Release grip ends grab.
        step(&mut menu, &frame_with(520, 0, moved_aim, 0.0, 0.0));
        assert!(menu.vr_desktop_grab.is_none());

        // Sweeping across the screen while ALREADY holding grip (e.g. VRChat Fist)
        // must NOT start a grab.
        step(&mut menu, &frame_with(540, 0, aim_away, 0.0, 0.9));
        step(&mut menu, &frame_with(560, 0, moved_aim, 0.0, 0.9));
        assert!(
            menu.vr_desktop_grab.is_none(),
            "already-held grip swept onto screen must not yank it"
        );
        step(&mut menu, &frame_with(580, 0, aim_away, 0.0, 0.0));

        // A second Menu tap closes it; the game never sees Menu itself.
        let closing = step(&mut menu, &frame_with(600, MENU, aim_away, 0.0, 0.0));
        assert!(!menu.vr_desktop_open);
        assert_eq!(closing.forwarded_inputs[LEFT].unwrap().buttons_pressed, 0);
    }

    #[test]
    fn a_bare_hand_carries_the_screen_but_never_resizes_or_pushes_it() {
        let mut menu = overlay(3.0);
        let frame_with = |ms: u64,
                          left_btn: u16,
                          right_aim: RigidPose,
                          right: ControllerInputSnapshot,
                          optical: bool|
         -> OverlayFrameInput {
            let mut frame = OverlayFrameInput {
                display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
                reference_space_generation: ReferenceSpaceGeneration::INITIAL,
                focused: true,
                head: Some(RigidPose {
                    position: [0.0, 1.6, 0.0],
                    orientation: [0.0, 0.0, 0.0, 1.0],
                }),
                aim: [
                    Some(RigidPose {
                        position: [-0.2, 1.2, -0.3],
                        orientation: geometry::yaw_rotation(-core::f32::consts::FRAC_PI_2),
                    }),
                    Some(right_aim),
                ],
                inputs: [
                    Some(ControllerInputSnapshot {
                        buttons_pressed: left_btn,
                        buttons_touched: left_btn,
                        ..ControllerInputSnapshot::ZERO
                    }),
                    Some(right),
                ],
                display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0, 90.0]),
                desktop_shape: None,
                grip: [None; 2],
                goo_available: false,
                opacity_available: true,
                optical_hands: [None; 2],
                glass_blur_gpu_us: 0,
                glass_blur_source: false,
            };
            if optical {
                frame.optical_hands[RIGHT] = Some(snail_core::HandTrackingHand {
                    flags: snail_core::HAND_FLAG_TRACKED | snail_core::HAND_FLAG_PINCH_VALID,
                    pinch_strength: [0, 0, 0, (right.grip * 255.0) as u8],
                    ..snail_core::HandTrackingHand::default()
                });
            }
            frame
        };
        let aim_at_screen = RigidPose {
            position: [0.1, 1.5, -0.3],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        let moved_aim = RigidPose {
            position: [0.6, 1.5, -0.3],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        let idle = ControllerInputSnapshot::ZERO;
        // The thumb-to-little-finger pinch arrives as grip (`hands::pinch_input`).
        // A stick never comes from a hand; it is set here to prove it is ignored.
        let pinch = ControllerInputSnapshot {
            grip: 0.9,
            thumbstick: [1.0, 1.0],
            ..ControllerInputSnapshot::ZERO
        };

        step(&mut menu, &frame_with(0, 0, aim_at_screen, idle, true));
        step(&mut menu, &frame_with(40, MENU, aim_at_screen, idle, true));
        step(&mut menu, &frame_with(80, 0, aim_at_screen, idle, true));
        assert!(menu.vr_desktop_open);
        let size = menu.vr_desktop_size;
        let before = menu.vr_desktop_pose.position;

        let grabbing = step(&mut menu, &frame_with(120, 0, aim_at_screen, pinch, true));
        let grab = menu.vr_desktop_grab.expect("the pinch grabs the screen");
        assert!(grab.optical);
        assert_eq!(
            grabbing.forwarded_inputs[RIGHT],
            Some(ControllerInputSnapshot::ZERO),
            "the grabbing pinch does not reach the game"
        );
        for ms in (160..=1_000).step_by(40) {
            step(&mut menu, &frame_with(ms, 0, moved_aim, pinch, true));
        }
        assert!(
            menu.vr_desktop_pose.position[0] > before[0] + 0.3,
            "it follows the hand"
        );
        assert_eq!(
            menu.vr_desktop_size, size,
            "a hand never resizes the screen"
        );
        assert_eq!(
            menu.vr_desktop_grab.map(|grab| grab.distance),
            Some(grab.distance),
            "a hand never pushes the screen away or pulls it closer"
        );
        step(&mut menu, &frame_with(1_040, 0, moved_aim, idle, true));
        assert!(
            menu.vr_desktop_grab.is_none(),
            "opening the fingers drops it"
        );

        // The same stick on a controller still resizes and pushes it away.
        let held = ControllerInputSnapshot {
            thumbstick: [0.0; 2],
            ..pinch
        };
        step(&mut menu, &frame_with(1_080, 0, moved_aim, held, false));
        let distance = menu.vr_desktop_grab.expect("controller grab").distance;
        for ms in (1_120..=1_600).step_by(40) {
            step(&mut menu, &frame_with(ms, 0, moved_aim, pinch, false));
        }
        assert!(menu.vr_desktop_size[0] > size[0]);
        assert!(menu.vr_desktop_grab.unwrap().distance > distance);
    }

    #[test]
    fn menu_button_only_reaches_the_game_without_an_overlay() {
        let with_menu = |ms: u64, left: u16| {
            let mut frame = input(ms, 0, 0.0);
            frame.inputs[LEFT] = Some(ControllerInputSnapshot {
                buttons_pressed: left,
                buttons_touched: left,
                ..ControllerInputSnapshot::ZERO
            });
            frame
        };
        // Overlay supported: Menu toggles the monitor and never reaches VRChat.
        let mut menu = overlay(3.0);
        let out = step(&mut menu, &with_menu(0, MENU));
        assert!(menu.vr_desktop_open);
        assert_eq!(out.forwarded_inputs[LEFT].unwrap().buttons_pressed, 0);
        // Held: still hidden, and holding does not toggle again.
        let held = step(&mut menu, &with_menu(500, MENU));
        assert!(menu.vr_desktop_open);
        assert_eq!(held.forwarded_inputs[LEFT].unwrap().buttons_pressed, 0);

        // No overlay on this PC: Menu is just another button for the game.
        let desktop = DesktopHandle::default();
        desktop.begin_session(true);
        desktop.set_overlay_available(false);
        let mut menu = MenuOverlay::new(MenuSetup {
            settings: QuestSettings::default(),
            settings_dir: None,
            links: Some(MenuLinks {
                connection: crate::connection::ConnectionStatusHandle::new(None),
                remote: crate::remote_settings::RemoteSettingsHandle::default(),
                target: crate::connection::ServerTargetHandle::new(None),
                discovery: None,
                video: None,
                desktop: Some(desktop),
                overlay_ex: None,
                pairing: None,
            }),
            open_at_start: false,
            battery: None,
        })
        .unwrap();
        let out = step(&mut menu, &with_menu(0, MENU));
        assert!(!menu.vr_desktop_open);
        assert_eq!(out.forwarded_inputs[LEFT].unwrap().buttons_pressed, MENU);
    }

    #[test]
    fn space_drag_toggle_row_flips_the_local_setting_and_needs_the_capability() {
        let mut ui = StreamersUi::new(None, Appearance::ALL[0], true, snail_ui::Language::English);
        let values = StreamersValues::default();
        assert!(!streamers_control_enabled(
            Control::SpaceDrag,
            values,
            0,
            false
        ));
        assert!(streamers_control_enabled(
            Control::SpaceDrag,
            values,
            0,
            true
        ));
        let hit = streamers_face::ControlHit {
            control: Control::SpaceDrag,
            stop: None,
        };
        let mut changes = Vec::new();
        streamers_press(&mut ui, LEFT, hit, values, 0.0, &mut changes);
        assert!(ui.space_drag);
        assert_eq!(ui.space_drag_changed, Some(true));
        streamers_press(&mut ui, LEFT, hit, values, 0.1, &mut changes);
        assert!(!ui.space_drag);
        assert_eq!(ui.space_drag_changed, Some(false));
        // Quest-local: nothing is asked of the PC.
        assert!(changes.is_empty());
    }

    #[test]
    fn space_drag_bits_follow_the_menu_button_only_when_negotiated() {
        use crate::menu::menu_button::{DOUBLE_GAP_MS, HOLD_MS};
        let hold_bit = snail_core::touch_plus_buttons::SPACE_DRAG_HOLD as u16;
        let reset_bit = snail_core::touch_plus_buttons::SPACE_DRAG_RESET as u16;
        let with_menu = |ms: u64, left: u16| {
            let mut frame = input(ms, 0, 0.0);
            frame.inputs[LEFT] = Some(ControllerInputSnapshot {
                buttons_pressed: left,
                buttons_touched: left,
                ..ControllerInputSnapshot::ZERO
            });
            frame
        };
        let build = |negotiated: bool, switch_on: bool| {
            let remote = crate::remote_settings::RemoteSettingsHandle::default();
            remote.begin_streamers(true);
            remote.begin_space_drag(negotiated);
            let desktop = DesktopHandle::default();
            desktop.begin_session(true);
            desktop.set_overlay_available(true);
            MenuOverlay::new(MenuSetup {
                settings: QuestSettings {
                    space_drag: switch_on,
                    ..QuestSettings::default()
                },
                settings_dir: None,
                links: Some(MenuLinks {
                    connection: crate::connection::ConnectionStatusHandle::new(None),
                    remote,
                    target: crate::connection::ServerTargetHandle::new(None),
                    discovery: None,
                    video: None,
                    desktop: Some(desktop),
                    overlay_ex: None,
                    pairing: None,
                }),
                open_at_start: false,
                battery: None,
            })
            .unwrap()
        };

        // Switch on and negotiated: hold -> HOLD while held, no monitor toggle.
        let mut menu = build(true, true);
        step(&mut menu, &with_menu(0, 0));
        let down = step(&mut menu, &with_menu(10, MENU));
        assert_eq!(down.forwarded_inputs[LEFT].unwrap().buttons_pressed, 0);
        let dragging = step(&mut menu, &with_menu(10 + HOLD_MS + 5, MENU));
        assert_eq!(
            dragging.forwarded_inputs[LEFT].unwrap().buttons_pressed,
            hold_bit
        );
        let after = step(&mut menu, &with_menu(600, 0));
        assert_eq!(after.forwarded_inputs[LEFT].unwrap().buttons_pressed, 0);
        assert!(!menu.vr_desktop_open);
        // Two quick taps: RESET for 250 ms, again without opening the monitor.
        step(&mut menu, &with_menu(1000, MENU));
        step(&mut menu, &with_menu(1060, 0));
        let second = step(&mut menu, &with_menu(1060 + DOUBLE_GAP_MS / 2, MENU));
        assert_eq!(
            second.forwarded_inputs[LEFT].unwrap().buttons_pressed,
            reset_bit
        );
        let later = step(&mut menu, &with_menu(1500, 0));
        assert_eq!(later.forwarded_inputs[LEFT].unwrap().buttons_pressed, 0);
        assert!(!menu.vr_desktop_open);

        // Switch off: the monitor answers instantly and no bit is ever set.
        let mut menu = build(true, false);
        let out = step(&mut menu, &with_menu(0, MENU));
        assert!(menu.vr_desktop_open);
        assert_eq!(out.forwarded_inputs[LEFT].unwrap().buttons_pressed, 0);

        // Switch on but the PC did not negotiate it: same as off.
        let mut menu = build(false, true);
        let out = step(&mut menu, &with_menu(0, MENU));
        assert!(menu.vr_desktop_open);
        assert_eq!(out.forwarded_inputs[LEFT].unwrap().buttons_pressed, 0);

        // Overlay unsupported (e.g. PC ran with --no-desktop) but SPACE_DRAG_V1 is
        // negotiated and enabled: space drag still works and Menu stays hidden from the game.
        let remote = crate::remote_settings::RemoteSettingsHandle::default();
        remote.begin_streamers(true);
        remote.begin_space_drag(true);
        let desktop = DesktopHandle::default();
        desktop.begin_session(true);
        desktop.set_overlay_available(false);
        let mut menu = MenuOverlay::new(MenuSetup {
            settings: QuestSettings {
                space_drag: true,
                ..QuestSettings::default()
            },
            settings_dir: None,
            links: Some(MenuLinks {
                connection: crate::connection::ConnectionStatusHandle::new(None),
                remote,
                target: crate::connection::ServerTargetHandle::new(None),
                discovery: None,
                video: None,
                desktop: Some(desktop),
                overlay_ex: None,
                pairing: None,
            }),
            open_at_start: false,
            battery: None,
        })
        .unwrap();
        step(&mut menu, &with_menu(0, 0));
        let down = step(&mut menu, &with_menu(10, MENU));
        assert_eq!(down.forwarded_inputs[LEFT].unwrap().buttons_pressed, 0);
        let dragging = step(&mut menu, &with_menu(10 + HOLD_MS + 5, MENU));
        assert_eq!(
            dragging.forwarded_inputs[LEFT].unwrap().buttons_pressed,
            hold_bit
        );
        assert!(!menu.vr_desktop_open);
    }

    #[test]
    fn standalone_desktop_anchors_keyboard_below_screen_and_emits_key_events() {
        let desktop = DesktopHandle::default();
        desktop.begin_session(true);
        desktop.set_pointer_available(true);
        desktop.set_keyboard_available(true);
        desktop.set_showing(Some(1));

        let mut menu = MenuOverlay::new(MenuSetup {
            settings: QuestSettings::default(),
            settings_dir: None,
            links: Some(MenuLinks {
                connection: crate::connection::ConnectionStatusHandle::new(None),
                remote: crate::remote_settings::RemoteSettingsHandle::default(),
                target: crate::connection::ServerTargetHandle::new(None),
                discovery: None,
                video: None,
                desktop: Some(desktop.clone()),
                overlay_ex: None,
                pairing: None,
            }),
            open_at_start: false,
            battery: None,
        })
        .unwrap();

        let screen_pose = RigidPose {
            position: [0.0, 1.5, -1.5],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        let screen_size = [1.6, 0.9];
        let shape = DesktopShape::Quad {
            pose: screen_pose,
            size: screen_size,
        };
        let (kbd_pose, _) = geometry::keyboard_below_desktop(shape, keyboard::KEYBOARD_ASPECT);
        assert!(
            kbd_pose.position[1] < screen_pose.position[1] - screen_size[1] * 0.5,
            "keyboard must sit below the virtual screen bottom edge"
        );

        let aim_at_kbd = RigidPose {
            position: [
                kbd_pose.position[0],
                kbd_pose.position[1],
                kbd_pose.position[2] + 0.5,
            ],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        let make_frame = |ms: u64, trigger: f32| OverlayFrameInput {
            display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
            reference_space_generation: ReferenceSpaceGeneration::INITIAL,
            focused: true,
            head: Some(RigidPose {
                position: [0.0, 1.6, 0.0],
                orientation: [0.0, 0.0, 0.0, 1.0],
            }),
            aim: [None, Some(aim_at_kbd)],
            inputs: [
                Some(ControllerInputSnapshot::ZERO),
                Some(ControllerInputSnapshot {
                    trigger,
                    ..ControllerInputSnapshot::ZERO
                }),
            ],
            display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0]),
            desktop_shape: Some(shape),
            grip: [None; 2],
            goo_available: false,
            opacity_available: true,
            optical_hands: [None; 2],
            glass_blur_gpu_us: 0,
            glass_blur_source: false,
        };

        let hover = step(&mut menu, &make_frame(10, 0.0));
        assert_eq!(layers(&hover), [KEYBOARD, BEAM, CURSOR]);
        let press = step(&mut menu, &make_frame(30, 0.85));
        assert!(!press.haptics.is_empty(), "key press gives haptic feedback");
        let down = desktop.take_key_event().expect("key down event queued");
        assert!(down.1, "first event is key down");
        step(&mut menu, &make_frame(60, 0.0));
        let up = desktop.take_key_event().expect("key up event queued");
        assert_eq!(up, (down.0, false));
    }

    #[test]
    fn vrchat_overlay_keyboard_types_blocks_input_and_grabs_together_with_screen() {
        let desktop = DesktopHandle::default();
        desktop.begin_session(true);
        desktop.set_pointer_available(true);
        desktop.set_overlay_available(true);
        desktop.set_keyboard_available(true);

        let mut menu = MenuOverlay::new(MenuSetup {
            settings: QuestSettings::default(),
            settings_dir: None,
            links: Some(MenuLinks {
                connection: crate::connection::ConnectionStatusHandle::new(None),
                remote: crate::remote_settings::RemoteSettingsHandle::default(),
                target: crate::connection::ServerTargetHandle::new(None),
                discovery: None,
                video: None,
                desktop: Some(desktop.clone()),
                overlay_ex: None,
                pairing: None,
            }),
            open_at_start: false,
            battery: None,
        })
        .unwrap();

        let make_frame = |ms: u64,
                          left_btn: u16,
                          right_aim: RigidPose,
                          right_trigger: f32,
                          right_grip: f32|
         -> OverlayFrameInput {
            OverlayFrameInput {
                display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
                reference_space_generation: ReferenceSpaceGeneration::INITIAL,
                focused: true,
                head: Some(RigidPose {
                    position: [0.0, 1.6, 0.0],
                    orientation: [0.0, 0.0, 0.0, 1.0],
                }),
                aim: [
                    Some(RigidPose {
                        position: [-0.2, 1.2, -0.3],
                        orientation: geometry::yaw_rotation(-core::f32::consts::FRAC_PI_2),
                    }),
                    Some(right_aim),
                ],
                inputs: [
                    Some(ControllerInputSnapshot {
                        buttons_pressed: left_btn,
                        buttons_touched: left_btn,
                        ..ControllerInputSnapshot::ZERO
                    }),
                    Some(ControllerInputSnapshot {
                        trigger: right_trigger,
                        grip: right_grip,
                        ..ControllerInputSnapshot::ZERO
                    }),
                ],
                display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0, 90.0]),
                desktop_shape: None,
                grip: [None; 2],
                goo_available: false,
                opacity_available: true,
                optical_hands: [None; 2],
                glass_blur_gpu_us: 0,
                glass_blur_source: false,
            }
        };

        let aim_away = RigidPose {
            position: [0.1, 1.5, -0.3],
            orientation: geometry::yaw_rotation(core::f32::consts::FRAC_PI_2),
        };
        // Open in-VR desktop overlay in VRChat with a left Menu tap.
        let opened = step(&mut menu, &make_frame(0, MENU, aim_away, 0.0, 0.0));
        step(&mut menu, &make_frame(60, 0, aim_away, 0.0, 0.0));
        assert!(menu.vr_desktop_open);
        assert_eq!(layers(&opened), [KEYBOARD, TOOLBAR]);

        // Aim directly at the anchored keyboard inside VRChat.
        let (kbd_pose, _) = geometry::keyboard_below_quad(
            menu.vr_desktop_pose,
            menu.vr_desktop_size,
            keyboard::KEYBOARD_ASPECT,
        );
        let aim_at_kbd = RigidPose {
            position: [
                kbd_pose.position[0],
                kbd_pose.position[1],
                kbd_pose.position[2] + 0.5,
            ],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        let hover = step(&mut menu, &make_frame(360, 0, aim_at_kbd, 0.0, 0.0));
        assert_eq!(layers(&hover), [KEYBOARD, TOOLBAR, BEAM, CURSOR]);
        assert_eq!(
            hover.forwarded_inputs[RIGHT],
            Some(ControllerInputSnapshot::ZERO),
            "aiming at keyboard inside VRChat must block VRChat controller input"
        );

        // Press and release a key inside VRChat.
        let press = step(&mut menu, &make_frame(390, 0, aim_at_kbd, 0.85, 0.0));
        assert_eq!(
            press.forwarded_inputs[RIGHT],
            Some(ControllerInputSnapshot::ZERO)
        );
        let down = desktop.take_key_event().expect("key down in VRChat");
        assert!(down.1);
        step(&mut menu, &make_frame(420, 0, aim_at_kbd, 0.0, 0.0));
        let up = desktop.take_key_event().expect("key up in VRChat");
        assert_eq!(up, (down.0, false));

        // Grabbing the keyboard itself with grip moves screen + keyboard together.
        let screen_before = menu.vr_desktop_pose.position;
        let grab_start = step(&mut menu, &make_frame(460, 0, aim_at_kbd, 0.0, 0.8));
        assert!(menu.vr_desktop_grab.is_some());
        assert_eq!(layers(&grab_start), [KEYBOARD, TOOLBAR, BEAM]);
        let moved_aim = RigidPose {
            position: [
                aim_at_kbd.position[0] + 0.5,
                aim_at_kbd.position[1],
                aim_at_kbd.position[2],
            ],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        let grabbing = step(&mut menu, &make_frame(490, 0, moved_aim, 0.0, 0.8));
        assert!(
            menu.vr_desktop_pose.position[0] > screen_before[0] + 0.25,
            "grabbing the keyboard must move the paired desktop screen with it"
        );
        let kbd_moved = grabbing
            .quads
            .iter()
            .find(|q| q.layer == KEYBOARD)
            .unwrap()
            .pose
            .position;
        assert!(kbd_moved[0] > kbd_pose.position[0] + 0.25);
        step(&mut menu, &make_frame(520, 0, moved_aim, 0.0, 0.0));
        assert!(menu.vr_desktop_grab.is_none());
    }

    /// Aim pose pointing straight at `target` from `distance` metres along +Z of
    /// `quad_pose` (so the ray hits the front face head-on).
    fn aim_at_point(quad_pose: RigidPose, target: [f32; 3], distance: f32) -> RigidPose {
        let normal = geometry::rotate(quad_pose.orientation, [0.0, 0.0, 1.0]);
        RigidPose {
            position: geometry::add(target, geometry::scale(normal, distance)),
            orientation: quad_pose.orientation,
        }
    }

    /// World position of a keyboard pixel `(px, py)` on `(kbd_pose, kbd_size)`.
    fn kbd_pixel_world(kbd_pose: RigidPose, kbd_size: [f32; 2], px: f32, py: f32) -> [f32; 3] {
        let lx = (px / keyboard::KEYBOARD_WIDTH as f32 - 0.5) * kbd_size[0];
        let ly = (0.5 - py / keyboard::KEYBOARD_HEIGHT as f32) * kbd_size[1];
        geometry::add(
            kbd_pose.position,
            geometry::rotate(kbd_pose.orientation, [lx, ly, 0.0]),
        )
    }

    /// Menu wired to a desktop session showing monitor 1 with `POINTER_V1`.
    fn desktop_menu() -> (MenuOverlay, DesktopHandle) {
        let desktop = DesktopHandle::default();
        desktop.begin_session(true);
        desktop.set_pointer_available(true);
        desktop.set_showing(Some(1));
        let menu = MenuOverlay::new(MenuSetup {
            settings: QuestSettings::default(),
            settings_dir: None,
            links: Some(MenuLinks {
                connection: crate::connection::ConnectionStatusHandle::new(None),
                remote: crate::remote_settings::RemoteSettingsHandle::default(),
                target: crate::connection::ServerTargetHandle::new(None),
                discovery: None,
                video: None,
                desktop: Some(desktop.clone()),
                overlay_ex: None,
                pairing: None,
            }),
            open_at_start: false,
            battery: None,
        })
        .unwrap();
        (menu, desktop)
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum DesktopEvent {
        Motion(f32),
        Button(PointerButtonId, bool),
    }

    /// One frame with the right laser yawed `deg` degrees off the screen
    /// centre; returns what the PC receives, motion first (as `network.rs`
    /// sends it), and the number of haptic pulses.
    fn desktop_step(
        menu: &mut MenuOverlay,
        desktop: &DesktopHandle,
        ms: u64,
        deg: f32,
        trigger: f32,
    ) -> (Vec<DesktopEvent>, usize) {
        let shape = DesktopShape::Quad {
            pose: RigidPose {
                position: [0.0, 1.5, -1.5],
                orientation: [0.0, 0.0, 0.0, 1.0],
            },
            size: [1.6, 0.9],
        };
        let frame = OverlayFrameInput {
            display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
            reference_space_generation: ReferenceSpaceGeneration::INITIAL,
            focused: true,
            head: Some(RigidPose {
                position: [0.0, 1.6, 0.0],
                orientation: [0.0, 0.0, 0.0, 1.0],
            }),
            aim: [
                None,
                Some(RigidPose {
                    position: [0.0, 1.5, 0.0],
                    orientation: geometry::yaw_rotation(-deg.to_radians()),
                }),
            ],
            inputs: [
                Some(ControllerInputSnapshot::ZERO),
                Some(ControllerInputSnapshot {
                    trigger,
                    ..ControllerInputSnapshot::ZERO
                }),
            ],
            display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0]),
            desktop_shape: Some(shape),
            grip: [None; 2],
            goo_available: false,
            opacity_available: true,
            optical_hands: [None; 2],
            glass_blur_gpu_us: 0,
            glass_blur_source: false,
        };
        let haptics = step(menu, &frame).haptics.len();
        let mut events = Vec::new();
        if let Some((_, u, _)) = desktop.take_pointer_motion() {
            events.push(DesktopEvent::Motion(u));
        }
        while let Some((button, pressed)) = desktop.take_pointer_button() {
            events.push(DesktopEvent::Button(button, pressed));
        }
        (events, haptics)
    }

    #[test]
    fn a_jerky_laser_click_reaches_the_pc_as_a_clean_click() {
        let (mut menu, desktop) = desktop_menu();
        let mut ms = 0;
        let mut events = Vec::new();
        let mut haptics = 0;
        let mut run = |deg: f32, trigger: f32, events: &mut Vec<DesktopEvent>| {
            let (new, pulses) = desktop_step(&mut menu, &desktop, ms, deg, trigger);
            events.extend(new);
            haptics += pulses;
            ms += 14;
        };
        for _ in 0..10 {
            run(5.0, 0.0, &mut events);
        }
        let aimed = events.clone();
        assert!(matches!(aimed.last(), Some(DesktopEvent::Motion(u)) if *u > 0.55));
        events.clear();
        // The pull jerks the laser 1.5° and lasts ~0.1 s.
        for (deg, trigger) in [
            (5.5, 0.2),
            (6.0, 0.45),
            (6.5, 0.8),
            (6.5, 0.9),
            (6.5, 0.9),
            (6.5, 0.9),
            (6.2, 0.3),
            (6.0, 0.0),
        ] {
            run(deg, trigger, &mut events);
        }
        assert_eq!(
            events,
            vec![
                DesktopEvent::Button(PointerButtonId::Left, true),
                DesktopEvent::Button(PointerButtonId::Left, false),
            ],
            "a click without motion in between"
        );

        // Holding past HOLD_TO_DRAG selects: press, then motion, then release.
        events.clear();
        run(6.0, 0.9, &mut events);
        for k in 0..30 {
            run(6.0 + k as f32 * 0.05, 0.9, &mut events);
        }
        run(7.5, 0.0, &mut events);
        assert_eq!(haptics, 1, "one light tick when the drag starts");
        assert_eq!(
            events.first(),
            Some(&DesktopEvent::Button(PointerButtonId::Left, true))
        );
        assert_eq!(
            events.last(),
            Some(&DesktopEvent::Button(PointerButtonId::Left, false))
        );
        assert!(events.iter().any(|e| matches!(e, DesktopEvent::Motion(_))));
    }

    #[test]
    fn aim_filter_and_click_stabilizer_work_together() {
        let (mut menu, desktop) = desktop_menu();
        let mut ms = 0_u64;
        let tau = core::f32::consts::TAU;

        // 1. Settle with realistic hand tremor for 0.5 s.
        for _ in 0..36 {
            let t = ms as f32 * 1e-3;
            let deg = 3.0 + 0.12 * (tau * 6.5 * t).sin() + 0.08 * (tau * 10.2 * t).sin();
            desktop_step(&mut menu, &desktop, ms, deg, 0.0);
            ms += 14;
        }

        // 2. Short jerky double-click amidst tremor -> 4 button events, zero motion between them.
        let mut events = Vec::new();
        for _ in 0..2 {
            for (jerk, trigger) in [
                (0.3, 0.25),
                (0.7, 0.45),
                (1.1, 0.8),
                (1.1, 0.9),
                (1.1, 0.9),
                (0.7, 0.3),
                (0.2, 0.0),
            ] {
                let t = ms as f32 * 1e-3;
                let tremor = 0.1 * (tau * 7.5 * t).sin();
                let (new, _) = desktop_step(&mut menu, &desktop, ms, 3.0 + jerk + tremor, trigger);
                events.extend(new);
                ms += 14;
            }
            let (new, _) = desktop_step(&mut menu, &desktop, ms, 3.2, 0.0);
            events.extend(new);
            ms += 14;
        }
        let buttons: Vec<_> = events
            .iter()
            .filter(|e| matches!(e, DesktopEvent::Button(PointerButtonId::Left, _)))
            .collect();
        assert_eq!(buttons.len(), 4, "{events:?}");
        assert!(
            events.iter().all(|e| !matches!(e, DesktopEvent::Motion(_))),
            "double-click with tremor must stay on one pixel: {events:?}"
        );

        // 3. Hold to drag -> press, then motion, then release.
        events.clear();
        for k in 0..30 {
            let (new, _) = desktop_step(&mut menu, &desktop, ms, 3.2 + k as f32 * 0.08, 0.9);
            events.extend(new);
            ms += 14;
        }
        let (new, _) = desktop_step(&mut menu, &desktop, ms, 5.6, 0.0);
        events.extend(new);
        assert_eq!(
            events.first(),
            Some(&DesktopEvent::Button(PointerButtonId::Left, true))
        );
        assert_eq!(
            events.last(),
            Some(&DesktopEvent::Button(PointerButtonId::Left, false))
        );
        assert!(events.iter().any(|e| matches!(e, DesktopEvent::Motion(_))));
    }

    #[test]
    fn vr_desktop_edge_click_completes_when_jerk_leaves_screen_and_blocks_vrchat() {
        let desktop = DesktopHandle::default();
        desktop.begin_session(true);
        desktop.set_overlay_available(true);
        desktop.set_pointer_available(true);
        let mut menu = MenuOverlay::new(MenuSetup {
            settings: QuestSettings::default(),
            settings_dir: None,
            links: Some(MenuLinks {
                connection: crate::connection::ConnectionStatusHandle::new(None),
                remote: crate::remote_settings::RemoteSettingsHandle::default(),
                target: crate::connection::ServerTargetHandle::new(None),
                discovery: None,
                video: None,
                desktop: Some(desktop.clone()),
                overlay_ex: None,
                pairing: None,
            }),
            open_at_start: false,
            battery: None,
        })
        .unwrap();

        let make_frame = |ms: u64, yaw_deg: f32, trigger: f32| OverlayFrameInput {
            display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
            reference_space_generation: ReferenceSpaceGeneration::INITIAL,
            focused: true,
            head: Some(RigidPose::IDENTITY),
            aim: [
                None,
                Some(RigidPose {
                    position: [0.0, 0.0, 0.0],
                    orientation: geometry::yaw_rotation(-yaw_deg.to_radians()),
                }),
            ],
            inputs: [
                None,
                Some(ControllerInputSnapshot {
                    trigger,
                    ..ControllerInputSnapshot::ZERO
                }),
            ],
            display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0]),
            desktop_shape: None,
            grip: [None; 2],
            goo_available: false,
            opacity_available: true,
            optical_hands: [None; 2],
            glass_blur_gpu_us: 0,
            glass_blur_source: false,
        };

        menu.open_vr_desktop(&make_frame(0, 0.0, 0.0), &mut OverlayFrameOutput::default());
        // Screen sits at z = -1.35 m with width = 1.4 m -> right edge is at atan(0.7/1.35) ≈ 27.4°.
        // Aim just inside the right edge (26.0°), then jerk off-screen (29.0°) as trigger pulls.
        let mut ms = 14_u64;
        for _ in 0..5 {
            step(&mut menu, &make_frame(ms, 26.0, 0.0));
            ms += 14;
        }
        let _ = desktop.take_pointer_motion();
        while desktop.take_pointer_button().is_some() {}

        let mut events = Vec::new();
        for (deg, trigger) in [
            (26.5, 0.25),
            (29.0, 0.45),
            (29.5, 0.85),
            (29.5, 0.90),
            (29.0, 0.20),
            (28.5, 0.0),
        ] {
            let out = step(&mut menu, &make_frame(ms, deg, trigger));
            if trigger >= 0.2 {
                assert_eq!(
                    out.forwarded_inputs[RIGHT],
                    Some(ControllerInputSnapshot::ZERO),
                    "trigger during edge click must not leak to VRChat (deg={deg}, trigger={trigger})"
                );
            }
            if let Some((_, u, _)) = desktop.take_pointer_motion() {
                events.push(DesktopEvent::Motion(u));
            }
            while let Some((b, p)) = desktop.take_pointer_button() {
                events.push(DesktopEvent::Button(b, p));
            }
            ms += 14;
        }
        assert_eq!(
            events,
            vec![
                DesktopEvent::Button(PointerButtonId::Left, true),
                DesktopEvent::Button(PointerButtonId::Left, false),
            ],
            "edge click must complete cleanly even when jerk leaves the screen"
        );
    }

    #[test]
    fn hand_switch_does_not_spuriously_prearm_cursor() {
        let (mut menu, desktop) = desktop_menu();
        let shape = DesktopShape::Quad {
            pose: RigidPose {
                position: [0.0, 1.5, -1.5],
                orientation: [0.0, 0.0, 0.0, 1.0],
            },
            size: [1.6, 0.9],
        };
        let two_hand_frame = |ms: u64, left_deg: f32, left_trigger: f32| OverlayFrameInput {
            display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
            reference_space_generation: ReferenceSpaceGeneration::INITIAL,
            focused: true,
            head: Some(RigidPose {
                position: [0.0, 1.6, 0.0],
                orientation: [0.0, 0.0, 0.0, 1.0],
            }),
            aim: [
                Some(RigidPose {
                    position: [0.0, 1.5, 0.0],
                    orientation: geometry::yaw_rotation(-left_deg.to_radians()),
                }),
                Some(RigidPose {
                    position: [0.0, 1.5, 0.0],
                    orientation: [0.0, 0.0, 0.0, 1.0],
                }),
            ],
            inputs: [
                Some(ControllerInputSnapshot {
                    trigger: left_trigger,
                    ..ControllerInputSnapshot::ZERO
                }),
                Some(ControllerInputSnapshot::ZERO),
            ],
            display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0]),
            desktop_shape: Some(shape),
            grip: [None; 2],
            goo_available: false,
            opacity_available: true,
            optical_hands: [None; 2],
            glass_blur_gpu_us: 0,
            glass_blur_source: false,
        };

        // Start pointing with right hand, then pull left trigger (0.8) to switch hands.
        step(&mut menu, &two_hand_frame(0, 0.0, 0.0));
        let _ = desktop.take_pointer_motion();
        step(&mut menu, &two_hand_frame(14, 0.0, 0.8));
        let _ = desktop.take_pointer_motion();
        // While wait_release is active (still holding 0.7), moving left hand must move cursor
        // immediately rather than freezing for 150 ms in PreArm.
        step(&mut menu, &two_hand_frame(28, 3.0, 0.7));
        assert!(
            desktop.take_pointer_motion().is_some(),
            "cursor must not freeze in PreArm while waiting for hand-switch release"
        );
    }

    #[test]
    fn keyboard_hide_fades_releases_mods_shows_bubble_and_tap_restores() {
        let desktop = DesktopHandle::default();
        desktop.begin_session(true);
        desktop.set_pointer_available(true);
        desktop.set_keyboard_available(true);
        desktop.set_showing(Some(1));

        let mut menu = MenuOverlay::new(MenuSetup {
            settings: QuestSettings::default(),
            settings_dir: None,
            links: Some(MenuLinks {
                connection: crate::connection::ConnectionStatusHandle::new(None),
                remote: crate::remote_settings::RemoteSettingsHandle::default(),
                target: crate::connection::ServerTargetHandle::new(None),
                discovery: None,
                video: None,
                desktop: Some(desktop.clone()),
                overlay_ex: None,
                pairing: None,
            }),
            open_at_start: false,
            battery: None,
        })
        .unwrap();

        let screen_pose = RigidPose {
            position: [0.0, 1.5, -1.5],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        let screen_size = [1.6, 0.9];
        let shape = DesktopShape::Quad {
            pose: screen_pose,
            size: screen_size,
        };
        let anchor = KeyboardAnchor::below_desktop(shape);
        let layout = keyboard::build_layout();
        let ctrl_c = layout
            .iter()
            .find(|k| {
                matches!(
                    k.kind,
                    keyboard::KeyKind::StickyModifier {
                        code: keyboard::KEY_LEFTCTRL,
                        ..
                    }
                )
            })
            .unwrap()
            .rect
            .center();
        let hide_c = keyboard::top_bar_buttons(keyboard::KeyboardMode::Pc)
            .into_iter()
            .find(|(_, a)| *a == keyboard::KeyboardTopAction::Hide)
            .unwrap()
            .0
            .center();

        let aim_ctrl = aim_at_point(
            anchor.kbd_pose,
            kbd_pixel_world(anchor.kbd_pose, anchor.kbd_size, ctrl_c.x, ctrl_c.y),
            0.5,
        );
        let aim_hide = aim_at_point(
            anchor.kbd_pose,
            kbd_pixel_world(anchor.kbd_pose, anchor.kbd_size, hide_c.x, hide_c.y),
            0.5,
        );
        let aim_bubble = aim_at_point(anchor.bubble_pose, anchor.bubble_pose.position, 0.5);

        let frame = |ms: u64, right_aim: RigidPose, trigger: f32| OverlayFrameInput {
            display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
            reference_space_generation: ReferenceSpaceGeneration::INITIAL,
            focused: true,
            head: Some(RigidPose {
                position: [0.0, 1.6, 0.0],
                orientation: [0.0, 0.0, 0.0, 1.0],
            }),
            aim: [None, Some(right_aim)],
            inputs: [
                Some(ControllerInputSnapshot::ZERO),
                Some(ControllerInputSnapshot {
                    trigger,
                    ..ControllerInputSnapshot::ZERO
                }),
            ],
            display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0]),
            desktop_shape: Some(shape),
            grip: [None; 2],
            goo_available: false,
            opacity_available: true,
            optical_hands: [None; 2],
            glass_blur_gpu_us: 0,
            glass_blur_source: false,
        };

        // Latch Ctrl, then click Hide -> Ctrl must be released immediately.
        step(&mut menu, &frame(10, aim_ctrl, 0.9));
        assert_eq!(
            desktop.take_key_event(),
            Some((keyboard::KEY_LEFTCTRL, true))
        );
        step(&mut menu, &frame(30, aim_ctrl, 0.0));
        step(&mut menu, &frame(50, aim_hide, 0.9));
        assert_eq!(
            desktop.take_key_event(),
            Some((keyboard::KEY_LEFTCTRL, false)),
            "Hide must release latched modifiers"
        );
        step(&mut menu, &frame(70, aim_hide, 0.0));

        // While it pours into the bubble (~150 ms in): the keyboard shrinks,
        // no key input is accepted, and no extra keyboard visual requests.
        let visual_after_hide = menu.last_keyboard_visual.clone();
        let full_size = KeyboardAnchor::below_desktop(shape).kbd_size;
        let fading = step(&mut menu, &frame(200, aim_ctrl, 0.9));
        let kbd_quad = fading.quads.iter().find(|q| q.layer == KEYBOARD).unwrap();
        assert!(kbd_quad.size[1] < full_size[1] * 0.95, "{kbd_quad:?}");
        assert!(kbd_quad.opacity > 0.0);
        assert!(
            desktop.take_key_event().is_none(),
            "no key events during fade"
        );
        assert_eq!(menu.last_keyboard_visual, visual_after_hide);

        // The bubble forms under the last of the keyboard, then stays alone.
        let mut ms = 240;
        let mut overlapped = false;
        let hidden = loop {
            let out = step(&mut menu, &frame(ms, aim_bubble, 0.0));
            let bubble = out.quads.iter().any(|q| q.layer == KEYBOARD_BUBBLE);
            let keyboard = out.quads.iter().any(|q| q.layer == KEYBOARD);
            overlapped |= bubble && keyboard;
            if menu.keyboard_presence.is_hidden() {
                break out;
            }
            ms += 20;
            assert!(ms < 700, "bubble never appeared");
        };
        assert!(overlapped, "the keyboard pours into a bubble already there");
        assert!(!hidden.quads.iter().any(|q| q.layer == KEYBOARD));
        assert!(hidden.quads.iter().any(|q| q.layer == KEYBOARD_BUBBLE));

        // Tap bubble -> haptic + fade back in -> KEYBOARD opaque again.
        let tap = step(&mut menu, &frame(ms + 20, aim_bubble, 0.9));
        assert!(!tap.haptics.is_empty(), "tapping bubble gives haptic pulse");
        let rising = step(&mut menu, &frame(ms + 80, aim_bubble, 0.0));
        let kbd_in = rising.quads.iter().find(|q| q.layer == KEYBOARD).unwrap();
        assert!(kbd_in.opacity > 0.0 && kbd_in.opacity < 1.0);
        assert!(
            kbd_in.size[1] < full_size[1],
            "still materializing: {kbd_in:?}"
        );

        let mut t = ms + 120;
        let restored = loop {
            let out = step(&mut menu, &frame(t, aim_bubble, 0.0));
            if let Some(q) = out.quads.iter().find(|q| q.layer == KEYBOARD) {
                if (q.opacity - 1.0).abs() < 1e-4 && (q.size[1] - full_size[1]).abs() < 1e-4 {
                    break out;
                }
            }
            t += 40;
            assert!(t < ms + 700, "keyboard never finished restoring");
        };
        assert!(!restored.quads.iter().any(|q| q.layer == KEYBOARD_BUBBLE));
    }

    #[test]
    fn vrchat_bubble_blocks_input_follows_screen_and_grabs_screen() {
        let desktop = DesktopHandle::default();
        desktop.begin_session(true);
        desktop.set_pointer_available(true);
        desktop.set_overlay_available(true);
        desktop.set_keyboard_available(true);

        let mut menu = MenuOverlay::new(MenuSetup {
            settings: QuestSettings::default(),
            settings_dir: None,
            links: Some(MenuLinks {
                connection: crate::connection::ConnectionStatusHandle::new(None),
                remote: crate::remote_settings::RemoteSettingsHandle::default(),
                target: crate::connection::ServerTargetHandle::new(None),
                discovery: None,
                video: None,
                desktop: Some(desktop.clone()),
                overlay_ex: None,
                pairing: None,
            }),
            open_at_start: false,
            battery: None,
        })
        .unwrap();

        let aim_away = RigidPose {
            position: [0.1, 1.5, -0.3],
            orientation: geometry::yaw_rotation(core::f32::consts::FRAC_PI_2),
        };
        let make_frame =
            |ms: u64, left_btn: u16, right_aim: RigidPose, right_grip: f32| OverlayFrameInput {
                display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
                reference_space_generation: ReferenceSpaceGeneration::INITIAL,
                focused: true,
                head: Some(RigidPose {
                    position: [0.0, 1.6, 0.0],
                    orientation: [0.0, 0.0, 0.0, 1.0],
                }),
                aim: [Some(aim_away), Some(right_aim)],
                inputs: [
                    Some(ControllerInputSnapshot {
                        buttons_pressed: left_btn,
                        buttons_touched: left_btn,
                        ..ControllerInputSnapshot::ZERO
                    }),
                    Some(ControllerInputSnapshot {
                        grip: right_grip,
                        ..ControllerInputSnapshot::ZERO
                    }),
                ],
                display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0]),
                desktop_shape: None,
                grip: [None; 2],
                goo_available: false,
                opacity_available: true,
                optical_hands: [None; 2],
                glass_blur_gpu_us: 0,
                glass_blur_source: false,
            };

        // Open VR desktop with a Menu tap, then collapse keyboard to bubble.
        step(&mut menu, &make_frame(0, MENU, aim_away, 0.0));
        step(&mut menu, &make_frame(60, 0, aim_away, 0.0));
        assert!(menu.vr_desktop_open);

        menu.begin_hide_keyboard();
        let mut ms = 360;
        for _ in 0..14 {
            step(&mut menu, &make_frame(ms, 0, aim_away, 0.0));
            ms += 40;
        }
        assert!(menu.keyboard_presence.is_hidden());

        // Aim at bubble inside VRChat -> blocks right hand input and renders bubble + beam + cursor.
        let anchor = KeyboardAnchor::below_quad(menu.vr_desktop_pose, menu.vr_desktop_size);
        let aim_bubble = aim_at_point(anchor.bubble_pose, anchor.bubble_pose.position, 0.5);
        let hovered = step(&mut menu, &make_frame(ms, 0, aim_bubble, 0.0));
        assert_eq!(layers(&hovered), [KEYBOARD_BUBBLE, TOOLBAR, BEAM, CURSOR]);
        assert_eq!(
            hovered.forwarded_inputs[RIGHT],
            Some(ControllerInputSnapshot::ZERO),
            "aiming at bubble in VRChat must block VRChat input"
        );

        // Grip over bubble grabs and moves screen + bubble together.
        let screen_before = menu.vr_desktop_pose.position;
        let bubble_before = hovered
            .quads
            .iter()
            .find(|q| q.layer == KEYBOARD_BUBBLE)
            .unwrap()
            .pose
            .position;
        ms += 20;
        let grab_start = step(&mut menu, &make_frame(ms, 0, aim_bubble, 0.85));
        assert!(menu.vr_desktop_grab.is_some());
        assert_eq!(layers(&grab_start), [KEYBOARD_BUBBLE, TOOLBAR, BEAM]);
        let moved_aim = RigidPose {
            position: [
                aim_bubble.position[0] + 0.5,
                aim_bubble.position[1],
                aim_bubble.position[2],
            ],
            orientation: aim_bubble.orientation,
        };
        ms += 20;
        let grabbing = step(&mut menu, &make_frame(ms, 0, moved_aim, 0.85));
        assert!(menu.vr_desktop_pose.position[0] > screen_before[0] + 0.25);
        let bubble_after = grabbing
            .quads
            .iter()
            .find(|q| q.layer == KEYBOARD_BUBBLE)
            .unwrap()
            .pose
            .position;
        assert!(
            bubble_after[0] > bubble_before[0] + 0.25,
            "bubble must follow grabbed screen"
        );
    }

    #[test]
    fn two_hands_type_without_losing_first_press_emit_two_lasers_and_preserve_mouse() {
        let desktop = DesktopHandle::default();
        desktop.begin_session(true);
        desktop.set_pointer_available(true);
        desktop.set_keyboard_available(true);
        desktop.set_showing(Some(1));

        let mut menu = MenuOverlay::new(MenuSetup {
            settings: QuestSettings::default(),
            settings_dir: None,
            links: Some(MenuLinks {
                connection: crate::connection::ConnectionStatusHandle::new(None),
                remote: crate::remote_settings::RemoteSettingsHandle::default(),
                target: crate::connection::ServerTargetHandle::new(None),
                discovery: None,
                video: None,
                desktop: Some(desktop.clone()),
                overlay_ex: None,
                pairing: None,
            }),
            open_at_start: false,
            battery: None,
        })
        .unwrap();

        let screen_pose = RigidPose {
            position: [0.0, 1.5, -1.5],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        let screen_size = [1.6, 0.9];
        let shape = DesktopShape::Quad {
            pose: screen_pose,
            size: screen_size,
        };
        let anchor = KeyboardAnchor::below_desktop(shape);
        let layout = keyboard::build_layout();
        let h_c = layout
            .iter()
            .find(|k| matches!(k.kind, keyboard::KeyKind::Normal(keyboard::KEY_H)))
            .unwrap()
            .rect
            .center();
        let i_c = layout
            .iter()
            .find(|k| matches!(k.kind, keyboard::KeyKind::Normal(keyboard::KEY_I)))
            .unwrap()
            .rect
            .center();

        let aim_h = aim_at_point(
            anchor.kbd_pose,
            kbd_pixel_world(anchor.kbd_pose, anchor.kbd_size, h_c.x, h_c.y),
            0.5,
        );
        let aim_i = aim_at_point(
            anchor.kbd_pose,
            kbd_pixel_world(anchor.kbd_pose, anchor.kbd_size, i_c.x, i_c.y),
            0.5,
        );
        let aim_screen = aim_at_point(screen_pose, screen_pose.position, 0.5);

        let frame = |ms: u64,
                     left_aim: RigidPose,
                     left_trig: f32,
                     right_aim: RigidPose,
                     right_trig: f32| OverlayFrameInput {
            display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
            reference_space_generation: ReferenceSpaceGeneration::INITIAL,
            focused: true,
            head: Some(RigidPose {
                position: [0.0, 1.6, 0.0],
                orientation: [0.0, 0.0, 0.0, 1.0],
            }),
            aim: [Some(left_aim), Some(right_aim)],
            inputs: [
                Some(ControllerInputSnapshot {
                    trigger: left_trig,
                    ..ControllerInputSnapshot::ZERO
                }),
                Some(ControllerInputSnapshot {
                    trigger: right_trig,
                    ..ControllerInputSnapshot::ZERO
                }),
            ],
            display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0]),
            desktop_shape: Some(shape),
            grip: [None; 2],
            goo_available: false,
            opacity_available: true,
            optical_hands: [None; 2],
            glass_blur_gpu_us: 0,
            glass_blur_source: false,
        };

        // 1. Both hands on keyboard -> [KEYBOARD, BEAM, BEAM_2, CURSOR, CURSOR_2].
        let both_hover = step(&mut menu, &frame(10, aim_i, 0.0, aim_h, 0.0));
        assert_eq!(
            layers(&both_hover),
            [KEYBOARD, BEAM, BEAM_2, CURSOR, CURSOR_2]
        );

        // 2. Regression test: right presses H, releases; left presses I immediately ->
        //    H↓ H↑ I↓ I↑ without losing I, and right stays hovered.
        step(&mut menu, &frame(20, aim_i, 0.0, aim_h, 0.9));
        step(&mut menu, &frame(30, aim_i, 0.0, aim_h, 0.0));
        step(&mut menu, &frame(40, aim_i, 0.9, aim_h, 0.0));
        step(&mut menu, &frame(50, aim_i, 0.0, aim_h, 0.0));

        let mut keys = Vec::new();
        while let Some(ev) = desktop.take_key_event() {
            keys.push(ev);
        }
        assert_eq!(
            keys,
            vec![
                (keyboard::KEY_H, true),
                (keyboard::KEY_H, false),
                (keyboard::KEY_I, true),
                (keyboard::KEY_I, false),
            ]
        );
        assert!(
            menu.keyboard.visual_state().hovered[RIGHT].is_some(),
            "right hand keeps hover while left types"
        );

        // 3. Mouse rule: right on keyboard, left on screen -> left owns mouse,
        //    pulling right trigger on keyboard must NOT steal mouse from left.
        step(&mut menu, &frame(60, aim_screen, 0.0, aim_h, 0.0));
        assert_eq!(menu.pointer.hand(), LEFT);
        step(&mut menu, &frame(70, aim_screen, 0.9, aim_h, 0.0));
        assert!(menu.desktop_left, "left clicks/drags mouse on screen");
        step(&mut menu, &frame(80, aim_screen, 0.9, aim_h, 0.9));
        assert_eq!(
            menu.pointer.hand(),
            LEFT,
            "right typing on keyboard must not steal mouse from left"
        );
        assert!(menu.desktop_left, "left mouse drag stays alive");
        assert_eq!(desktop.take_key_event(), Some((keyboard::KEY_H, true)));
    }

    #[test]
    fn vrchat_two_hands_block_each_hand_independently() {
        let desktop = DesktopHandle::default();
        desktop.begin_session(true);
        desktop.set_pointer_available(true);
        desktop.set_overlay_available(true);
        desktop.set_keyboard_available(true);

        let mut menu = MenuOverlay::new(MenuSetup {
            settings: QuestSettings::default(),
            settings_dir: None,
            links: Some(MenuLinks {
                connection: crate::connection::ConnectionStatusHandle::new(None),
                remote: crate::remote_settings::RemoteSettingsHandle::default(),
                target: crate::connection::ServerTargetHandle::new(None),
                discovery: None,
                video: None,
                desktop: Some(desktop.clone()),
                overlay_ex: None,
                pairing: None,
            }),
            open_at_start: false,
            battery: None,
        })
        .unwrap();

        let aim_away = RigidPose {
            position: [0.1, 1.5, -0.3],
            orientation: geometry::yaw_rotation(core::f32::consts::FRAC_PI_2),
        };
        let make_frame = |ms: u64,
                          left_btn: u16,
                          left_aim: RigidPose,
                          right_aim: RigidPose,
                          left_trig: f32,
                          right_trig: f32| OverlayFrameInput {
            display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
            reference_space_generation: ReferenceSpaceGeneration::INITIAL,
            focused: true,
            head: Some(RigidPose {
                position: [0.0, 1.6, 0.0],
                orientation: [0.0, 0.0, 0.0, 1.0],
            }),
            aim: [Some(left_aim), Some(right_aim)],
            inputs: [
                Some(ControllerInputSnapshot {
                    buttons_pressed: left_btn,
                    buttons_touched: left_btn,
                    trigger: left_trig,
                    ..ControllerInputSnapshot::ZERO
                }),
                Some(ControllerInputSnapshot {
                    trigger: right_trig,
                    ..ControllerInputSnapshot::ZERO
                }),
            ],
            display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0]),
            desktop_shape: None,
            grip: [None; 2],
            goo_available: false,
            opacity_available: true,
            optical_hands: [None; 2],
            glass_blur_gpu_us: 0,
            glass_blur_source: false,
        };

        // Open VR desktop.
        step(
            &mut menu,
            &make_frame(0, MENU, aim_away, aim_away, 0.0, 0.0),
        );
        step(&mut menu, &make_frame(60, 0, aim_away, aim_away, 0.0, 0.0));
        assert!(menu.vr_desktop_open);

        let anchor = KeyboardAnchor::below_quad(menu.vr_desktop_pose, menu.vr_desktop_size);
        let aim_kbd = aim_at_point(anchor.kbd_pose, anchor.kbd_pose.position, 0.5);

        // Both hands on keyboard -> both blocked, both beams/cursors shown.
        let both = step(&mut menu, &make_frame(360, 0, aim_kbd, aim_kbd, 0.0, 0.0));
        assert_eq!(
            layers(&both),
            [KEYBOARD, TOOLBAR, BEAM, BEAM_2, CURSOR, CURSOR_2]
        );
        assert_eq!(
            both.forwarded_inputs[LEFT],
            Some(ControllerInputSnapshot::ZERO)
        );
        assert_eq!(
            both.forwarded_inputs[RIGHT],
            Some(ControllerInputSnapshot::ZERO)
        );

        // Left on keyboard, right away -> only left blocked; right trigger passes through.
        let one = step(&mut menu, &make_frame(400, 0, aim_kbd, aim_away, 0.0, 0.8));
        assert_eq!(
            one.forwarded_inputs[LEFT],
            Some(ControllerInputSnapshot::ZERO)
        );
        assert_eq!(one.forwarded_inputs[RIGHT].unwrap().trigger, 0.8);
    }

    #[test]
    fn a_trembling_hand_sends_a_steadier_desktop_cursor() {
        let desktop = DesktopHandle::default();
        desktop.begin_session(true);
        desktop.set_pointer_available(true);
        desktop.set_showing(Some(1));
        let mut menu = MenuOverlay::new(MenuSetup {
            settings: QuestSettings::default(),
            settings_dir: None,
            links: Some(MenuLinks {
                connection: crate::connection::ConnectionStatusHandle::new(None),
                remote: crate::remote_settings::RemoteSettingsHandle::default(),
                target: crate::connection::ServerTargetHandle::new(None),
                discovery: None,
                video: None,
                desktop: Some(desktop.clone()),
                overlay_ex: None,
                pairing: None,
            }),
            open_at_start: false,
            battery: None,
        })
        .unwrap();
        let shape = DesktopShape::Quad {
            pose: RigidPose {
                position: [0.0, 1.5, -1.5],
                orientation: [0.0, 0.0, 0.0, 1.0],
            },
            size: [1.6, 0.9],
        };
        // Where a yaw of `deg` lands on the screen (u), without smoothing.
        let raw_u = |deg: f32| 0.5 + 1.5 * deg.to_radians().tan() / 1.6;
        let tau = core::f32::consts::TAU;
        let (mut raw_dev, mut sent_dev) = (Vec::new(), Vec::new());
        let mut sent_u = raw_u(5.0);
        for k in 0..288_u64 {
            let t = k as f32 / 72.0;
            let deg = 5.0
                + 0.12 * (tau * 6.3 * t).sin()
                + 0.09 * (tau * 9.1 * t + 1.0).sin()
                + 0.07 * (tau * 11.7 * t + 2.0).sin();
            let frame = OverlayFrameInput {
                display_time: TimestampNs::new(ClockDomain::Headset, k * 1_000_000_000 / 72),
                reference_space_generation: ReferenceSpaceGeneration::INITIAL,
                focused: true,
                head: Some(RigidPose {
                    position: [0.0, 1.6, 0.0],
                    orientation: [0.0, 0.0, 0.0, 1.0],
                }),
                aim: [
                    None,
                    Some(RigidPose {
                        position: [0.0, 1.5, 0.0],
                        orientation: geometry::yaw_rotation(-deg.to_radians()),
                    }),
                ],
                inputs: [Some(ControllerInputSnapshot::ZERO); 2],
                display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0]),
                desktop_shape: Some(shape),
                grip: [None; 2],
                goo_available: false,
                opacity_available: true,
                optical_hands: [None; 2],
                glass_blur_gpu_us: 0,
                glass_blur_source: false,
            };
            step(&mut menu, &frame);
            if let Some((_, u, _)) = desktop.take_pointer_motion() {
                sent_u = u;
            }
            if t > 1.0 {
                raw_dev.push(raw_u(deg) - raw_u(5.0));
                sent_dev.push(sent_u - raw_u(5.0));
            }
        }
        let rms = |v: &[f32]| (v.iter().map(|x| x * x).sum::<f32>() / v.len() as f32).sqrt();
        let ratio = rms(&sent_dev) / rms(&raw_dev);
        assert!(
            ratio <= 0.5,
            "cursor kept {:.0} % of the tremor",
            ratio * 100.0
        );
    }

    #[test]
    fn vr_desktop_shape_only_curves_when_native_layer_is_showing() {
        let desktop = DesktopHandle::default();
        desktop.begin_session(true);
        desktop.set_overlay_available(true);
        desktop.layer().begin_session(true);
        let mut menu = MenuOverlay::new(MenuSetup {
            settings: QuestSettings::default(),
            settings_dir: None,
            links: Some(MenuLinks {
                connection: crate::connection::ConnectionStatusHandle::new(None),
                remote: crate::remote_settings::RemoteSettingsHandle::default(),
                target: crate::connection::ServerTargetHandle::new(None),
                discovery: None,
                video: None,
                desktop: Some(desktop.clone()),
                overlay_ex: None,
                pairing: None,
            }),
            open_at_start: false,
            battery: None,
        })
        .unwrap();
        menu.vr_desktop_curved = true;
        assert!(matches!(menu.vr_desktop_shape(), DesktopShape::Quad { .. }));

        desktop
            .layer()
            .set_stream(Some(crate::desktop_layer::LayerStream {
                stream_id: 7,
                config_revision: 1,
                codec: snail_codec::VideoCodec::Hevc,
                width: 1920,
                height: 1080,
            }));
        desktop.layer().set_open(true);
        desktop.layer().rendered(1);
        assert!(matches!(
            menu.vr_desktop_shape(),
            DesktopShape::Cylinder { .. }
        ));
    }

    #[test]
    fn free_rotate_grab_tilts_rolls_preserves_and_recenter_resets() {
        let desktop = DesktopHandle::default();
        desktop.begin_session(true);
        desktop.set_pointer_available(true);
        desktop.set_overlay_available(true);
        let mut menu = MenuOverlay::new(MenuSetup {
            settings: QuestSettings::default(),
            settings_dir: None,
            links: Some(MenuLinks {
                connection: crate::connection::ConnectionStatusHandle::new(None),
                remote: crate::remote_settings::RemoteSettingsHandle::default(),
                target: crate::connection::ServerTargetHandle::new(None),
                discovery: None,
                video: None,
                desktop: Some(desktop),
                overlay_ex: None,
                pairing: None,
            }),
            open_at_start: false,
            battery: None,
        })
        .unwrap();

        let head_pose = RigidPose {
            position: [0.0, 1.6, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        let make_frame =
            |ms: u64, left_btn: u16, right_aim: RigidPose, right_grip: f32, stick_x: f32| {
                OverlayFrameInput {
                    display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
                    reference_space_generation: ReferenceSpaceGeneration::INITIAL,
                    focused: true,
                    head: Some(head_pose),
                    aim: [
                        Some(RigidPose {
                            position: [0.2, 1.5, -0.3],
                            orientation: geometry::yaw_rotation(-core::f32::consts::FRAC_PI_2),
                        }),
                        Some(right_aim),
                    ],
                    inputs: [
                        Some(ControllerInputSnapshot {
                            buttons_pressed: left_btn,
                            buttons_touched: left_btn,
                            ..ControllerInputSnapshot::ZERO
                        }),
                        Some(ControllerInputSnapshot {
                            grip: right_grip,
                            thumbstick: [stick_x, 0.0],
                            ..ControllerInputSnapshot::ZERO
                        }),
                    ],
                    display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0]),
                    desktop_shape: None,
                    grip: [None; 2],
                    goo_available: false,
                    opacity_available: true,
                    optical_hands: [None; 2],
                    glass_blur_gpu_us: 0,
                    glass_blur_source: false,
                }
            };

        let mut output = OverlayFrameOutput::default();
        // Open VR desktop overlay and enable 3D free-rotation mode.
        let away_aim = RigidPose {
            position: [0.0, 1.5, 0.0],
            orientation: geometry::yaw_rotation(core::f32::consts::FRAC_PI_2),
        };
        step(&mut menu, &make_frame(0, MENU, away_aim, 0.0, 0.0));
        step(&mut menu, &make_frame(50, 0, away_aim, 0.0, 0.0));
        assert!(menu.vr_desktop_open);

        menu.apply_toolbar_action(
            desktop_toolbar::ToolbarAction::ToggleRotate,
            RIGHT,
            &make_frame(60, 0, away_aim, 0.0, 0.0),
            0.06,
            &mut output,
        );
        assert!(menu.vr_desktop_free_orient);

        let screen_aim = aim_at_point(menu.vr_desktop_pose, menu.vr_desktop_pose.position, 0.6);
        step(&mut menu, &make_frame(80, 0, screen_aim, 0.9, 0.0));
        assert!(menu.vr_desktop_grab.is_some());

        // Rotate controller pitch +35° and push thumbstick right to roll.
        let pitched_aim = RigidPose {
            position: screen_aim.position,
            orientation: geometry::mul_quat(
                screen_aim.orientation,
                geometry::pitch_rotation(35.0_f32.to_radians()),
            ),
        };
        step(&mut menu, &make_frame(200, 0, pitched_aim, 0.9, 1.0));
        // Release grip and toggle Rotate off: pose stays pitched/rolled.
        step(&mut menu, &make_frame(240, 0, pitched_aim, 0.0, 0.0));
        let oriented_pose = menu.vr_desktop_pose;
        let forward = geometry::rotate(oriented_pose.orientation, [0.0, 0.0, 1.0]);
        let right_vec = geometry::rotate(oriented_pose.orientation, [1.0, 0.0, 0.0]);
        assert!(
            forward[1].abs() > 0.25,
            "screen pitch must persist: {forward:?}"
        );
        assert!(
            right_vec[1].abs() > 0.05,
            "screen Z-roll must persist: {right_vec:?}"
        );

        menu.apply_toolbar_action(
            desktop_toolbar::ToolbarAction::ToggleRotate,
            RIGHT,
            &make_frame(260, 0, pitched_aim, 0.0, 0.0),
            0.26,
            &mut output,
        );
        assert!(!menu.vr_desktop_free_orient);
        assert_eq!(menu.vr_desktop_pose.orientation, oriented_pose.orientation);

        // Recenter resets free-rotation and restores upright screen orientation.
        menu.recenter_vr_desktop(&make_frame(280, 0, pitched_aim, 0.0, 0.0));
        assert!(!menu.vr_desktop_free_orient);
        let reset_right = geometry::rotate(menu.vr_desktop_pose.orientation, [1.0, 0.0, 0.0]);
        assert!(
            reset_right[1].abs() < 1e-3,
            "Recenter must level the screen: {reset_right:?}"
        );
    }

    #[test]
    fn centered_keyboard_bubble_morphs_on_hover_and_restores_keyboard_on_tap() {
        let desktop = DesktopHandle::default();
        desktop.begin_session(true);
        desktop.set_pointer_available(true);
        desktop.set_overlay_available(true);
        desktop.set_keyboard_available(true);

        let mut menu = MenuOverlay::new(MenuSetup {
            settings: QuestSettings::default(),
            settings_dir: None,
            links: Some(MenuLinks {
                connection: crate::connection::ConnectionStatusHandle::new(None),
                remote: crate::remote_settings::RemoteSettingsHandle::default(),
                target: crate::connection::ServerTargetHandle::new(None),
                discovery: None,
                video: None,
                desktop: Some(desktop),
                overlay_ex: None,
                pairing: None,
            }),
            open_at_start: false,
            battery: None,
        })
        .unwrap();

        let make_frame = |ms: u64, right_aim: RigidPose, right_trigger: f32| OverlayFrameInput {
            display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
            reference_space_generation: ReferenceSpaceGeneration::INITIAL,
            focused: true,
            head: Some(RigidPose {
                position: [0.0, 1.6, 0.0],
                orientation: [0.0, 0.0, 0.0, 1.0],
            }),
            aim: [None, Some(right_aim)],
            inputs: [
                None,
                Some(ControllerInputSnapshot {
                    trigger: right_trigger,
                    ..ControllerInputSnapshot::ZERO
                }),
            ],
            display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0]),
            desktop_shape: None,
            grip: [None; 2],
            goo_available: false,
            opacity_available: true,
            optical_hands: [None; 2],
            glass_blur_gpu_us: 0,
            glass_blur_source: false,
        };

        let away = RigidPose {
            position: [0.1, 1.5, -0.3],
            orientation: geometry::yaw_rotation(core::f32::consts::FRAC_PI_2),
        };
        menu.open_vr_desktop(
            &make_frame(0, away, 0.0),
            &mut OverlayFrameOutput::default(),
        );
        menu.begin_hide_keyboard();

        let mut ms = 20_u64;
        for _ in 0..16 {
            step(&mut menu, &make_frame(ms, away, 0.0));
            ms += 40;
        }
        assert!(menu.keyboard_presence.is_hidden());
        assert_eq!(
            menu.last_keyboard_bubble_visual
                .map(|v| (v.hovered, v.morph_step)),
            Some((false, 0))
        );

        let anchor = KeyboardAnchor::below_quad(menu.vr_desktop_pose, menu.vr_desktop_size);
        let centered_bubble_world = anchor.bubble_pose.position;
        assert!(
            (centered_bubble_world[0] - menu.vr_desktop_pose.position[0]).abs() < 1e-4,
            "keyboard bubble must be horizontally centered beneath the desktop"
        );
        let aim_bubble = aim_at_point(anchor.bubble_pose, centered_bubble_world, 0.5);

        // Hover smoothly morphs the Rocío orb -> pill (`morph_step` reaches `KEYBOARD_BUBBLE_MORPH_STEPS`).
        let mut morphed = false;
        let mut last_out = OverlayFrameOutput::default();
        for _ in 0..20 {
            last_out = step(&mut menu, &make_frame(ms, aim_bubble, 0.0));
            if let Some(vis) = menu.last_keyboard_bubble_visual {
                if vis.hovered && vis.morph_step == keyboard::KEYBOARD_BUBBLE_MORPH_STEPS {
                    morphed = true;
                    break;
                }
            }
            ms += 35;
        }
        assert!(
            morphed,
            "bubble hover must settle at full pill morph: {:?}",
            menu.last_keyboard_bubble_visual
        );
        let bq = last_out
            .quads
            .iter()
            .find(|q| q.layer == KEYBOARD_BUBBLE)
            .expect("bubble quad emitted");
        assert!(
            bq.size[0] > bq.size[1] * 2.0,
            "pill quad covers 448x160 sprite"
        );

        // Trigger tap toggles the virtual keyboard back open.
        step(&mut menu, &make_frame(ms + 20, aim_bubble, 0.9));
        step(&mut menu, &make_frame(ms + 40, aim_bubble, 0.0));
        assert!(menu.keyboard_presence.is_showing_or_shown());
    }

    #[test]
    fn retractable_toolbar_glides_on_top_zone_and_drawers_remain_hover_only() {
        let desktop = DesktopHandle::default();
        desktop.begin_session(true);
        desktop.set_pointer_available(true);
        desktop.set_overlay_available(true);

        let mut menu = MenuOverlay::new(MenuSetup {
            settings: QuestSettings::default(),
            settings_dir: None,
            links: Some(MenuLinks {
                connection: crate::connection::ConnectionStatusHandle::new(None),
                remote: crate::remote_settings::RemoteSettingsHandle::default(),
                target: crate::connection::ServerTargetHandle::new(None),
                discovery: None,
                video: None,
                desktop: Some(desktop),
                overlay_ex: None,
                pairing: None,
            }),
            open_at_start: false,
            battery: None,
        })
        .unwrap();

        let make_frame = |ms: u64, right_aim: RigidPose, right_trigger: f32| OverlayFrameInput {
            display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
            reference_space_generation: ReferenceSpaceGeneration::INITIAL,
            focused: true,
            head: Some(RigidPose {
                position: [0.0, 1.6, 0.0],
                orientation: [0.0, 0.0, 0.0, 1.0],
            }),
            aim: [None, Some(right_aim)],
            inputs: [
                None,
                Some(ControllerInputSnapshot {
                    trigger: right_trigger,
                    ..ControllerInputSnapshot::ZERO
                }),
            ],
            display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0]),
            desktop_shape: None,
            grip: [None; 2],
            goo_available: false,
            opacity_available: true,
            optical_hands: [None; 2],
            glass_blur_gpu_us: 0,
            glass_blur_source: false,
        };
        let away = RigidPose {
            position: [0.1, 1.5, -0.3],
            orientation: geometry::yaw_rotation(core::f32::consts::FRAC_PI_2),
        };
        menu.open_vr_desktop(
            &make_frame(0, away, 0.0),
            &mut OverlayFrameOutput::default(),
        );
        assert_eq!(menu.toolbar_frame.reveal_step, 16);

        // After idle grace + close ramp (~3.0 s), toolbar retracts to resting 5 px hairline.
        let mut ms = 100_u64;
        for _ in 0..30 {
            step(&mut menu, &make_frame(ms, away, 0.0));
            ms += 100;
        }
        assert_eq!(menu.toolbar_frame.reveal_step, 0);
        assert!(!menu.toolbar_frame.accepts_input);

        // Aiming at the top-bezel reveal zone glides the toolbar open again.
        let (reveal_pose, _) = menu.vr_desktop_toolbar_reveal_quad();
        let aim_reveal = aim_at_point(reveal_pose, reveal_pose.position, 0.6);
        for _ in 0..8 {
            step(&mut menu, &make_frame(ms, aim_reveal, 0.0));
            ms += 40;
        }
        assert_eq!(menu.toolbar_frame.reveal_step, 16);
        assert!(menu.toolbar_frame.accepts_input);

        // Hover Anclaje valve pixel inside the toolbar rail: Anchor drawer opens strictly on hover.
        let (tb_pose, tb_size) = menu.vr_desktop_toolbar_quad();
        let state = menu.toolbar_state();
        let mut anchor_px = None;
        for x in (150..850).step_by(16) {
            if matches!(
                desktop_toolbar::hit_test(&state, x as f32, 164.0),
                Some(desktop_toolbar::ToolbarHover::AnchorValve)
            ) {
                anchor_px = Some(x as f32);
                break;
            }
        }
        let anchor_px = anchor_px.expect("Anclaje valve present in rail");
        let local_x = (anchor_px / desktop_toolbar::TOOLBAR_WIDTH as f32 - 0.5) * tb_size[0];
        let local_y = (0.5 - 164.0 / desktop_toolbar::TOOLBAR_HEIGHT as f32) * tb_size[1];
        let valve_world = geometry::add(
            tb_pose.position,
            geometry::rotate(tb_pose.orientation, [local_x, local_y, 0.0]),
        );
        let aim_valve = aim_at_point(tb_pose, valve_world, 0.6);

        for _ in 0..8 {
            step(&mut menu, &make_frame(ms, aim_valve, 0.0));
            ms += 40;
        }
        assert_eq!(menu.toolbar_frame.anchor_step, 12);
        // Even if clicked, moving the laser away closes the drawer after leave grace (never pinned!).
        step(&mut menu, &make_frame(ms, aim_valve, 0.9));
        ms += 20;
        step(&mut menu, &make_frame(ms, aim_valve, 0.0));
        for _ in 0..16 {
            step(&mut menu, &make_frame(ms, away, 0.0));
            ms += 40;
        }
        assert_eq!(
            menu.toolbar_frame.anchor_step, 0,
            "Anclaje drawer must never stay pinned after hover leaves"
        );

        // Even with Rotate active, looking away allows the toolbar to auto-retract.
        menu.vr_desktop_free_orient = true;
        for _ in 0..30 {
            step(&mut menu, &make_frame(ms, away, 0.0));
            ms += 100;
        }
        assert_eq!(
            menu.toolbar_frame.reveal_step, 0,
            "toolbar must still auto-hide when Rotate is toggled on"
        );
    }

    #[test]
    fn watch_b_expands_to_menu_b_and_drags_brightness_slider() {
        let mut menu = overlay(3.0);
        let position = [0.05, 1.32, -0.25];
        let eye = [0.0, 1.6, 0.0];
        let to_eye = geometry::normalize(geometry::sub(eye, position)).unwrap();
        let x = to_eye;
        let z = [1.0, 0.0, 0.0];
        let y = geometry::normalize(geometry::cross(z, x)).unwrap();
        let wrist_aim = RigidPose {
            position,
            orientation: geometry::from_axes(x, y, z),
        };
        let placed = menu
            .watch
            .place(
                wrist_aim,
                RigidPose {
                    position: eye,
                    orientation: [0.0, 0.0, 0.0, 1.0],
                },
            )
            .unwrap();
        let back = geometry::normalize(geometry::sub(eye, placed.plane.position)).unwrap();
        let side = geometry::normalize(geometry::cross([0.0, 1.0, 0.0], back)).unwrap();
        let head = RigidPose {
            position: eye,
            orientation: geometry::from_axes(side, geometry::cross(back, side), back),
        };
        let normal = geometry::rotate(placed.layer_pose.orientation, [0.0, 0.0, 1.0]);
        let aim_layer_px = |px: f32, py: f32| {
            let right = (px / watch::WATCH_SIZE_PX.0 as f32 - 0.5) * watch::WATCH_SIZE_M[0];
            let down = (py / watch::WATCH_SIZE_PX.1 as f32 - 0.5) * watch::WATCH_SIZE_M[1];
            let pt = offset_pose(placed.layer_pose, right, down).position;
            RigidPose {
                position: geometry::add(pt, geometry::scale(normal, 0.3)),
                orientation: placed.layer_pose.orientation,
            }
        };
        let make_frame = |ms: u64, aim: Option<RigidPose>, trigger: f32| {
            let mut f = input(ms, 0, 0.0);
            f.goo_available = true;
            f.head = Some(head);
            f.aim[RIGHT] = Some(wrist_aim);
            f.aim[LEFT] = aim;
            f.inputs[LEFT] = Some(ControllerInputSnapshot {
                trigger,
                ..ControllerInputSnapshot::ZERO
            });
            f
        };

        // Wait for Watch B atlas + gaze show.
        let mut ms = 300_u64;
        let started = std::time::Instant::now();
        loop {
            let out = step(&mut menu, &make_frame(ms, None, 0.0));
            if !out.foreground_goo.is_empty() || started.elapsed().as_secs() > 5 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
            ms += 10;
        }
        ms += 1_000;

        // Tap Watch B capsule left status zone to morph smoothly into Menú B.
        let aim_capsule = aim_layer_px(
            watch::COLLAPSED_SHELL.x + 80.0,
            watch::COLLAPSED_SHELL.center().y,
        );
        step(&mut menu, &make_frame(ms, Some(aim_capsule), 0.0));
        step(&mut menu, &make_frame(ms + 20, Some(aim_capsule), 0.9));
        step(&mut menu, &make_frame(ms + 40, Some(aim_capsule), 0.0));
        assert!(menu.watch.is_expanded());
        ms += 60;
        for _ in 0..20 {
            step(&mut menu, &make_frame(ms, Some(aim_capsule), 0.0));
            ms += 40;
        }
        assert!(menu.watch.morph_progress(ms as f64 / 1000.0) > 0.95);

        // Drag Brightness slider inside Menú B to set 45%.
        let (target_x, slider_y) = if vision_watch::ENABLED {
            let br = vision_watch::brightness_rect(false);
            (
                watch::DASHBOARD_ORIGIN_PX.x + br.center().x,
                watch::DASHBOARD_ORIGIN_PX.y + br.bottom() - br.h * (25.0 / 80.0),
            )
        } else {
            (
                watch::DASHBOARD_ORIGIN_PX.x
                    + watch_face::BRIGHTNESS_SLIDER_RECT.x
                    + watch_face::BRIGHTNESS_SLIDER_RECT.w * (25.0 / 80.0),
                watch::DASHBOARD_ORIGIN_PX.y + watch_face::BRIGHTNESS_SLIDER_RECT.center().y,
            )
        };
        let aim_slider = aim_layer_px(target_x, slider_y);
        step(&mut menu, &make_frame(ms, Some(aim_slider), 0.0));
        step(&mut menu, &make_frame(ms + 20, Some(aim_slider), 0.9));
        step(&mut menu, &make_frame(ms + 40, Some(aim_slider), 0.0));
        assert!(
            (menu.brightness.percent() - 45.0).abs() <= 2.0,
            "brightness slider should update menu.brightness: {}",
            menu.brightness.percent()
        );
    }

    #[test]
    fn gpu_toolbar_emits_goo_quad_when_goo_available_and_animates_drawers() {
        let desktop = DesktopHandle::default();
        desktop.begin_session(true);
        desktop.set_pointer_available(true);
        desktop.set_overlay_available(true);
        let mut menu = MenuOverlay::new(MenuSetup {
            settings: QuestSettings::default(),
            settings_dir: None,
            links: Some(MenuLinks {
                connection: crate::connection::ConnectionStatusHandle::new(None),
                remote: crate::remote_settings::RemoteSettingsHandle::default(),
                target: crate::connection::ServerTargetHandle::new(None),
                discovery: None,
                video: None,
                desktop: Some(desktop),
                overlay_ex: None,
                pairing: None,
            }),
            open_at_start: false,
            battery: None,
        })
        .unwrap();
        let aim_at = |target: geometry::Vec3| RigidPose {
            position: [target[0], target[1], target[2] + 0.6],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        let make_frame = |ms: u64, right_aim: RigidPose| OverlayFrameInput {
            display_time: TimestampNs::new(ClockDomain::Headset, ms * 1_000_000),
            reference_space_generation: ReferenceSpaceGeneration::INITIAL,
            focused: true,
            head: Some(RigidPose {
                position: [0.0, 1.6, 0.0],
                orientation: [0.0, 0.0, 0.0, 1.0],
            }),
            aim: [None, Some(right_aim)],
            inputs: [None, Some(ControllerInputSnapshot::ZERO)],
            display_refresh: snail_openxr_client::DisplayRefresh::new(72.0, &[72.0]),
            desktop_shape: None,
            grip: [None; 2],
            goo_available: true,
            opacity_available: true,
            optical_hands: [None; 2],
            glass_blur_gpu_us: 0,
            glass_blur_source: false,
        };
        let away = RigidPose {
            position: [0.1, 1.5, -0.3],
            orientation: geometry::yaw_rotation(core::f32::consts::FRAC_PI_2),
        };
        assert_eq!(menu.goo_layer_specs().len(), 4);
        menu.open_vr_desktop(&make_frame(0, away), &mut OverlayFrameOutput::default());

        let mut ms = 20_u64;
        let started = std::time::Instant::now();
        let out = loop {
            let out = step(&mut menu, &make_frame(ms, away));
            if out.goo.iter().any(|q| q.layer == GOO_TOOLBAR) || started.elapsed().as_secs() > 5 {
                break out;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
            ms += 16;
        };
        assert!(
            out.goo.iter().any(|q| q.layer == GOO_TOOLBAR),
            "GOO_TOOLBAR should render on GPU Goo layer when goo_available is true"
        );
        assert!(
            !out.quads.iter().any(|q| q.layer == TOOLBAR),
            "CPU TOOLBAR quad must not double-draw alongside GOO_TOOLBAR"
        );

        // Hover Anclaje valve -> Anchor drawer smoothly animates open at native frame rate.
        let (tb_pose, tb_size) = menu.vr_desktop_toolbar_quad();
        let state = menu.toolbar_state();
        let mut anchor_px = None;
        for x in (150..850).step_by(16) {
            if matches!(
                desktop_toolbar::hit_test(&state, x as f32, 164.0),
                Some(desktop_toolbar::ToolbarHover::AnchorValve)
            ) {
                anchor_px = Some(x as f32);
                break;
            }
        }
        let anchor_px = anchor_px.expect("Anclaje valve present in rail");
        let local_x = (anchor_px / desktop_toolbar::TOOLBAR_WIDTH as f32 - 0.5) * tb_size[0];
        let local_y = (0.5 - 164.0 / desktop_toolbar::TOOLBAR_HEIGHT as f32) * tb_size[1];
        let valve_world = geometry::add(
            tb_pose.position,
            geometry::rotate(tb_pose.orientation, [local_x, local_y, 0.0]),
        );
        step(&mut menu, &make_frame(ms, aim_at(valve_world)));
        ms += 120;
        let mid = step(&mut menu, &make_frame(ms, aim_at(valve_world)));
        assert!(
            menu.toolbar_frame.anchor > 0.0 && menu.toolbar_frame.anchor < 1.0,
            "spring should animate smoothly mid-flight: {}",
            menu.toolbar_frame.anchor
        );
        assert!(mid.goo.iter().any(|q| q.layer == GOO_TOOLBAR));
    }

    #[test]
    fn curved_desktop_toolbar_offsets_in_front_of_sagitta_and_never_steals_screen_hits() {
        let mut menu = overlay(3.0);
        menu.vr_desktop_curved = true;
        menu.vr_desktop_pose = RigidPose {
            position: [0.0, 1.5, -1.2],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        menu.vr_desktop_size = [1.8, 1.0];

        let (tb_pose, tb_size) = menu.vr_desktop_toolbar_quad();
        let (rev_pose, rev_size) = menu.vr_desktop_toolbar_reveal_quad();
        assert!(
            tb_pose.position[2] > menu.vr_desktop_pose.position[2] + 0.015,
            "curved toolbar must shift toward user (+Z) ahead of cylinder edge sagitta"
        );
        assert!(
            rev_pose.position[1] - rev_size[1] * 0.5
                >= menu.vr_desktop_pose.position[1] + menu.vr_desktop_size[1] * 0.5 - 1e-4,
            "reveal zone must stay strictly above top bezel of desktop"
        );
        assert!(
            tb_pose.position[1] - tb_size[1] * 0.5
                > menu.vr_desktop_pose.position[1] + menu.vr_desktop_size[1] * 0.5,
            "toolbar body must stay above desktop top edge"
        );

        let shape = snail_openxr_client::surface_layer_cylinder_shape(
            menu.vr_desktop_pose,
            menu.vr_desktop_size,
        );
        // Ray aiming directly into the upper-right area of the curved cylinder must hit Screen, never Toolbar.
        let origin = [0.0_f32, 1.5, 0.0];
        let screen_pt = [0.65_f32, 1.95, -1.0];
        let dir = geometry::normalize(geometry::sub(screen_pt, origin)).unwrap();
        let screen_hit = geometry::ray_hit_desktop(origin, dir, shape);
        assert!(screen_hit.is_some());

        // Construct an orientation whose -Z axis points along `dir`.
        let forward = dir;
        let back = geometry::scale(forward, -1.0);
        let right = geometry::normalize(geometry::cross([0.0, 1.0, 0.0], back)).unwrap();
        let up = geometry::cross(back, right);
        let mut frame = input(100, 0, 0.0);
        frame.aim[RIGHT] = Some(RigidPose {
            position: origin,
            orientation: geometry::from_axes(right, up, back),
        });
        let tb_state = menu.toolbar_state();
        let tb_frame = desktop_toolbar::ToolbarPresenceFrame {
            reveal: 1.0,
            anchor: 0.0,
            screen: 0.0,
            reveal_step: 16,
            anchor_step: 0,
            screen_step: 0,
            visible: true,
            accepts_input: true,
        };
        let targets = classify_desktop_targets(
            &frame,
            shape,
            None,
            None,
            None,
            Some((tb_pose, tb_size, &tb_state, tb_frame)),
            None,
        );
        assert!(
            matches!(targets[RIGHT], DesktopTarget::Screen(_)),
            "curved screen hit must win over toolbar behind curved wings: {:?}",
            targets[RIGHT]
        );
    }

    #[test]
    fn watch_notifications_toggle_scroll_and_swipe_to_dismiss() {
        let mut menu = overlay(3.0);
        let ex = crate::overlay_ex::OverlayExHandle::default();
        for id in 1..=6_u32 {
            ex.push_notification(crate::overlay_ex::VrNotificationItem {
                id,
                timeout_ms: 4000,
                urgency: 1,
                app_name: format!("App{id}"),
                title: format!("Title {id}"),
                body: format!("Notification body #{id}"),
                received_at: std::time::Instant::now(),
            });
        }
        menu.overlay_ex = Some(ex.clone());

        let position = [0.05, 1.32, -0.25];
        let eye = [0.0, 1.6, 0.0];
        let to_eye = geometry::normalize(geometry::sub(eye, position)).unwrap();
        let x = to_eye;
        let z = [1.0, 0.0, 0.0];
        let y = geometry::normalize(geometry::cross(z, x)).unwrap();
        let wrist_aim = RigidPose {
            position,
            orientation: geometry::from_axes(x, y, z),
        };
        let placed = menu
            .watch
            .place(
                wrist_aim,
                RigidPose {
                    position: eye,
                    orientation: [0.0, 0.0, 0.0, 1.0],
                },
            )
            .unwrap();
        let back = geometry::normalize(geometry::sub(eye, placed.plane.position)).unwrap();
        let side = geometry::normalize(geometry::cross([0.0, 1.0, 0.0], back)).unwrap();
        let head = RigidPose {
            position: eye,
            orientation: geometry::from_axes(side, geometry::cross(back, side), back),
        };
        let normal = geometry::rotate(placed.layer_pose.orientation, [0.0, 0.0, 1.0]);
        let aim_layer_px = |px: f32, py: f32| {
            let right = (px / watch::WATCH_SIZE_PX.0 as f32 - 0.5) * watch::WATCH_SIZE_M[0];
            let down = (py / watch::WATCH_SIZE_PX.1 as f32 - 0.5) * watch::WATCH_SIZE_M[1];
            let pt = offset_pose(placed.layer_pose, right, down).position;
            RigidPose {
                position: geometry::add(pt, geometry::scale(normal, 0.3)),
                orientation: placed.layer_pose.orientation,
            }
        };
        let make_frame = |ms: u64, aim: Option<RigidPose>, trigger: f32| {
            let mut f = input(ms, 0, 0.0);
            f.goo_available = true;
            f.head = Some(head);
            f.aim[RIGHT] = Some(wrist_aim);
            f.aim[LEFT] = aim;
            f.inputs[LEFT] = Some(ControllerInputSnapshot {
                trigger,
                ..ControllerInputSnapshot::ZERO
            });
            f
        };

        // Wait for Watch B atlas + show, then expand to Menú B.
        let mut ms = 300_u64;
        let started = std::time::Instant::now();
        loop {
            let out = step(&mut menu, &make_frame(ms, None, 0.0));
            if !out.foreground_goo.is_empty() || started.elapsed().as_secs() > 5 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
            ms += 10;
        }
        ms += 1_000;
        let aim_capsule = aim_layer_px(
            watch::COLLAPSED_SHELL.x + 80.0,
            watch::COLLAPSED_SHELL.center().y,
        );
        step(&mut menu, &make_frame(ms, Some(aim_capsule), 0.0));
        step(&mut menu, &make_frame(ms + 20, Some(aim_capsule), 0.9));
        step(&mut menu, &make_frame(ms + 40, Some(aim_capsule), 0.0));
        ms += 60;
        for _ in 0..20 {
            step(&mut menu, &make_frame(ms, Some(aim_capsule), 0.0));
            ms += 40;
        }

        // Open Notifications and verify Back returns to Bento grid cleanly.
        let notif_btn = if vision_watch::ENABLED {
            let r = watch_face::dashboard_buttons(false)
                .into_iter()
                .find(|(_, a)| *a == watch_face::WatchDashboardAction::OpenInbox)
                .unwrap()
                .0;
            aim_layer_px(
                watch::DASHBOARD_ORIGIN_PX.x + r.center().x,
                watch::DASHBOARD_ORIGIN_PX.y + r.center().y,
            )
        } else {
            aim_layer_px(
                watch::DASHBOARD_ORIGIN_PX.x + 398.0,
                watch::DASHBOARD_ORIGIN_PX.y + 312.0,
            )
        };
        step(&mut menu, &make_frame(ms, Some(notif_btn), 0.0));
        step(&mut menu, &make_frame(ms + 20, Some(notif_btn), 0.9));
        step(&mut menu, &make_frame(ms + 40, Some(notif_btn), 0.0));
        assert!(menu.watch.is_inbox_open());
        ms += 60;
        let close_inbox_btn = if vision_watch::ENABLED {
            let r = watch_face::dashboard_buttons(true)
                .into_iter()
                .find(|(_, a)| *a == watch_face::WatchDashboardAction::InboxBack)
                .unwrap()
                .0;
            aim_layer_px(
                watch::DASHBOARD_ORIGIN_PX.x + r.center().x,
                watch::DASHBOARD_ORIGIN_PX.y + r.center().y,
            )
        } else {
            notif_btn
        };
        step(&mut menu, &make_frame(ms, Some(close_inbox_btn), 0.9));
        step(&mut menu, &make_frame(ms + 20, Some(close_inbox_btn), 0.0));
        assert!(
            !menu.watch.is_inbox_open(),
            "closing Notifications must return to main controls"
        );
        ms += 40;
        step(&mut menu, &make_frame(ms, Some(notif_btn), 0.9));
        step(&mut menu, &make_frame(ms + 20, Some(notif_btn), 0.0));
        assert!(menu.watch.is_inbox_open());
        ms += 40;
        for _ in 0..16 {
            step(&mut menu, &make_frame(ms, Some(notif_btn), 0.0));
            ms += 40;
        }
        assert!(menu.watch.inbox_progress(ms as f64 / 1000.0) > 0.9);

        // Phone-style vertical drag scroll: drag UP scrolls list DOWN (`scroll > 0`).
        let list_r = watch_face::active_inbox_list_rect();
        let row_start_y = watch::DASHBOARD_ORIGIN_PX.y + list_r.y + 110.0;
        let row_x = watch::DASHBOARD_ORIGIN_PX.x + list_r.x + 140.0;
        step(
            &mut menu,
            &make_frame(ms, Some(aim_layer_px(row_x, row_start_y)), 0.0),
        );
        step(
            &mut menu,
            &make_frame(ms + 20, Some(aim_layer_px(row_x, row_start_y)), 0.9),
        );
        step(
            &mut menu,
            &make_frame(ms + 40, Some(aim_layer_px(row_x, row_start_y - 50.0)), 0.9),
        );
        step(
            &mut menu,
            &make_frame(ms + 60, Some(aim_layer_px(row_x, row_start_y - 50.0)), 0.0),
        );
        assert!(
            menu.watch_inbox_scroll > 30.0,
            "dragging laser up should scroll notifications down: {}",
            menu.watch_inbox_scroll
        );
        ms += 80;

        // Horizontal swipe right (`>= 105 px`) dismisses that individual notification.
        let before_count = ex.inbox().len();
        let top_row_y = watch::DASHBOARD_ORIGIN_PX.y
            + list_r.y
            + if vision_watch::ENABLED { 42.0 } else { 18.0 };
        let start_x = watch::DASHBOARD_ORIGIN_PX.x + list_r.x + 60.0;
        step(
            &mut menu,
            &make_frame(ms, Some(aim_layer_px(start_x, top_row_y)), 0.0),
        );
        step(
            &mut menu,
            &make_frame(ms + 20, Some(aim_layer_px(start_x, top_row_y)), 0.9),
        );
        step(
            &mut menu,
            &make_frame(ms + 40, Some(aim_layer_px(start_x + 135.0, top_row_y)), 0.9),
        );
        step(
            &mut menu,
            &make_frame(ms + 60, Some(aim_layer_px(start_x + 135.0, top_row_y)), 0.0),
        );
        assert_eq!(
            ex.inbox().len(),
            before_count - 1,
            "horizontal swipe >= 105px must dismiss a single notification"
        );
    }

    #[test]
    fn watch_expanded_menu_b_auto_closes_after_three_seconds_without_laser() {
        let mut menu = overlay(3.0);
        let position = [0.05, 1.32, -0.25];
        let eye = [0.0, 1.6, 0.0];
        let to_eye = geometry::normalize(geometry::sub(eye, position)).unwrap();
        let x = to_eye;
        let z = [1.0, 0.0, 0.0];
        let y = geometry::normalize(geometry::cross(z, x)).unwrap();
        let wrist_aim = RigidPose {
            position,
            orientation: geometry::from_axes(x, y, z),
        };
        let placed = menu
            .watch
            .place(
                wrist_aim,
                RigidPose {
                    position: eye,
                    orientation: [0.0, 0.0, 0.0, 1.0],
                },
            )
            .unwrap();
        let back = geometry::normalize(geometry::sub(eye, placed.plane.position)).unwrap();
        let side = geometry::normalize(geometry::cross([0.0, 1.0, 0.0], back)).unwrap();
        let head = RigidPose {
            position: eye,
            orientation: geometry::from_axes(side, geometry::cross(back, side), back),
        };
        let normal = geometry::rotate(placed.layer_pose.orientation, [0.0, 0.0, 1.0]);
        let right = ((watch::COLLAPSED_SHELL.x + 80.0) / watch::WATCH_SIZE_PX.0 as f32 - 0.5)
            * watch::WATCH_SIZE_M[0];
        let down = (watch::COLLAPSED_SHELL.center().y / watch::WATCH_SIZE_PX.1 as f32 - 0.5)
            * watch::WATCH_SIZE_M[1];
        let pt = offset_pose(placed.layer_pose, right, down).position;
        let aim_capsule = RigidPose {
            position: geometry::add(pt, geometry::scale(normal, 0.3)),
            orientation: placed.layer_pose.orientation,
        };
        let make_frame = |ms: u64, aim: Option<RigidPose>, trigger: f32| {
            let mut f = input(ms, 0, 0.0);
            f.goo_available = true;
            f.head = Some(head);
            f.aim[RIGHT] = Some(wrist_aim);
            f.aim[LEFT] = aim;
            f.inputs[LEFT] = Some(ControllerInputSnapshot {
                trigger,
                ..ControllerInputSnapshot::ZERO
            });
            f
        };

        let mut ms = 300_u64;
        let started = std::time::Instant::now();
        loop {
            let out = step(&mut menu, &make_frame(ms, None, 0.0));
            if !out.foreground_goo.is_empty() || started.elapsed().as_secs() > 5 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
            ms += 10;
        }
        ms += 1_000;
        step(&mut menu, &make_frame(ms, Some(aim_capsule), 0.0));
        step(&mut menu, &make_frame(ms + 20, Some(aim_capsule), 0.9));
        step(&mut menu, &make_frame(ms + 40, Some(aim_capsule), 0.0));
        assert!(menu.watch.is_expanded());

        // Still expanded at 2.5s without laser, then closes automatically at 3.05s.
        ms += 100;
        step(&mut menu, &make_frame(ms, None, 0.0));
        ms += 2_500;
        step(&mut menu, &make_frame(ms, None, 0.0));
        assert!(menu.watch.is_expanded());
        ms += 550;
        step(&mut menu, &make_frame(ms, None, 0.0));
        assert!(
            !menu.watch.is_expanded(),
            "expanded Menú B must close back to Watch B after 3.0s without laser aim"
        );
    }

    #[test]
    fn the_scene_fills_the_empty_view_until_the_game_arrives() {
        let mut menu = overlay(3.0);
        menu.pc_content(snail_openxr_client::PcContent::Nothing);
        let mut covered = None;
        for ms in (0..60_000).step_by(100) {
            let out = step(&mut menu, &input(ms, 0, 0.0));
            if out.sky.as_ref().is_some_and(|sky| sky.hide_projection) {
                covered = out.sky;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let sky = covered.expect("the backdrop covers the empty view once painted");
        assert_eq!(sky.opacity, 1.0);
        // The capsule stands round the eyes: windows and floor at least.
        assert!(sky.scenery.len() >= 2, "{:?}", sky.scenery.len());
        assert!(sky
            .scenery
            .iter()
            .all(|layer| layer.image < sky.scenery_images.len()));
        assert!(
            !menu.zen.is_active(),
            "a backdrop is not zen: no sound, no rest"
        );

        // The game comes: the scene gives way within a moment.
        menu.pc_content(snail_openxr_client::PcContent::Game);
        let mut ms = 70_000;
        let mut gone = false;
        for _ in 0..20 {
            ms += 50;
            if step(&mut menu, &input(ms, 0, 0.0)).sky.is_none() {
                gone = true;
                break;
            }
        }
        assert!(gone, "the backdrop leaves when the game is shown");
    }

    #[test]
    fn zen_bubble_enters_a_sky_and_desktop_mode_ending_leaves_it() {
        let mut menu = overlay(3.0);
        let base = input(0, 0, 0.0);
        let mut ready = OverlayFrameOutput::default();
        menu.set_desktop_mode(true, &base, &mut ready);
        assert!(menu.desktop_mode && menu.vr_desktop_open);
        let (pose, _) = zen::bubble_beside(menu.vr_desktop_shape());
        let normal = geometry::rotate(pose.orientation, [0.0, 0.0, 1.0]);
        let aim = RigidPose {
            position: geometry::add(pose.position, geometry::scale(normal, 0.5)),
            orientation: pose.orientation,
        };
        let frame_at = |ms: u64, trigger: f32| {
            let mut frame = input(ms, 0, trigger);
            frame.aim[RIGHT] = Some(aim);
            frame.inputs[RIGHT] = Some(ControllerInputSnapshot {
                trigger,
                ..ControllerInputSnapshot::ZERO
            });
            frame
        };

        let seen = step(&mut menu, &frame_at(100, 0.0));
        assert!(layers(&seen).contains(&ZEN_BUBBLE), "{:?}", layers(&seen));
        assert!(!menu.zen.is_active());
        // The laser on the bubble blocks the game's hand; a pull enters zen.
        step(&mut menu, &frame_at(160, 0.9));
        assert!(menu.zen.is_entered());

        // The renderer paints the sky; once there it is asked for.
        let mut sky = None;
        for ms in (220..4000).step_by(60) {
            let out = step(&mut menu, &frame_at(ms, 0.0));
            if out.sky.is_some() {
                sky = out.sky;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let sky = sky.expect("the sky layer is requested once painted");
        assert!(sky.opacity > 0.0);
        assert!(sky.cube.is_valid());

        // Desktop mode ending (screen closed) takes the user out of zen.
        let mut out = OverlayFrameOutput::default();
        menu.set_desktop_mode(false, &base, &mut out);
        step(&mut menu, &input(5000, 0, 0.0));
        assert!(!menu.zen.is_entered());
    }

    #[test]
    fn the_room_scene_asks_for_passthrough_and_paints_nothing() {
        let mut menu = overlay(3.0);
        menu.zen = zen::Zen::new(crate::settings::ZenScene::RealRoom, true);
        menu.passthrough_available(true, true);
        let base = input(0, 0, 0.0);
        let mut ready = OverlayFrameOutput::default();
        menu.set_desktop_mode(true, &base, &mut ready);
        menu.zen.enter();

        let mut seen = OverlayFrameOutput::default();
        for ms in (60..2400).step_by(60) {
            seen = step(&mut menu, &input(ms, 0, 0.0));
        }
        assert!(seen.sky.is_none());
        let room = seen.passthrough.expect("the room is asked for");
        assert!(room.opacity > 0.99 && room.hide_projection, "{room:?}");
    }

    #[test]
    fn without_passthrough_a_saved_room_scene_becomes_the_sky() {
        let mut menu = overlay(3.0);
        menu.zen = zen::Zen::new(crate::settings::ZenScene::RealRoom, true);
        menu.passthrough_available(false, false);
        assert_eq!(menu.zen.scene(), crate::settings::ZenScene::PaintedSky);
    }

    #[test]
    fn subrect_blur_quad_maps_pixel_rects_and_respects_glass_blur_flag() {
        let q = MenuOverlay::subrect_blur_quad(
            RigidPose::IDENTITY,
            [1.0, 0.5],
            (1000, 500),
            Rect::new(0.0, 0.0, 500.0, 250.0),
            21.5,
        );
        assert!((q.pose.position[0] + 0.25).abs() < 1e-5);
        assert!((q.pose.position[1] - 0.125).abs() < 1e-5);
        assert!((q.size[0] - 0.497).abs() < 1e-4);
        assert!((q.size[1] - 0.247).abs() < 1e-4);
        assert!((q.corner_radius_m - 0.020).abs() < 1e-4);

        let mut menu = overlay(3.0);
        menu.glass_blur_setting = false;
        menu.open(&input(0, 0, 0.0), &mut OverlayFrameOutput::default());
        let sourced = |ms| OverlayFrameInput {
            glass_blur_source: true,
            ..input(ms, 0, 0.0)
        };
        let off = step(&mut menu, &sourced(16));
        assert!(off.glass_blur_quads.is_empty());

        menu.glass_blur_setting = true;
        step(&mut menu, &sourced(32));
        let on = step(&mut menu, &sourced(400));
        assert!(menu.glass_blur);
        assert!(!on.glass_blur_quads.is_empty());
        assert!(on.glass_blur_quads.len() <= MAX_GLASS_BLUR_QUADS);
    }

    #[test]
    fn glass_falls_back_to_solid_without_a_blur_source() {
        let mut menu = overlay(3.0);
        menu.glass_blur_setting = true;
        menu.open(&input(0, 0, 0.0), &mut OverlayFrameOutput::default());
        let sourced = |ms, source| OverlayFrameInput {
            glass_blur_source: source,
            ..input(ms, 0, 0.0)
        };
        // Starts solid and waits a moment for the source to settle.
        step(&mut menu, &sourced(16, true));
        assert!(!menu.glass_blur);
        let on = step(&mut menu, &sourced(400, true));
        assert!(menu.glass_blur);
        assert!(!on.glass_blur_quads.is_empty());
        // A short gap (late stream frame) keeps the glass look.
        step(&mut menu, &sourced(500, false));
        step(&mut menu, &sourced(700, false));
        assert!(menu.glass_blur);
        // A lasting gap drops to solid and stops asking for blur.
        let off = step(&mut menu, &sourced(1100, false));
        assert!(!menu.glass_blur);
        assert!(off.glass_blur_quads.is_empty());
    }

    #[test]
    fn settings_panel_materializes_and_fades_out_interruptibly_when_opacity_supported() {
        let mut menu = overlay(3.0);
        let mut f_open = input(0, 0, 0.0);
        f_open.opacity_available = true;
        menu.open(&f_open, &mut OverlayFrameOutput::default());

        let mut f1 = input(40, 0, 0.0);
        f1.opacity_available = true;
        let q1 = step(&mut menu, &f1)
            .quads
            .into_iter()
            .find(|q| q.layer == PANEL)
            .unwrap();
        assert!(q1.opacity > 0.1 && q1.opacity < 0.99, "{q1:?}");
        assert!(
            q1.size[0] < arpa::stage::PANEL_M[0] && q1.size[0] >= arpa::stage::PANEL_M[0] * 0.95
        );

        let mut f2 = input(600, 0, 0.0);
        f2.opacity_available = true;
        let q2 = step(&mut menu, &f2)
            .quads
            .into_iter()
            .find(|q| q.layer == PANEL)
            .unwrap();
        assert_eq!(q2.opacity, 1.0);
        assert_eq!(q2.size, arpa::stage::PANEL_M);

        // Closing emits a smooth brief fade-out while immediately releasing inputs.
        menu.close(&mut OverlayFrameOutput::default());
        let mut f3 = input(640, 0, 0.8);
        f3.opacity_available = true;
        let out3 = step(&mut menu, &f3);
        let q3 = out3.quads.iter().find(|q| q.layer == PANEL).unwrap();
        assert!(q3.opacity > 0.05 && q3.opacity < 0.95, "{q3:?}");
        assert_eq!(out3.forwarded_inputs[1].unwrap().trigger, 0.8);

        // Mid-close reopen picks up cleanly from the current fade value without jumping to 0.
        menu.open(&f3, &mut OverlayFrameOutput::default());
        let mut f4 = input(656, 0, 0.0);
        f4.opacity_available = true;
        let q4 = step(&mut menu, &f4)
            .quads
            .into_iter()
            .find(|q| q.layer == PANEL)
            .unwrap();
        assert!(q4.opacity >= q3.opacity * 0.95, "{q3:?} vs {q4:?}");
    }

    #[test]
    fn control_center_passthrough_horizontal_slider_toggles_and_drags_mix() {
        let mut menu = overlay(3.0);
        menu.passthrough_available(true, false);

        let wrist_aim = RigidPose {
            position: [0.05, 1.22, -0.25],
            orientation: {
                let to_eye =
                    geometry::normalize(geometry::sub([0.0, 1.6, 0.0], [0.05, 1.22, -0.25]))
                        .unwrap();
                let z = [1.0, 0.0, 0.0];
                let y = geometry::normalize(geometry::cross(z, to_eye)).unwrap();
                geometry::from_axes(to_eye, y, z)
            },
        };
        let eye = [0.0, 1.6, 0.0];
        let placed = menu
            .watch
            .place(
                wrist_aim,
                RigidPose {
                    position: eye,
                    orientation: [0.0, 0.0, 0.0, 1.0],
                },
            )
            .unwrap();
        let back = geometry::normalize(geometry::sub(eye, placed.plane.position)).unwrap();
        let side = geometry::normalize(geometry::cross([0.0, 1.0, 0.0], back)).unwrap();
        let head = RigidPose {
            position: eye,
            orientation: geometry::from_axes(side, geometry::cross(back, side), back),
        };
        let normal = geometry::rotate(placed.layer_pose.orientation, [0.0, 0.0, 1.0]);
        let aim_layer_px = |px: f32, py: f32| {
            let right = (px / watch::WATCH_SIZE_PX.0 as f32 - 0.5) * watch::WATCH_SIZE_M[0];
            let down = (py / watch::WATCH_SIZE_PX.1 as f32 - 0.5) * watch::WATCH_SIZE_M[1];
            let pt = offset_pose(placed.layer_pose, right, down).position;
            RigidPose {
                position: geometry::add(pt, geometry::scale(normal, 0.3)),
                orientation: placed.layer_pose.orientation,
            }
        };
        let make_frame = |ms: u64, aim: Option<RigidPose>, trigger: f32| {
            let mut f = input(ms, 0, 0.0);
            f.goo_available = true;
            f.head = Some(head);
            f.aim[RIGHT] = Some(wrist_aim);
            f.aim[LEFT] = aim;
            f.inputs[LEFT] = Some(ControllerInputSnapshot {
                trigger,
                ..ControllerInputSnapshot::ZERO
            });
            f
        };

        let mut ms = 300_u64;
        let started = std::time::Instant::now();
        loop {
            let out = step(&mut menu, &make_frame(ms, None, 0.0));
            if !out.foreground_goo.is_empty() || started.elapsed().as_secs() > 5 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
            ms += 10;
        }
        ms += 1_000;

        // Open Control Center.
        let aim_capsule = aim_layer_px(
            watch::COLLAPSED_SHELL.x + 80.0,
            watch::COLLAPSED_SHELL.center().y,
        );
        step(&mut menu, &make_frame(ms, Some(aim_capsule), 0.0));
        step(&mut menu, &make_frame(ms + 20, Some(aim_capsule), 0.9));
        step(&mut menu, &make_frame(ms + 40, Some(aim_capsule), 0.0));
        ms += 80;
        for _ in 0..20 {
            step(&mut menu, &make_frame(ms, Some(aim_capsule), 0.0));
            ms += 40;
        }
        assert!(menu.watch.is_expanded());

        let room = vision_watch::room_rect(false);
        let ry = watch::DASHBOARD_ORIGIN_PX.y + room.center().y;
        let toggle_aim = aim_layer_px(watch::DASHBOARD_ORIGIN_PX.x + room.x + 22.0, ry);
        // Quick tap on left icon toggles ON without modifying mix_percent.
        assert!(!menu.room_mix.is_on());
        step(&mut menu, &make_frame(ms, Some(toggle_aim), 0.0));
        step(&mut menu, &make_frame(ms + 20, Some(toggle_aim), 0.9));
        step(&mut menu, &make_frame(ms + 40, Some(toggle_aim), 0.0));
        assert!(menu.room_mix.is_on());
        ms += 60;

        // Quick tap again toggles OFF.
        step(&mut menu, &make_frame(ms, Some(toggle_aim), 0.9));
        step(&mut menu, &make_frame(ms + 20, Some(toggle_aim), 0.0));
        assert!(!menu.room_mix.is_on());
        ms += 60;

        // Press and drag along the horizontal track turns passthrough ON and sets mix_percent.
        let mid_aim = aim_layer_px(watch::DASHBOARD_ORIGIN_PX.x + room.center().x, ry);
        let high_aim = aim_layer_px(watch::DASHBOARD_ORIGIN_PX.x + room.right() - 20.0, ry);
        step(&mut menu, &make_frame(ms, Some(mid_aim), 0.0));
        step(&mut menu, &make_frame(ms + 20, Some(mid_aim), 0.9));
        assert!(menu.room_mix.is_on());
        step(&mut menu, &make_frame(ms + 40, Some(high_aim), 0.9));
        assert!(
            menu.passthrough.mix_percent >= 80,
            "{}",
            menu.passthrough.mix_percent
        );

        // Dragging all the way to the left edge turns passthrough OFF while preserving valid mix_percent >= MIN_MIX.
        let zero_aim = aim_layer_px(watch::DASHBOARD_ORIGIN_PX.x + room.x + 6.0, ry);
        step(&mut menu, &make_frame(ms + 60, Some(zero_aim), 0.9));
        step(&mut menu, &make_frame(ms + 80, Some(zero_aim), 0.0));
        assert!(!menu.room_mix.is_on());
        assert!(menu.passthrough.mix_percent >= crate::settings::PassthroughSettings::MIN_MIX);
    }

    #[test]
    fn menu_haptics_off_mutes_ui_haptics() {
        let settings = QuestSettings {
            menu_haptics: false,
            ..Default::default()
        };
        let menu = MenuOverlay::new(MenuSetup {
            settings,
            settings_dir: None,
            links: None,
            open_at_start: false,
            battery: None,
        })
        .unwrap();
        let mut out = OverlayFrameOutput::default();
        menu.emit_haptic(&mut out, ControllerId::RIGHT, 0.25, 12);
        assert!(out.haptics.is_empty());

        let on_settings = QuestSettings {
            menu_haptics: true,
            ..Default::default()
        };
        let menu_on = MenuOverlay::new(MenuSetup {
            settings: on_settings,
            settings_dir: None,
            links: None,
            open_at_start: false,
            battery: None,
        })
        .unwrap();
        menu_on.emit_haptic(&mut out, ControllerId::LEFT, 0.09, 5);
        assert_eq!(out.haptics.len(), 1);
        assert_eq!(out.haptics[0].controller_id, ControllerId::LEFT);
    }
}

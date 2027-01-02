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
mod game_launcher;
mod gamepad;
mod gate;
mod geometry;
mod goo_demo;
mod hand_gestures;
mod hold;
mod keyboard;
mod keyboard_presence;
mod menu_button;
mod model;
mod overlay_client;
mod panel_drag;
mod pointer;
mod render;
mod rocio;
mod room_mix;
mod screen;
mod side;
mod side_face;
mod streamers_face;
#[cfg(test)]
mod tests;
mod theme_wave;
mod toast;
mod tour;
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

use overlay_client::{beam_image, cursor_image};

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
/// The game launcher in front of the desktop (`GAME_LAUNCHER_V1`).
const GAMES: usize = 12;
/// The strokes behind the «Arpa» menu, in the order of `snail_ui::Stroke::ALL`.
const STROKES: usize = 13;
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
    use snail_openxr_client::{CompositorPrefs, PanelColorSpace};
    CompositorPrefs {
        stream_sized: settings.stream_sized,
        sharpen: settings.sharpen,
        single_pass: settings.single_pass,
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
    /// Zen mode (sky/sea/room) enabled via Headset settings (`zen_enabled`).
    zen: zen::Zen,
    zen_enabled: bool,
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
    /// The controller guide.
    tour: tour::client::TourSlot,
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
    sleep_optimistic: Option<(bool, f64)>,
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
    /// Standalone floating in-VR keyboard shown over games without the desktop screen (`TEXT_INPUT_V1`).
    standalone_keyboard: bool,
    standalone_keyboard_pose: RigidPose,
    standalone_keyboard_size: [f32; 2],
    standalone_keyboard_generation: Option<ReferenceSpaceGeneration>,
    standalone_keyboard_grab: Option<VrDesktopGrab>,
    /// Active remote `TEXT_INPUT_V1` focus session id, if any.
    remote_text_session: Option<u32>,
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
    launcher: game_launcher::Launcher,
    /// Picture asked for and picture on show.
    games_wanted: Option<game_launcher::Face>,
    games_image: Option<render::GamesImage>,
    toolbar_dragging_opacity: [bool; 2],
    toolbar_opacity_last_pct: [Option<u8>; 2],
    toast_ctrl: toast::ToastController,
    toast_pose: Option<RigidPose>,
    toast_generation: Option<ReferenceSpaceGeneration>,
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
    workspace_dock_dwell: bool,
    gamepad_mode: bool,
    gamepad_combo: gamepad::GamepadToggleCombo,
    gamepad_was_active: bool,
    gamepad_last_sent: Option<snail_protocol::GamepadState>,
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
            space_drag: true,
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

    fn standalone(pose: RigidPose, size: [f32; 2]) -> Self {
        Self {
            kbd_pose: pose,
            kbd_size: size,
            bubble_pose: pose,
            bubble_diameter: 0.0,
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
    /// The game launcher, in front of everything else.
    Games {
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
                | Self::Games { .. }
        )
    }

    fn is_any_hit(self) -> bool {
        !matches!(self, Self::Nothing)
    }

    fn grab_hit(self) -> Option<(f32, geometry::Vec3)> {
        match self {
            Self::Bubble(h) | Self::Keyboard { hit: h, .. } => Some((h.distance, h.point)),
            Self::Screen(h) => Some((h.distance, h.point)),
            Self::Toolbar { .. }
            | Self::Dock { .. }
            | Self::Games { .. }
            | Self::Zen(_)
            | Self::Nothing => None,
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
        let ui_language = setup.settings.language;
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
        let games_on_connect = setup.settings.games_on_connect;
        let workspace_dock_dwell = setup.settings.workspace_dock_dwell;
        let mut keyboard = keyboard::KeyboardState::new();
        keyboard.set_keyboard_layout(setup.settings.keyboard_layout);
        keyboard.set_full_layout(setup.settings.keyboard_full);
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
            zen_enabled: setup.settings.zen.enabled,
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
            tour: tour::client::TourSlot::new(setup.settings.controller_tour_pending),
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
            sleep_optimistic: None,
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
            standalone_keyboard: false,
            standalone_keyboard_pose: RigidPose::IDENTITY,
            standalone_keyboard_size: [0.78, 0.78 / keyboard::KEYBOARD_ASPECT],
            standalone_keyboard_generation: None,
            standalone_keyboard_grab: None,
            remote_text_session: None,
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
            launcher: game_launcher::Launcher::new(games_on_connect),
            games_wanted: None,
            games_image: None,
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
            toast_pose: None,
            toast_generation: None,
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
            workspace_dock_dwell,
            gamepad_mode: false,
            gamepad_combo: gamepad::GamepadToggleCombo::default(),
            gamepad_was_active: false,
            gamepad_last_sent: None,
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
                paused: ui.status.paused,
                saving: ui.save == SaveView::Saving,
                buffered_s: ui.status.buffered_s,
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
            let sleep_active = self.sleep_active_effective(now);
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
                (self.watch.media_island_progress(now) * 8.0)
                    .round()
                    .clamp(0.0, 8.0) as u8,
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
            self.watch.update_media_island(false, false, now);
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
            self.watch.update_media_island(false, false, now);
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
            self.watch.update_media_island(false, false, now);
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
            let island_allowed = !self.watch.is_expanded()
                && watch_has_media
                && !self.watch.is_perf_pinned()
                && self.watch.config().layout != crate::settings::WatchLayout::Music;
            self.watch
                .update_media_island(hovered.is_some(), island_allowed, now);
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
                        WatchDrop::MediaPrev => {
                            if let Some(ex) = &self.overlay_ex {
                                ex.send_media(snail_protocol::MediaAction::Previous, 0);
                            }
                            self.emit_haptic(output, controller, 0.4, 20);
                        }
                        WatchDrop::MediaPlayPause => {
                            if let Some(ex) = &self.overlay_ex {
                                ex.send_media(snail_protocol::MediaAction::PlayPause, 0);
                            }
                            self.emit_haptic(output, controller, 0.4, 20);
                        }
                        WatchDrop::MediaNext => {
                            if let Some(ex) = &self.overlay_ex {
                                ex.send_media(snail_protocol::MediaAction::Next, 0);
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
                        Act::ToggleSleep => {
                            let next = !self.sleep_active_effective(now);
                            self.sleep_optimistic = Some((next, now + 1.5));
                            self.renderer.toggle_sleep();
                        }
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
            for (session_id, action, text) in result.text_input_events {
                desktop.push_text_input_event(session_id, action, text);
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
                    | keyboard::KeyboardTopAction::ToggleCompact
                    | keyboard::KeyboardTopAction::ToggleDwell
            )
        ) {
            self.persist_vr_desktop_prefs();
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

    /// The zen bubble hangs at the top-right beside the screen while desktop
    /// mode and zen mode are enabled.
    fn zen_bubble_visible(&self) -> bool {
        self.zen_enabled && self.desktop_mode && self.vr_desktop_open
    }

    /// Steps zen mode and the backdrop: fades, the sky and its scenery, the
    /// bubble look, the ambient sound and the rest of the PC game behind it.
    fn frame_zen(&mut self, dt: f32, input: &OverlayFrameInput, output: &mut OverlayFrameOutput) {
        if self.zen.is_active() && (!self.zen_enabled || !self.desktop_mode || self.open) {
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
            light: 1.0,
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
        self.standalone_keyboard = false;
        self.standalone_keyboard_grab = None;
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

    fn sleep_phase_active(phase: snail_sleep::SleepPhase) -> bool {
        matches!(
            phase,
            snail_sleep::SleepPhase::FadingIn
                | snail_sleep::SleepPhase::Asleep
                | snail_sleep::SleepPhase::Ringing
        )
    }

    fn sleep_active_effective(&self, now: f64) -> bool {
        self.sleep_optimistic
            .filter(|(_, until)| now < *until)
            .map_or_else(|| Self::sleep_phase_active(self.sleep_phase), |(on, _)| on)
    }

    fn persist_vr_desktop_prefs(&self) {
        self.renderer.save_vr_desktop_prefs(render::VrDesktopPrefs {
            opacity: self.vr_desktop_opacity,
            curved: self.vr_desktop_curved,
            locked: self.vr_desktop_locked,
            keyboard_layout: self.keyboard.keyboard_layout(),
            keyboard_full: self.keyboard.full_layout(),
            dwell: self.keyboard.dwell_enabled(),
            dwell_ms: self.keyboard.dwell_delay_ms(),
        });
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
            .filter(|view| {
                self.workspace_dock_enabled
                    && view.workspaces_available
                    && !view.is_standable_active()
            })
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
                available: !cards.is_empty(),
                suppressed: mouse_held || self.vr_desktop_grab.is_some(),
                dwell_enabled: self.workspace_dock_dwell,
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

    /// Takes the PC's news and the last picture for the game launcher and
    /// asks for a new one when it changed.
    fn sync_games(&mut self) {
        let Some(desktop) = &self.desktop else {
            return;
        };
        if let Some(view) = desktop.games().view_since(self.launcher.revision()) {
            self.launcher.set_view(view);
        }
        if !self.launcher.is_active() {
            return;
        }
        let face = self.launcher.face(self.glass_blur, self.ui_language);
        if self.games_wanted.as_ref() != Some(&face) {
            self.renderer.set_games(face.clone());
            self.games_wanted = Some(face);
        }
        let shown = self.games_image.as_ref().map_or(0, |g| g.image.revision);
        if let Some(image) = self.renderer.games_image_since(shown) {
            self.games_image = Some(image);
        }
    }

    /// What a laser can hit of the game launcher. A mouse drag that crosses
    /// it stays on the screen.
    fn games_target(&self) -> Option<(game_launcher::Placed, &game_launcher::Face)> {
        let dragging = self.desktop_left
            || self.desktop_right
            || self.desktop_middle
            || self.click.is_engaged();
        let face = &*self.games_image.as_ref().filter(|_| !dragging)?.face;
        Some((self.launcher.placed(face, self.reduce_motion)?, face))
    }

    fn launcher_input(&self, input: &OverlayFrameInput, dt: f32) -> game_launcher::LauncherInput {
        let asleep = Self::sleep_phase_active(self.sleep_phase);
        // In front of the PC's screen, also when that is very near.
        let screen = input
            .desktop_shape
            .zip(input.head)
            .and_then(|(shape, head)| {
                let ray = geometry::normalize(game_launcher::placing_ray(head))?;
                geometry::ray_hit_desktop(head.position, ray, shape).map(|hit| hit.distance)
            });
        game_launcher::LauncherInput {
            head: input.head,
            worn: input.focused,
            free: input.desktop_shape.is_some() && !self.open && !self.tour.comes_first(),
            taken: self.open || self.alarm.ringing,
            skip: asleep,
            distance: game_launcher::distance_for(screen),
            pixels: [None; 2],
            trigger_rising: [false; 2],
            trigger_held: false,
            painted: self
                .games_image
                .as_ref()
                .is_some_and(|image| Some(&*image.face) == self.games_wanted.as_ref()),
            reduce_motion: self.reduce_motion,
            dt,
        }
    }

    /// The game launcher while the lasers are elsewhere: it only leaves.
    fn rest_games(&mut self, input: &OverlayFrameInput, dt: f32, output: &mut OverlayFrameOutput) {
        if self.launcher.is_active() {
            let frame = self.launcher_input(input, dt);
            self.launcher.step(&frame, None);
            self.draw_games(output);
        }
    }

    /// The game launcher in front of the desktop: follows the head, takes the
    /// lasers, opens the game picked and draws itself.
    #[allow(clippy::too_many_arguments)]
    fn step_games(
        &mut self,
        input: &OverlayFrameInput,
        targets: [DesktopTarget; 2],
        trigger_state: [(bool, bool); 2],
        beams: &mut [Option<OverlayQuad>; 2],
        cursors: &mut [Option<OverlayQuad>; 2],
        dt: f32,
        output: &mut OverlayFrameOutput,
    ) {
        if !self.launcher.is_active() {
            return;
        }
        let eye = input.head.map_or([0.0; 3], |head| head.position);
        let mut frame = self.launcher_input(input, dt);
        frame.trigger_rising = trigger_state.map(|(_, rising)| rising);
        frame.trigger_held = trigger_state.iter().any(|(pressed, _)| *pressed);
        for hand in [LEFT, RIGHT] {
            let DesktopTarget::Games { hit, pixel } = targets[hand] else {
                continue;
            };
            frame.pixels[hand] = Some(pixel);
            if trigger_state[hand].0 && self.pointer.hand() == hand {
                // The panel may be gone before this pull ends: it must not
                // turn into a click on the screen behind.
                self.pointer.arm_after_release();
            }
            let Some(aim) = input.aim[hand] else {
                continue;
            };
            if let Some((pose, length)) = geometry::beam_pose(aim.position, hit.point, eye) {
                beams[hand] = Some(OverlayQuad::new(BEAM, pose, [BEAM_WIDTH, length]));
            }
            if let Some(face) = geometry::billboard(hit.point, eye) {
                let normal = geometry::rotate(face.orientation, [0.0, 0.0, 1.0]);
                cursors[hand] = Some(OverlayQuad::new(
                    CURSOR,
                    RigidPose {
                        position: geometry::add(hit.point, geometry::scale(normal, CURSOR_LIFT)),
                        orientation: face.orientation,
                    },
                    [CURSOR_SIZE; 2],
                ));
            }
        }
        let face = self.games_image.as_ref().map(|image| image.face.clone());
        let done = self.launcher.step(&frame, face.as_deref());
        let controller = |hand: usize| {
            if hand == LEFT {
                ControllerId::LEFT
            } else {
                ControllerId::RIGHT
            }
        };
        for hand in [LEFT, RIGHT] {
            if done.entered[hand] {
                self.emit_haptic(output, controller(hand), 0.10, 5);
            }
        }
        if let Some((app_id, hand)) = done.launch {
            let desktop = self.desktop.as_ref();
            if desktop.is_some_and(|desktop| desktop.games().launch(app_id)) {
                self.emit_haptic(output, controller(hand), 0.35, 18);
                log::info!("SnailXR launcher: opening game {app_id}");
            }
        }
        if let Some(hand) = done.closed_by {
            self.emit_haptic(output, controller(hand), 0.26, 14);
        }
        self.draw_games(output);
    }

    fn draw_games(&self, output: &mut OverlayFrameOutput) {
        let Some(image) = &self.games_image else {
            return;
        };
        let Some(placed) = self.launcher.placed(&image.face, self.reduce_motion) else {
            return;
        };
        if placed.opacity <= 0.01 {
            return;
        }
        if self.glass_blur && placed.opacity > 0.25 {
            let used = placed.crop[2] * game_launcher::PANEL_WIDTH as f32;
            for (rect, radius) in image.face.glass() {
                if output.glass_blur_quads.len() < MAX_GLASS_BLUR_QUADS {
                    output.glass_blur_quads.push(
                        Self::subrect_blur_quad(
                            placed.pose,
                            placed.size,
                            (used as u32, game_launcher::PANEL_HEIGHT),
                            rect,
                            radius,
                        )
                        .with_opacity(placed.opacity),
                    );
                }
            }
        }
        output.quads.push(
            OverlayQuad::new(GAMES, placed.pose, placed.size)
                .with_crop(placed.crop)
                .with_opacity(placed.opacity),
        );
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
            .map(|v| {
                v.monitors
                    .iter()
                    .filter(|m| !m.is_standable())
                    .map(|m| (m.id, m.name.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let standable_source_id = view
            .as_ref()
            .and_then(|v| v.standable_source())
            .map(|m| m.id);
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
            standable_source_id,
            active_source,
            keyboard_visible: self.keyboard_presence.is_showing_or_shown(),
            gamepad_mode: self.gamepad_mode,
            gamepad_available: view.as_ref().is_some_and(|v| v.gamepad_available),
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

    fn set_gamepad_mode(&mut self, on: bool, output: &mut OverlayFrameOutput) {
        if self.gamepad_mode == on {
            return;
        }
        let available = self.desktop.as_ref().is_some_and(|d| d.gamepad_available());
        let next = on && available;
        if self.gamepad_mode == next {
            return;
        }
        self.gamepad_mode = next;
        self.renderer.set_gamepad_mode(next);
        if next {
            self.release_desktop_pointer();
            self.release_keyboard();
        }
        self.emit_haptic(output, ControllerId::LEFT, 0.42, 24);
        self.emit_haptic(output, ControllerId::RIGHT, 0.42, 24);
        if let Some(ex) = &self.overlay_ex {
            let lang = self.ui_language;
            let (title, body) = if next {
                (
                    snail_ui::TextId::GamepadModeOnTitle.text(lang),
                    snail_ui::TextId::GamepadModeOnBody.text(lang),
                )
            } else {
                (
                    snail_ui::TextId::GamepadModeOffTitle.text(lang),
                    snail_ui::TextId::GamepadModeOffBody.text(lang),
                )
            };
            ex.push_toast(crate::overlay_ex::VrNotificationItem {
                id: 0,
                timeout_ms: 3500,
                urgency: 0,
                app_name: "SnailXR".to_owned(),
                title: title.to_owned(),
                body: body.to_owned(),
                received_at: std::time::Instant::now(),
            });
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
            Act::ToggleGamepad => {
                self.set_gamepad_mode(!self.gamepad_mode, output);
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
            if matches!(quad.layer, KEYBOARD | KEYBOARD_BUBBLE | TOOLBAR | GAMES) {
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

    fn place_standalone_keyboard(&mut self, input: &OverlayFrameInput) {
        let head = input.head.unwrap_or(RigidPose::IDENTITY);
        let (pose, size) = geometry::standalone_keyboard_in_gaze(head, keyboard::KEYBOARD_ASPECT);
        self.standalone_keyboard_pose = pose;
        self.standalone_keyboard_size = size;
        self.standalone_keyboard_generation = Some(input.reference_space_generation);
    }

    fn open_standalone_keyboard(&mut self, input: &OverlayFrameInput, now_s: f64) {
        let was_open = self.standalone_keyboard;
        self.standalone_keyboard = true;
        self.standalone_keyboard_grab = None;
        if !was_open
            || self.standalone_keyboard_generation != Some(input.reference_space_generation)
        {
            self.place_standalone_keyboard(input);
        }
        self.keyboard_presence.show(now_s);
        self.sync_keyboard_visual();
    }

    fn close_standalone_keyboard(&mut self, emit_dismiss: bool) {
        if emit_dismiss {
            if let (Some(session_id), Some(desktop)) =
                (self.keyboard.app_text_session(), &self.desktop)
            {
                desktop.push_text_input_event(
                    session_id,
                    snail_protocol::TextInputAction::Dismiss,
                    String::new(),
                );
            }
        }
        self.standalone_keyboard = false;
        self.standalone_keyboard_grab = None;
        self.begin_hide_keyboard();
    }

    /// Emits only the `KEYBOARD` quad (plus optional glass blur) for the
    /// standalone floating VR keyboard, without leaving a collapsed orb behind.
    fn push_standalone_keyboard_quad(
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
    }

    /// Two-handed laser interaction for the standalone floating VR keyboard.
    fn point_standalone_keyboard(
        &mut self,
        input: &OverlayFrameInput,
        anchor: KeyboardAnchor,
        presence: PresenceFrame,
        hits: [Option<(geometry::QuadHit, [f32; 2])>; 2],
        dt: f32,
        output: &mut OverlayFrameOutput,
    ) {
        let mut beams: [Option<OverlayQuad>; 2] = [None, None];
        let mut cursors: [Option<OverlayQuad>; 2] = [None, None];
        let eye = input.head.map_or([0.0; 3], |head| head.position);

        let mut trigger_state = [(false, false); 2];
        for hand in [LEFT, RIGHT] {
            if input.focused && input.aim[hand].is_some() {
                let raw = input.inputs[hand].map_or(0.0, |c| c.trigger);
                trigger_state[hand] = self.hand_triggers[hand].update(raw);
            } else {
                self.hand_triggers[hand].reset();
            }
        }

        if presence.accepts_keyboard_input {
            let kbd_normal = geometry::rotate(anchor.kbd_pose.orientation, [0.0, 0.0, 1.0]);
            let mut hide_triggered = false;
            for hand in [LEFT, RIGHT] {
                let entry_blocked = self.vr_entry_blocked_mask[hand];
                let (pressed, _) = trigger_state[hand];
                let trigger_now = pressed && (entry_blocked & ENTRY_MASK_TRIGGER == 0);
                if let Some((hit, pixel)) = hits[hand] {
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

        for hand in [LEFT, RIGHT] {
            let (beam_layer, cursor_layer) = if hand == LEFT {
                (BEAM, CURSOR)
            } else {
                (BEAM_2, CURSOR_2)
            };
            if let Some(mut beam) = beams[hand] {
                beam.layer = beam_layer;
                output.quads.push(beam);
            }
            if let Some(mut cursor) = cursors[hand] {
                cursor.layer = cursor_layer;
                output.quads.push(cursor);
            }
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

        // 3d. The game launcher, in front of the screen (`GAME_LAUNCHER_V1`).
        if !in_vr_overlay {
            self.step_games(
                input,
                targets,
                trigger_state,
                &mut beams,
                &mut cursors,
                dt,
                output,
            );
        }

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
            let max_hz = refresh
                .supported()
                .iter()
                .copied()
                .filter(|r| r.is_finite() && *r >= 45.0)
                .fold(
                    if refresh.current_hz.is_finite() && refresh.current_hz >= 45.0 {
                        refresh.current_hz
                    } else {
                        0.0
                    },
                    f32::max,
                );
            if max_hz >= 45.0 {
                let millihz = (max_hz * 1_000.0).round() as u32;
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

#[allow(clippy::too_many_arguments)]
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
    games: Option<(game_launcher::Placed, &game_launcher::Face)>,
) -> [DesktopTarget; 2] {
    if !input.focused {
        return [DesktopTarget::Nothing; 2];
    }
    [LEFT, RIGHT].map(|hand| {
        let Some(aim) = input.aim[hand] else {
            return DesktopTarget::Nothing;
        };
        let dir = geometry::rotate(aim.orientation, [0.0, 0.0, -1.0]);
        if let Some((hit, pixel)) =
            games.and_then(|(placed, face)| placed.hit(face, aim.position, dir))
        {
            return DesktopTarget::Games { hit, pixel };
        }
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

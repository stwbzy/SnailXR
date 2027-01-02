//! Desktop mode (UX-11): the monitor captured by `snail-capture` (Canal C,
//! UX-10) or, as an automatic zero-root fallback, `xdg-desktop-portal` +
//! PipeWire (`P1-09`) becomes a mono stream whenever no VR application is
//! connected (or when the in-VR desktop overlay/layer is open).
//!
//! - [`DesktopLink`] is shared by the frame host and the control loop: the
//!   sources the headset may pick, which one it asked for, the active
//!   [`CaptureMethod`], and whether the current session understands desktop
//!   content (`DESKTOP_V1`).
//! - [`DesktopCapture`] lives on the frame-host thread. It talks to the KMS
//!   helper (or falls back automatically to `xdg-desktop-portal` + PipeWire),
//!   imports the scanout/DMA-BUF (or SHM) buffers into the encoder's Vulkan
//!   device and hands out the newest captured frame.
//!
//! The KMS helper only exports buffers; reading them happens here, in one
//! measured GPU pass that samples the buffer straight into the encoder's
//! NV12 surface right after the vblank (ADR-0010).

use std::collections::HashMap;
use std::io;
use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use snail_gpu::{
    DesktopCompose, DesktopCursor, ExportedDmaBufRgba, GpuDevice, ZeroCopyVideoSession,
};
use snail_local_ipc::portal_capture::{
    PortalCaptureConfig, PortalCaptureEvent, PortalCaptureHandle, PortalShmFrame,
};
use snail_local_ipc::{
    BufferInfo, CaptureClient, CaptureEvent, CaptureFrame, CaptureRequest, CaptureStatus,
    OutputInfo, RegisterImageMsg,
};
use snail_protocol::{
    DesktopLayerConfig, Sequence, Source, SourceKind, MAX_SOURCES, MAX_SOURCE_NAME_BYTES,
};

use crate::dashboard_overlay::{
    DashboardOverlayHost, DashboardOverlayHub, STANDABLE_DEFAULT_SIZE, STANDABLE_SOURCE_ID,
    STANDABLE_SOURCE_NAME,
};
use crate::desktop_layer::LayerMailbox;
use crate::monitor_layout::MonitorLayout;

/// Image IDs of captured DMA-BUF buffers in the encoder's image table. VR
/// applications and overlay uploads use other ranges.
const DESKTOP_IMAGE_BASE: u64 = 0x4000_0000_0000_0000;
/// Image IDs of double-buffered SHM fallback upload slots (PipeWire MemFd/MemPtr).
const DESKTOP_SHM_IMAGE_BASE: u64 = 0x4800_0000_0000_0000;
/// Widest and tallest desktop stream (the server's advertised limits).
pub const MAX_DESKTOP_STREAM: (u32, u32) = (4_096, 2_160);
/// Wait between attempts to reach the KMS helper.
const RECONNECT_INTERVAL: Duration = Duration::from_secs(2);
/// Wait between retries after a portal error or user cancellation.
const PORTAL_RETRY_INTERVAL: Duration = Duration::from_secs(5);
/// Canal C / Portal events handled per frame-host turn.
const MAX_EVENTS_PER_POLL: usize = 32;
/// Environment variable overriding backend selection (`auto` | `kms` | `portal`).
pub const CAPTURE_BACKEND_ENV: &str = "SNAILXR_CAPTURE_BACKEND";

/// Active desktop capture backend exposed in status/events.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CaptureMethod {
    #[default]
    None,
    Kms,
    PortalPipeWire,
}

impl CaptureMethod {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Kms => "kms",
            Self::PortalPipeWire => "portal_pipewire",
        }
    }
}

/// Configured desktop capture backend policy (`SNAILXR_CAPTURE_BACKEND`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CaptureBackendPreference {
    /// Primary KMS (`snail-capture`), automatic fallback to `xdg-desktop-portal`
    /// + PipeWire when unavailable or `NotPrivileged`.
    #[default]
    Auto,
    /// Only KMS (`snail-capture`), never invoke the portal.
    KmsOnly,
    /// Skip KMS and always use `xdg-desktop-portal` + PipeWire.
    PortalOnly,
}

impl CaptureBackendPreference {
    pub fn from_env() -> Self {
        let val = std::env::var(CAPTURE_BACKEND_ENV).ok();
        Self::from_env_value(val.as_deref())
    }

    pub fn from_env_value(raw: Option<&str>) -> Self {
        match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("portal" | "pipewire" | "portal_pipewire" | "portal-pipewire") => Self::PortalOnly,
            Some("kms" | "drm") => Self::KmsOnly,
            _ => Self::Auto,
        }
    }
}

/// Pure backend selection decision for one capture poll turn (unit-testable).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BackendDecision {
    /// Use or try connecting to KMS (`snail-capture`).
    UseKms,
    /// Start or keep driving the `xdg-desktop-portal` + PipeWire fallback.
    UsePortal,
    /// No backend active right now (idle or waiting for retry backoff).
    Idle,
}

/// Decides which capture backend should run on the current poll turn.
pub const fn decide_capture_backend(
    preference: CaptureBackendPreference,
    kms_connected: bool,
    kms_fallback_active: bool,
    portal_running: bool,
    capture_wanted: bool,
) -> BackendDecision {
    match preference {
        CaptureBackendPreference::KmsOnly => BackendDecision::UseKms,
        CaptureBackendPreference::PortalOnly => {
            if capture_wanted || portal_running {
                BackendDecision::UsePortal
            } else {
                BackendDecision::Idle
            }
        }
        CaptureBackendPreference::Auto => {
            if portal_running {
                BackendDecision::UsePortal
            } else if kms_connected {
                BackendDecision::UseKms
            } else if kms_fallback_active && capture_wanted {
                BackendDecision::UsePortal
            } else {
                BackendDecision::UseKms
            }
        }
    }
}

/// One monitor the headset may show.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DesktopSource {
    /// The CRTC ID: nonzero and stable while the monitor stays connected.
    pub id: u32,
    pub width: u32,
    pub height: u32,
    pub refresh_millihz: u32,
    pub name: String,
}

impl DesktopSource {
    fn from_output(output: &OutputInfo) -> Self {
        let mut name = if output.name.is_empty() {
            format!("Monitor {}", output.crtc_id)
        } else {
            output.name.clone()
        };
        while name.len() > MAX_SOURCE_NAME_BYTES {
            name.pop();
        }
        Self {
            id: output.crtc_id,
            width: output.width,
            height: output.height,
            refresh_millihz: output.refresh_millihz,
            name,
        }
    }

    /// Wire form for a `SourceList`.
    pub fn wire(&self) -> Source<'_> {
        let kind = if self.id == STANDABLE_SOURCE_ID {
            SourceKind::Window
        } else {
            SourceKind::Monitor
        };
        Source {
            id: self.id,
            kind,
            width: self.width,
            height: self.height,
            refresh_millihz: self.refresh_millihz,
            name: &self.name,
        }
    }
}

/// What the control loop sends in a `SourceList`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SourceListing {
    /// Changes whenever `sources` or `active` change.
    pub revision: u64,
    pub sources: Vec<DesktopSource>,
    /// Source being streamed or about to be.
    pub active: Option<u32>,
}

/// In-VR desktop overlay pose and visibility reported by the headset
/// (`DESKTOP_OVERLAY_V1`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DesktopOverlayState {
    pub visible: bool,
    pub source_id: u32,
    pub position: [f32; 3],
    pub orientation: [f32; 4],
    pub size: [f32; 2],
}

impl Default for DesktopOverlayState {
    fn default() -> Self {
        Self {
            visible: false,
            source_id: 0,
            position: [0.0; 3],
            orientation: [0.0, 0.0, 0.0, 1.0],
            size: [1.4, 0.7875],
        }
    }
}

/// Size and bitrate of the desktop video (settings 22 and 23).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DesktopVideoSettings {
    /// Output height, or `None` for the monitor's own size.
    pub target_height: Option<u32>,
    pub bitrate_kbps: u32,
}

impl Default for DesktopVideoSettings {
    fn default() -> Self {
        Self {
            target_height: None,
            bitrate_kbps: snail_protocol::DESKTOP_BITRATE_DEFAULT_KBPS,
        }
    }
}

/// Most pictures of the monitor per second while the wearer sleeps.
const RESTING_FPS: u16 = 24;

#[derive(Debug, Default)]
struct LinkState {
    monitors: Vec<DesktopSource>,
    standable_available: bool,
    standable_size: Option<(u32, u32)>,
    listing: SourceListing,
    capture_method: CaptureMethod,
    requested: Option<u32>,
    session_desktop: bool,
    in_desktop: bool,
    overlay: DesktopOverlayState,
    last_overlay_sequence: Option<Sequence>,
    /// The session negotiated `DESKTOP_LAYER_V1`.
    session_layer: bool,
    /// The session negotiated a protocol minor (`>= DESKTOP_LAYER_AV1_MINOR`)
    /// whose `DesktopLayerStream` decoder accepts `CodecId::AV1`.
    session_layer_av1: bool,
    /// The headset reported that `DESKTOP_LAYER_V1` cannot be presented on its runtime.
    layer_disabled_by_client: bool,
    /// Monotonic counter bumped on every `set_session_layer` call so the frame
    /// host always notices a new session even if it reconnects before the host
    /// closed the previous session's `LayerEncoder`.
    layer_session_generation: u64,
    /// Bumped each time the headset opens the in-VR desktop, so the frame host
    /// also notices a close and reopen that fell between two of its polls.
    overlay_openings: u64,
    /// Layer stream the frame host runs (`None` = composite into the eyes).
    layer: Option<DesktopLayerConfig>,
    /// `DesktopLayerStream` the control loop still has to send.
    unsent_layer: Option<Option<DesktopLayerConfig>>,
    video: DesktopVideoSettings,
    /// The wearer sleeps.
    resting: bool,
    layout: MonitorLayout,
    layout_updated_at: Option<Instant>,
    layout_refreshing: bool,
}

impl LinkState {
    fn rebuild_listing(&mut self, mut active: Option<u32>) -> bool {
        let mut sources = Vec::with_capacity(
            self.monitors
                .len()
                .saturating_add(usize::from(self.standable_available))
                .min(MAX_SOURCES),
        );
        let max_monitors = if self.standable_available {
            MAX_SOURCES.saturating_sub(1)
        } else {
            MAX_SOURCES
        };
        sources.extend(self.monitors.iter().take(max_monitors).cloned());
        if self.standable_available {
            let (width, height) = self.standable_size.unwrap_or(STANDABLE_DEFAULT_SIZE);
            sources.push(DesktopSource {
                id: STANDABLE_SOURCE_ID,
                width: width.max(64),
                height: height.max(64),
                refresh_millihz: 60_000,
                name: STANDABLE_SOURCE_NAME.to_owned(),
            });
        } else {
            if self.requested == Some(STANDABLE_SOURCE_ID) {
                self.requested = self.monitors.first().map(|m| m.id);
            }
            if active == Some(STANDABLE_SOURCE_ID) {
                active = self.monitors.first().map(|m| m.id);
            }
        }
        let changed = self.listing.sources != sources || self.listing.active != active;
        if changed {
            self.listing = SourceListing {
                revision: self.listing.revision.wrapping_add(1).max(1),
                sources,
                active,
            };
        }
        changed
    }

    fn apply_overlay(&mut self, overlay: DesktopOverlayState) {
        if self.overlay.visible != overlay.visible {
            crate::open_trace::visibility(overlay.visible);
            if overlay.visible {
                self.overlay_openings = self.overlay_openings.wrapping_add(1);
            }
        }
        self.overlay = overlay;
    }
}

/// State shared by the frame host and the control loop.
#[derive(Debug, Default)]
pub struct DesktopLink {
    state: std::sync::Arc<Mutex<LinkState>>,
    layer_frames: LayerMailbox,
}

impl DesktopLink {
    fn lock(&self) -> std::sync::MutexGuard<'_, LinkState> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// The current session negotiated `DESKTOP_V1` (false between sessions).
    pub fn set_session_desktop(&self, desktop: bool) {
        let mut state = self.lock();
        state.session_desktop = desktop;
        if !desktop {
            state.requested = None;
            state.overlay = DesktopOverlayState::default();
            state.last_overlay_sequence = None;
            state.session_layer = false;
            state.session_layer_av1 = false;
            state.resting = false;
        }
    }

    /// The current session negotiated `DESKTOP_LAYER_V1` (false between
    /// sessions). A new session starts without a layer stream.
    pub fn set_session_layer(&self, layer: bool) {
        let mut state = self.lock();
        state.session_layer = layer;
        state.session_layer_av1 = false;
        state.layer_disabled_by_client = false;
        state.layer_session_generation = state.layer_session_generation.wrapping_add(1);
        state.unsent_layer = None;
        state.layer = None;
        drop(state);
        self.layer_frames.clear();
    }

    /// Whether the connected headset's protocol minor accepts `CodecId::AV1`
    /// in `DesktopLayerStream`. Call after [`Self::set_session_layer`].
    pub fn set_session_layer_av1(&self, allow_av1: bool) {
        self.lock().session_layer_av1 = allow_av1;
    }

    /// True when the active layer session accepts `CodecId::AV1` on
    /// `DesktopLayerStream`. Older clients (`< DESKTOP_LAYER_AV1_MINOR`)
    /// reject AV1 on the layer stream and must receive HEVC/AVC instead.
    pub fn layer_av1_allowed(&self) -> bool {
        let state = self.lock();
        state.session_layer && state.session_layer_av1
    }

    /// Marks the native desktop layer unavailable until the session ends or
    /// the headset reports `DesktopLayerState::Ready`, so the server composites
    /// the desktop quad into the eyes.
    pub fn disable_layer_for_session(&self) {
        let mut state = self.lock();
        if state.layer_disabled_by_client {
            return;
        }
        state.layer_disabled_by_client = true;
        if state.layer.take().is_some() {
            state.unsent_layer = Some(None);
        }
        drop(state);
        self.layer_frames.clear();
    }

    /// Re-enables the native desktop layer after a transient client fallback
    /// once the headset reports `DesktopLayerState::Ready`. Returns `true`
    /// when the layer transitioned from disabled back to usable.
    pub fn restore_layer_for_session(&self) -> bool {
        let mut state = self.lock();
        if !state.session_layer || !state.layer_disabled_by_client {
            return false;
        }
        state.layer_disabled_by_client = false;
        state.layer_session_generation = state.layer_session_generation.wrapping_add(1);
        state.layer = None;
        drop(state);
        self.layer_frames.clear();
        true
    }

    /// Generation incremented whenever the layer-capable session changes.
    pub fn layer_session_generation(&self) -> u64 {
        self.lock().layer_session_generation
    }

    /// The in-VR desktop can travel as its own layer stream: the session
    /// negotiated `DESKTOP_LAYER_V1` and the headset did not reject it. The
    /// encoder stays open while the desktop is hidden (nothing is captured or
    /// encoded), so opening the desktop only waits for a fresh frame.
    pub fn layer_usable(&self) -> bool {
        let state = self.lock();
        state.session_desktop && state.session_layer && !state.layer_disabled_by_client
    }

    /// [`Self::layer_usable`] while the headset shows the desktop.
    #[cfg(test)]
    pub fn layer_wanted(&self) -> bool {
        self.layer_usable() && self.overlay_visible()
    }

    /// Times the headset opened the in-VR desktop.
    pub fn overlay_openings(&self) -> u64 {
        self.lock().overlay_openings
    }

    /// The frame host started (`Some`) or stopped (`None`) the layer stream;
    /// queues the `DesktopLayerStream` for the control loop.
    pub fn set_layer(&self, layer: Option<DesktopLayerConfig>) {
        let mut state = self.lock();
        if state.layer == layer {
            return;
        }
        state.layer = layer;
        state.unsent_layer = Some(layer);
        drop(state);
        self.layer_frames.clear();
    }

    /// The layer stream running now.
    pub fn layer(&self) -> Option<DesktopLayerConfig> {
        self.lock().layer
    }

    /// The `DesktopLayerStream` to send, if one is pending.
    pub fn take_unsent_layer(&self) -> Option<Option<DesktopLayerConfig>> {
        self.lock().unsent_layer.take()
    }

    /// Frames of the layer stream, from the frame host to the network thread.
    pub fn layer_frames(&self) -> &LayerMailbox {
        &self.layer_frames
    }

    /// Size and bitrate of the desktop video (settings 22 and 23).
    pub fn video_settings(&self) -> DesktopVideoSettings {
        self.lock().video
    }

    pub fn set_video_settings(&self, video: DesktopVideoSettings) {
        self.lock().video = video;
    }

    pub fn set_resting(&self, resting: bool) {
        self.lock().resting = resting;
    }

    /// `fps` for the capture of the monitor, less while the wearer sleeps:
    /// enough to follow a film, and fewer pictures to decode.
    pub fn capture_fps(&self, fps: u16) -> u16 {
        if self.lock().resting {
            fps.min(RESTING_FPS)
        } else {
            fps
        }
    }

    pub fn session_desktop(&self) -> bool {
        self.lock().session_desktop
    }

    /// The frame host streams desktop content right now.
    pub fn in_desktop(&self) -> bool {
        self.lock().in_desktop
    }

    /// Updates the in-VR desktop overlay pose and visibility (`DESKTOP_OVERLAY_V1`).
    pub fn set_overlay(&self, overlay: DesktopOverlayState) {
        self.lock().apply_overlay(overlay);
    }

    /// Sequence-checked overlay update shared by TCP and UDP handlers so stale
    /// in-flight UDP drag packets can never overwrite a newer TCP close or grab release.
    /// Returns `true` when applied.
    pub fn set_overlay_sequenced(&self, sequence: Sequence, overlay: DesktopOverlayState) -> bool {
        let mut state = self.lock();
        let newer = state
            .last_overlay_sequence
            .is_none_or(|last| sequence.is_newer_than(last));
        if !newer {
            return false;
        }
        state.last_overlay_sequence = Some(sequence);
        state.apply_overlay(overlay);
        true
    }

    /// Latest in-VR desktop overlay state reported by the headset.
    pub fn overlay(&self) -> DesktopOverlayState {
        self.lock().overlay
    }

    /// True when the headset wants the desktop overlay composited inside VR.
    pub fn overlay_visible(&self) -> bool {
        let state = self.lock();
        state.session_desktop && state.overlay.visible
    }

    /// True when desktop pointer input (`POINTER_V1`) should be injected into `uinput`:
    /// either in standalone desktop mode or while the in-VR desktop overlay is open.
    pub fn pointer_active(&self) -> bool {
        let state = self.lock();
        state.in_desktop || (state.session_desktop && state.overlay.visible)
    }

    fn set_in_desktop(&self, in_desktop: bool) {
        self.lock().in_desktop = in_desktop;
    }

    /// Active desktop capture backend (`"kms"`, `"portal_pipewire"`, or `"none"`).
    pub fn capture_method(&self) -> CaptureMethod {
        self.lock().capture_method
    }

    /// Updates the active desktop capture backend. If a source listing has
    /// already been published (`revision > 0`), bumps the listing revision so
    /// event listeners immediately receive the updated `Event::Desktop`.
    pub fn set_capture_method(&self, method: CaptureMethod) {
        let mut state = self.lock();
        if state.capture_method != method {
            state.capture_method = method;
            if state.listing.revision > 0 {
                state.listing.revision = state.listing.revision.wrapping_add(1).max(1);
            }
        }
    }

    /// Listing newer than `revision`, if any.
    pub fn listing_since(&self, revision: u64) -> Option<SourceListing> {
        let state = self.lock();
        (state.listing.revision != revision).then(|| state.listing.clone())
    }

    /// The headset asked for `source_id`. False when it is not listed.
    pub fn request(&self, source_id: u32) -> bool {
        let mut state = self.lock();
        let known = state
            .listing
            .sources
            .iter()
            .any(|source| source.id == source_id);
        if known {
            state.requested = Some(source_id);
        }
        known
    }

    pub fn take_request(&self) -> Option<u32> {
        self.lock().requested.take()
    }

    pub fn publish(&self, sources: Vec<DesktopSource>, active: Option<u32>) {
        let should_refresh = {
            let mut state = self.lock();
            state.monitors = sources;
            let changed = state.rebuild_listing(active);
            let multi = state.monitors.len() > 1;
            let stale = state
                .layout_updated_at
                .is_none_or(|at| at.elapsed() >= Duration::from_secs(5));
            if multi && (changed || stale) && !state.layout_refreshing {
                state.layout_refreshing = true;
                true
            } else {
                false
            }
        };
        if should_refresh {
            self.spawn_layout_refresh();
        }
    }

    /// Shows or hides the virtual Standable VR dashboard source in `SourceList`.
    pub fn set_standable_available(&self, available: bool) {
        let mut state = self.lock();
        if state.standable_available == available {
            return;
        }
        state.standable_available = available;
        let active = state.listing.active;
        state.rebuild_listing(active);
    }

    /// True while Standable is the active body tracking source and its panel is listed.
    pub fn standable_available(&self) -> bool {
        self.lock().standable_available
    }

    /// Updates the reported resolution of Standable's dashboard panel.
    pub fn set_standable_size(&self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        let mut state = self.lock();
        let next = Some((width, height));
        if state.standable_size == next {
            return;
        }
        state.standable_size = next;
        if state.standable_available {
            let active = state.listing.active;
            state.rebuild_listing(active);
        }
    }

    /// True when the headset's active virtual monitor source is Standable's VR panel.
    pub fn is_standable_selected(&self) -> bool {
        let state = self.lock();
        state.standable_available
            && (state.listing.active == Some(STANDABLE_SOURCE_ID)
                || state.requested == Some(STANDABLE_SOURCE_ID))
    }

    /// Explicitly sets the multi-monitor pointer layout (used by tests or synchronous refresh).
    pub fn set_monitor_layout(&self, layout: MonitorLayout) {
        let mut state = self.lock();
        state.layout = layout;
        state.layout_updated_at = Some(Instant::now());
        state.layout_refreshing = false;
    }

    /// Returns the currently active desktop source ID, if any.
    pub fn active_source_id(&self) -> Option<u32> {
        self.lock().listing.active
    }

    /// Maps monitor-local pointer `(u, v)` coordinates for `source_id` into
    /// combined virtual-desktop `(u, v)` coordinates for Linux `/dev/uinput`.
    pub fn map_pointer_uv(&self, source_id: u32, u: f32, v: f32) -> (f32, f32) {
        let (target_id, connector_name, layout, should_refresh) = {
            let mut state = self.lock();
            // When in overlay follow-active mode (`overlay.source_id == 0`) or
            // standalone desktop mode, prefer the server's currently streamed active monitor.
            let target_id = if (state.in_desktop || state.overlay.source_id == 0)
                && state.listing.active.is_some()
            {
                state.listing.active.unwrap_or(source_id)
            } else if source_id != 0 && state.listing.sources.iter().any(|s| s.id == source_id) {
                source_id
            } else {
                state.listing.active.unwrap_or(source_id)
            };
            let name = state
                .listing
                .sources
                .iter()
                .find(|s| s.id == target_id)
                .map(|s| s.name.clone())
                .unwrap_or_default();
            let refresh = state.listing.sources.len() > 1
                && state
                    .layout_updated_at
                    .is_none_or(|at| at.elapsed() >= Duration::from_secs(5))
                && !state.layout_refreshing;
            if refresh {
                state.layout_refreshing = true;
            }
            (target_id, name, state.layout.clone(), refresh)
        };
        if should_refresh {
            self.spawn_layout_refresh();
        }
        let _ = target_id;
        layout.map_uv(&connector_name, u, v)
    }

    fn spawn_layout_refresh(&self) {
        let shared = std::sync::Arc::clone(&self.state);
        let _ = std::thread::Builder::new()
            .name("snailxr-mon-layout".into())
            .spawn(move || {
                let detected = MonitorLayout::detect();
                let mut state = shared.lock().unwrap_or_else(|poison| poison.into_inner());
                state.layout = detected;
                state.layout_updated_at = Some(Instant::now());
                state.layout_refreshing = false;
            });
    }
}

/// Encoded size for a `width x height` desktop: the same size when it fits
/// (one output pixel per desktop pixel), else scaled down to the limits.
/// Width is a multiple of 4 and height of 2, as the encoder needs.
pub fn desktop_stream_size(width: u32, height: u32) -> (u32, u32) {
    let (max_w, max_h) = MAX_DESKTOP_STREAM;
    let scale = (f64::from(max_w) / f64::from(width.max(1)))
        .min(f64::from(max_h) / f64::from(height.max(1)))
        .min(1.0);
    let w = (f64::from(width) * scale) as u32 / 4 * 4;
    let h = (f64::from(height) * scale) as u32 / 2 * 2;
    (w.max(64), h.max(64))
}

/// Buffer the helper registered and this side imported.
#[derive(Clone, Copy, Debug)]
struct Imported {
    image_id: u64,
    width: u32,
    height: u32,
}

/// Why the desktop cannot be shown; logged once per change.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DesktopIssue {
    /// No helper listens on the socket.
    HelperMissing,
    Helper(CaptureStatus),
    /// A buffer format or modifier this GPU cannot sample.
    Unsupported(String),
    /// The helper stopped talking.
    Disconnected(String),
    /// The xdg-desktop-portal / PipeWire fallback encountered an error.
    Portal(String),
}

/// Double-buffered host-visible Vulkan DMA-BUF pool for PipeWire SHM fallback
/// frames (`SPA_DATA_MemFd` / `SPA_DATA_MemPtr`).
struct ShmUploadPool {
    width: u32,
    height: u32,
    drm_format: u32,
    slots: [ExportedDmaBufRgba; 2],
    next_slot: usize,
    registered: bool,
}

impl ShmUploadPool {
    fn create(gpu: &GpuDevice, width: u32, height: u32, drm_format: u32) -> Result<Self, String> {
        let s0 =
            ExportedDmaBufRgba::create_host_upload_for_drm_format(gpu, width, height, drm_format)
                .map_err(|e| format!("SHM slot 0 alloc: {e}"))?;
        let s1 =
            ExportedDmaBufRgba::create_host_upload_for_drm_format(gpu, width, height, drm_format)
                .map_err(|e| format!("SHM slot 1 alloc: {e}"))?;
        Ok(Self {
            width,
            height,
            drm_format,
            slots: [s0, s1],
            next_slot: 0,
            registered: false,
        })
    }

    fn matches(&self, width: u32, height: u32, drm_format: u32) -> bool {
        self.width == width && self.height == height && self.drm_format == drm_format
    }

    fn slot_image_id(slot: usize) -> u64 {
        DESKTOP_SHM_IMAGE_BASE + slot as u64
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
            let image_id = Self::slot_image_id(idx);
            let (msg, fd) = slot
                .export_dmabuf(image_id)
                .map_err(|e| format!("SHM export slot {idx}: {e}"))?;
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

    fn upload_next(&mut self, pixels: &[u8], stride: usize) -> Result<u64, String> {
        let slot_idx = self.next_slot;
        self.next_slot = (self.next_slot + 1) % self.slots.len();
        self.slots[slot_idx]
            .write_strided_pixels(pixels, stride)
            .map_err(|e| format!("SHM upload: {e}"))?;
        Ok(Self::slot_image_id(slot_idx))
    }
}

/// Cached PipeWire DMA-BUF descriptor + fd kept so `DesktopCapture::restart`
/// can re-register buffers into a newly opened `LayerEncoder` without
/// re-prompting the portal.
struct PortalCachedDmaBuf {
    info: BufferInfo,
    vk_format: u32,
    fd: OwnedFd,
}

/// The newest frame ready to encode.
#[derive(Clone, Copy, Debug)]
pub struct DesktopFrame {
    pub compose: DesktopCompose,
}

/// Encoder sessions the captured buffers are imported into: the main stream
/// and, while it runs, the native desktop layer.
pub struct CaptureTargets<'a> {
    pub main: &'a mut ZeroCopyVideoSession,
    pub layer: Option<&'a mut ZeroCopyVideoSession>,
}

pub(crate) enum LayerRegisterOutcome {
    Ok,
    LayerFailed(String),
}

impl CaptureTargets<'_> {
    pub(crate) fn register(
        &mut self,
        msg: &RegisterImageMsg,
        fd: std::os::fd::OwnedFd,
    ) -> Result<LayerRegisterOutcome, String> {
        let layer_fd = match self.layer {
            Some(_) => Some(fd.try_clone().map_err(|error| error.to_string())?),
            None => None,
        };
        self.main
            .register_image(msg, fd)
            .map_err(|error| error.to_string())?;
        if let (Some(layer), Some(fd)) = (self.layer.as_deref_mut(), layer_fd) {
            if let Err(error) = layer.register_image(msg, fd) {
                return Ok(LayerRegisterOutcome::LayerFailed(format!(
                    "desktop layer: {error}"
                )));
            }
        }
        Ok(LayerRegisterOutcome::Ok)
    }

    pub(crate) fn unregister(&mut self, image_id: u64) {
        let _ = self.main.unregister_image(image_id);
        if let Some(layer) = self.layer.as_deref_mut() {
            let _ = layer.unregister_image(image_id);
        }
    }

    pub(crate) fn unregister_batch(&mut self, image_ids: &[u64]) {
        let _ = self.main.unregister_images_batch(image_ids);
        if let Some(layer) = self.layer.as_deref_mut() {
            let _ = layer.unregister_images_batch(image_ids);
        }
    }
}

/// Frame-host side of desktop capture (primary KMS Canal C + automatic
/// `xdg-desktop-portal` / PipeWire fallback).
pub struct DesktopCapture {
    socket: PathBuf,
    link: std::sync::Arc<DesktopLink>,
    preference: CaptureBackendPreference,
    client: Option<CaptureClient>,
    next_attempt: Instant,
    outputs: Vec<OutputInfo>,
    listing: Vec<OutputInfo>,
    /// Source chosen by the headset or the first lit monitor.
    selected: Option<u32>,
    /// CRTC the helper captures now, and at what rate.
    capturing: Option<(u32, u16)>,
    /// Earliest instant to retry `Start` after a helper error status.
    start_retry_after: Instant,
    imported: HashMap<u64, Imported>,
    latest: Option<DesktopFrame>,
    issue: Option<DesktopIssue>,
    warned_overlays: bool,
    layer_import_failed: Option<String>,
    /// True once KMS failed (`HelperMissing` or `NotPrivileged`) in `Auto` mode.
    kms_fallback_active: bool,
    /// Running `xdg-desktop-portal` + PipeWire fallback worker.
    portal: Option<PortalCaptureHandle>,
    /// True after portal reported `Ready` streams.
    portal_ready: bool,
    /// Earliest instant to retry opening a portal session after error/cancel.
    portal_retry_after: Instant,
    /// In-memory portal restore token so reopening VR desktop skips the picker.
    portal_restore_token: Option<String>,
    /// Active PipeWire DMA-BUFs retained for instant `restart()` re-registration.
    portal_dmabufs: HashMap<u64, PortalCachedDmaBuf>,
    /// Double-buffered Vulkan SHM upload pool when PipeWire delivers MemFd/MemPtr.
    shm_pool: Option<ShmUploadPool>,
    /// OpenVR dashboard overlay host (`dashboard.sock`, e.g. Standable VR UI).
    dashboard: Option<DashboardOverlayHost>,
    /// Cached synthetic `OutputInfo` describing Standable's VR panel when selected.
    standable_output: Option<OutputInfo>,
}

impl DesktopCapture {
    pub fn new(socket: PathBuf, link: std::sync::Arc<DesktopLink>) -> Self {
        Self::new_with_preference(socket, link, CaptureBackendPreference::from_env())
    }

    pub fn with_dashboard(
        mut self,
        socket: PathBuf,
        hub: std::sync::Arc<DashboardOverlayHub>,
    ) -> Self {
        let host = DashboardOverlayHost::new(socket, hub);
        self.standable_output = Some(host.output_info());
        self.dashboard = Some(host);
        self
    }

    pub fn new_with_preference(
        socket: PathBuf,
        link: std::sync::Arc<DesktopLink>,
        preference: CaptureBackendPreference,
    ) -> Self {
        let now = Instant::now();
        Self {
            socket,
            link,
            preference,
            client: None,
            next_attempt: now,
            outputs: Vec::new(),
            listing: Vec::new(),
            selected: None,
            capturing: None,
            start_retry_after: now,
            imported: HashMap::new(),
            latest: None,
            issue: None,
            warned_overlays: false,
            layer_import_failed: None,
            kms_fallback_active: preference == CaptureBackendPreference::PortalOnly,
            portal: None,
            portal_ready: false,
            portal_retry_after: now,
            portal_restore_token: None,
            portal_dmabufs: HashMap::new(),
            shm_pool: None,
            dashboard: None,
            standable_output: None,
        }
    }

    /// Currently configured backend policy.
    #[allow(dead_code)]
    pub fn preference(&self) -> CaptureBackendPreference {
        self.preference
    }

    /// Returns and clears any deferred layer DMA-BUF import failure so the frame
    /// host can fall back to eye compositing without interrupting main capture.
    pub fn take_layer_import_failed(&mut self) -> Option<String> {
        self.layer_import_failed.take()
    }

    /// The monitor (or virtual Standable dashboard panel) that desktop mode would stream.
    pub fn selected_output(&self) -> Option<&OutputInfo> {
        let id = self.selected?;
        if id == STANDABLE_SOURCE_ID && self.link.standable_available() {
            return self.standable_output.as_ref();
        }
        self.listing
            .iter()
            .find(|output| output.crtc_id == id && output.active)
    }

    /// Newest frame since the last call.
    pub fn take_frame(&mut self) -> Option<DesktopFrame> {
        self.latest.take()
    }

    /// Talks to the KMS helper, or falls back automatically to
    /// `xdg-desktop-portal` + PipeWire when `capture.sock` is unavailable or
    /// unprivileged (or when `SNAILXR_CAPTURE_BACKEND=portal`).
    /// With `capture = Some(max_fps)` the selected monitor is captured at most
    /// that often; with `None` capture stops and every imported buffer is
    /// released.
    pub fn poll(
        &mut self,
        gpu: &GpuDevice,
        session: &mut CaptureTargets<'_>,
        capture: Option<u16>,
    ) {
        if let Some(requested) = self.link.take_request() {
            let allow = requested != STANDABLE_SOURCE_ID || self.link.standable_available();
            if allow && self.selected != Some(requested) {
                self.selected = Some(requested);
                self.start_retry_after = Instant::now();
                self.latest = None;
                self.publish();
            }
        }
        if self.selected == Some(STANDABLE_SOURCE_ID) && !self.link.standable_available() {
            self.selected = self
                .listing
                .iter()
                .find(|output| output.active)
                .map(|output| output.crtc_id);
            self.latest = None;
            self.publish();
        }

        let standable_selected =
            self.selected == Some(STANDABLE_SOURCE_ID) && self.link.standable_available();
        let showing_standable = standable_selected && capture.is_some();

        if let Some(dash) = self.dashboard.as_mut() {
            dash.poll(gpu, session, showing_standable);
            if let Some(err) = dash.take_layer_import_failed() {
                self.layer_import_failed = Some(err);
            }
            let out = dash.output_info();
            self.link.set_standable_size(out.width, out.height);
            self.standable_output = Some(out);
            if showing_standable {
                if let Some(frame) = dash.take_frame() {
                    self.latest = Some(frame);
                }
            }
        }

        let monitor_capture = if standable_selected { None } else { capture };
        let decision = decide_capture_backend(
            self.preference,
            self.client.is_some(),
            self.kms_fallback_active,
            self.portal.is_some(),
            monitor_capture.is_some(),
        );
        match decision {
            BackendDecision::UsePortal => {
                // Keep an already-open portal alive when Standable is selected so
                // switching back to a monitor never re-prompts xdg-desktop-portal.
                let portal_fps = if standable_selected {
                    capture
                } else {
                    monitor_capture
                };
                self.poll_portal(gpu, session, portal_fps);
                if standable_selected {
                    // Discard monitor frames while Standable is showing.
                    if self.dashboard.is_some() {
                        // Latest was already populated from `dash.take_frame()` above only
                        // if a new Standable frame arrived; portal frames must not replace it.
                    }
                }
            }
            BackendDecision::Idle => {
                self.stop_portal(session);
            }
            BackendDecision::UseKms => {
                self.poll_kms(gpu, session, monitor_capture);
                if self.preference == CaptureBackendPreference::Auto
                    && self.client.is_none()
                    && self.kms_fallback_active
                    && monitor_capture.is_some()
                {
                    self.poll_portal(gpu, session, monitor_capture);
                }
            }
        }
    }

    fn poll_kms(
        &mut self,
        gpu: &GpuDevice,
        session: &mut CaptureTargets<'_>,
        capture: Option<u16>,
    ) {
        if self.client.is_none() {
            if Instant::now() < self.next_attempt {
                return;
            }
            self.next_attempt = Instant::now() + RECONNECT_INTERVAL;
            match CaptureClient::connect_timeout(&self.socket, Duration::from_millis(200))
                .and_then(|client| client.request(CaptureRequest::ListOutputs).map(|()| client))
            {
                Ok(client) => {
                    eprintln!(
                        "snail-server: desktop capture helper connected ({})",
                        self.socket.display()
                    );
                    self.client = Some(client);
                    self.kms_fallback_active = false;
                    self.capturing = None;
                    self.start_retry_after = Instant::now();
                    self.link.set_capture_method(CaptureMethod::Kms);
                    self.set_issue(None);
                }
                Err(_) => {
                    self.on_kms_connect_failed();
                    return;
                }
            }
        }
        if let Some(requested) = self.link.take_request() {
            if self.selected != Some(requested) {
                self.selected = Some(requested);
                self.start_retry_after = Instant::now();
                self.publish();
            }
        }
        let wanted = capture.map(|max_fps| {
            self.selected_output()
                .map(|output| (output.crtc_id, max_fps))
        });
        let result = match wanted {
            Some(Some((crtc_id, max_fps)))
                if self.capturing != Some((crtc_id, max_fps))
                    && Instant::now() >= self.start_retry_after =>
            {
                self.release_all(session);
                self.latest = None;
                self.capturing = Some((crtc_id, max_fps));
                crate::open_trace::mark("start", 4);
                self.request(CaptureRequest::Start { crtc_id, max_fps })
            }
            Some(_) => Ok(()),
            None if self.capturing.is_some() => {
                self.capturing = None;
                self.start_retry_after = Instant::now();
                self.latest = None;
                let result = self.request(CaptureRequest::Stop);
                self.release_all(session);
                result
            }
            None => {
                self.start_retry_after = Instant::now();
                Ok(())
            }
        };
        let result = result.and_then(|()| self.drain(gpu, session));
        if let Err(error) = result {
            self.disconnect(session, &error.to_string());
        }
    }

    fn poll_portal(
        &mut self,
        gpu: &GpuDevice,
        session: &mut CaptureTargets<'_>,
        capture: Option<u16>,
    ) {
        let Some(max_fps) = capture else {
            self.stop_portal(session);
            return;
        };
        if self.portal.is_none() {
            if Instant::now() < self.portal_retry_after {
                return;
            }
            let supported_modifiers = gpu.sampled_scanout_modifiers(u32::from_le_bytes(*b"XR24"));
            eprintln!(
                "snail-server: starting xdg-desktop-portal + PipeWire desktop capture (no root)"
            );
            self.portal = Some(PortalCaptureHandle::start(PortalCaptureConfig {
                max_fps,
                restore_token: self.portal_restore_token.clone(),
                supported_modifiers,
            }));
            self.portal_ready = false;
        }
        self.drain_portal(gpu, session, max_fps);
    }

    fn drain_portal(&mut self, gpu: &GpuDevice, session: &mut CaptureTargets<'_>, max_fps: u16) {
        for _ in 0..MAX_EVENTS_PER_POLL {
            let Some(event) = self.portal.as_ref().and_then(PortalCaptureHandle::try_recv) else {
                break;
            };
            match event {
                PortalCaptureEvent::Ready {
                    outputs,
                    restore_token,
                } => {
                    if let Some(token) = restore_token {
                        self.portal_restore_token = Some(token);
                    }
                    self.listing = outputs;
                    let still_lit = self.selected_output().is_some();
                    if !still_lit {
                        self.selected = self
                            .listing
                            .iter()
                            .find(|output| output.active)
                            .map(|output| output.crtc_id);
                    }
                    if let Some(crtc_id) = self.selected {
                        self.capturing = Some((crtc_id, max_fps));
                    }
                    self.portal_ready = true;
                    self.link.set_capture_method(CaptureMethod::PortalPipeWire);
                    self.publish();
                    self.set_issue(None);
                }
                PortalCaptureEvent::RegisterDmaBuf { info, fd } => {
                    let vk_format =
                        gpu.scanout_import_format(info.drm_format, info.modifier, info.plane_count);
                    if let (Some(vk_format), Ok(cached_fd)) = (vk_format, fd.try_clone()) {
                        self.portal_dmabufs.insert(
                            info.buffer_id,
                            PortalCachedDmaBuf {
                                info,
                                vk_format,
                                fd: cached_fd,
                            },
                        );
                    }
                    self.register(gpu, session, info, fd);
                }
                PortalCaptureEvent::UnregisterDmaBuf { buffer_id } => {
                    self.portal_dmabufs.remove(&buffer_id);
                    if let Some(imported) = self.imported.remove(&buffer_id) {
                        session.unregister(imported.image_id);
                    }
                }
                PortalCaptureEvent::DmaBufFrame(frame) => {
                    if self.selected != Some(STANDABLE_SOURCE_ID) {
                        self.accept_frame(frame);
                    }
                }
                PortalCaptureEvent::ShmFrame(shm) => {
                    if self.selected != Some(STANDABLE_SOURCE_ID) {
                        self.accept_shm_frame(gpu, session, shm);
                    }
                }
                PortalCaptureEvent::Error(err) => {
                    self.set_issue(Some(DesktopIssue::Portal(err)));
                    self.portal_retry_after = Instant::now() + PORTAL_RETRY_INTERVAL;
                }
                PortalCaptureEvent::Closed => {
                    self.stop_portal(session);
                    self.portal_retry_after = Instant::now() + PORTAL_RETRY_INTERVAL;
                    break;
                }
            }
        }
    }

    fn accept_shm_frame(
        &mut self,
        gpu: &GpuDevice,
        session: &mut CaptureTargets<'_>,
        shm: PortalShmFrame,
    ) {
        let recreate = self
            .shm_pool
            .as_ref()
            .is_none_or(|pool| !pool.matches(shm.width, shm.height, shm.drm_format));
        if recreate {
            if let Some(mut old) = self.shm_pool.take() {
                old.unregister_all(session);
            }
            match ShmUploadPool::create(gpu, shm.width, shm.height, shm.drm_format) {
                Ok(pool) => self.shm_pool = Some(pool),
                Err(err) => {
                    self.set_issue(Some(DesktopIssue::Unsupported(err)));
                    return;
                }
            }
        }
        let Some(pool) = self.shm_pool.as_mut() else {
            return;
        };
        match pool.ensure_registered(session) {
            Ok(Some(layer_err)) => self.layer_import_failed = Some(layer_err),
            Ok(None) => {}
            Err(err) => {
                self.set_issue(Some(DesktopIssue::Unsupported(err)));
                return;
            }
        }
        let image_id = match pool.upload_next(&shm.pixels, shm.stride as usize) {
            Ok(id) => id,
            Err(err) => {
                self.set_issue(Some(DesktopIssue::Unsupported(err)));
                return;
            }
        };
        let w = shm.width.max(1) as f32;
        let h = shm.height.max(1) as f32;
        let [x, y, sw, sh] = shm.crop.map(|v| v as f32);
        let source_uv = if sw > 0.0 && sh > 0.0 {
            [x / w, y / h, (x + sw) / w, (y + sh) / h]
        } else {
            [0.0, 0.0, 1.0, 1.0]
        };
        if self.issue.is_some() {
            self.set_issue(None);
        }
        crate::open_trace::mark("captured", 6);
        self.latest = Some(DesktopFrame {
            compose: DesktopCompose {
                image_id,
                source_uv,
                cursor: None,
            },
        });
    }

    fn stop_portal(&mut self, session: &mut CaptureTargets<'_>) {
        let was_active = self.portal.is_some() || self.portal_ready;
        if let Some(mut handle) = self.portal.take() {
            handle.stop();
        }
        self.portal_ready = false;
        self.portal_dmabufs.clear();
        if let Some(mut pool) = self.shm_pool.take() {
            pool.unregister_all(session);
        }
        if was_active {
            self.capturing = None;
            self.latest = None;
            self.release_all(session);
            self.listing.clear();
            self.selected = None;
            self.link.set_capture_method(CaptureMethod::None);
            self.publish();
            // Allow probing KMS again when idle in Auto mode in case the user
            // installs snail-capture later.
            if self.preference == CaptureBackendPreference::Auto {
                self.kms_fallback_active = false;
                self.next_attempt = Instant::now() + RECONNECT_INTERVAL;
            }
        }
    }

    fn request(&self, request: CaptureRequest) -> io::Result<()> {
        match &self.client {
            Some(client) => client.request(request),
            None => Ok(()),
        }
    }

    /// Restarts the capture so the helper (or portal cache) registers every
    /// buffer again: needed after another encoder session joined `CaptureTargets`.
    pub fn restart(&mut self, session: &mut CaptureTargets<'_>) {
        if let Some(dash) = self.dashboard.as_mut() {
            dash.restart(session);
            if let Some(err) = dash.take_layer_import_failed() {
                self.layer_import_failed = Some(err);
            }
        }
        if self.portal.is_some() {
            self.latest = None;
            self.release_all(session);
            if let Some(pool) = self.shm_pool.as_mut() {
                pool.unregister_all(session);
            }
            // Re-register cached PipeWire DMA-BUFs immediately into both main
            // and layer encoders without restarting the portal dialog.
            let cached: Vec<(BufferInfo, u32, OwnedFd)> = self
                .portal_dmabufs
                .values()
                .filter_map(|entry| {
                    entry
                        .fd
                        .try_clone()
                        .ok()
                        .map(|fd| (entry.info, entry.vk_format, fd))
                })
                .collect();
            for (info, vk_format, fd) in cached {
                let image_id = DESKTOP_IMAGE_BASE | info.buffer_id;
                let msg = register_message(&info, image_id, vk_format);
                if let Ok(outcome) = session.register(&msg, fd) {
                    self.imported.insert(
                        info.buffer_id,
                        Imported {
                            image_id,
                            width: info.width,
                            height: info.height,
                        },
                    );
                    if let LayerRegisterOutcome::LayerFailed(err) = outcome {
                        self.layer_import_failed = Some(err);
                    }
                }
            }
            return;
        }
        if self.capturing.take().is_some() {
            let _ = self.request(CaptureRequest::Stop);
        }
        self.latest = None;
        self.start_retry_after = Instant::now();
        self.release_all(session);
    }

    fn drain(&mut self, gpu: &GpuDevice, session: &mut CaptureTargets<'_>) -> io::Result<()> {
        for _ in 0..MAX_EVENTS_PER_POLL {
            let Some(client) = &self.client else {
                return Ok(());
            };
            let event = match client.recv_event(true) {
                Ok(Some(event)) => event,
                Ok(None) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "the helper closed the connection",
                    ))
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            };
            match event {
                CaptureEvent::Output { index, info, .. } => {
                    if index == 0 {
                        self.outputs.clear();
                    }
                    self.outputs.push(info);
                }
                CaptureEvent::OutputsDone { .. } => {
                    self.listing = std::mem::take(&mut self.outputs);
                    let still_lit = self.selected_output().is_some();
                    if !still_lit {
                        self.selected = self
                            .listing
                            .iter()
                            .find(|output| output.active)
                            .map(|output| output.crtc_id);
                    }
                    self.publish();
                }
                CaptureEvent::Register { info, fd } => self.register(gpu, session, info, fd),
                CaptureEvent::Unregister { buffer_id } => {
                    if let Some(imported) = self.imported.remove(&buffer_id) {
                        session.unregister(imported.image_id);
                    }
                }
                CaptureEvent::Frame(frame) => self.accept_frame(frame),
                CaptureEvent::Status(CaptureStatus::Stopped) => {}
                CaptureEvent::Status(CaptureStatus::NotPrivileged)
                    if self.preference == CaptureBackendPreference::Auto =>
                {
                    eprintln!(
                        "snail-server: snail-capture lacks cap_sys_admin; falling back to xdg-desktop-portal + PipeWire"
                    );
                    self.release_all(session);
                    self.on_kms_not_privileged_fallback();
                    return Ok(());
                }
                CaptureEvent::Status(status) => {
                    // The monitor may have gone dark or changed: list again,
                    // and back off before retrying Start so a persistent error
                    // (e.g. NotPrivileged or DPMS off) does not busy-loop.
                    self.capturing = None;
                    self.start_retry_after = Instant::now() + RECONNECT_INTERVAL;
                    self.latest = None;
                    self.release_all(session);
                    self.set_issue(Some(DesktopIssue::Helper(status)));
                    self.request(CaptureRequest::ListOutputs)?;
                }
            }
        }
        Ok(())
    }

    fn register(
        &mut self,
        gpu: &GpuDevice,
        session: &mut CaptureTargets<'_>,
        info: BufferInfo,
        fd: std::os::fd::OwnedFd,
    ) {
        let image_id = DESKTOP_IMAGE_BASE | info.buffer_id;
        let fourcc = String::from_utf8_lossy(&info.drm_format.to_le_bytes()).into_owned();
        let Some(format) =
            gpu.scanout_import_format(info.drm_format, info.modifier, info.plane_count)
        else {
            self.set_issue(Some(DesktopIssue::Unsupported(format!(
                "{fourcc} modifier {:#x} with {} planes (the GPU cannot sample it)",
                info.modifier, info.plane_count
            ))));
            return;
        };
        let msg = register_message(&info, image_id, format);
        match session.register(&msg, fd) {
            Ok(outcome) => {
                self.imported.insert(
                    info.buffer_id,
                    Imported {
                        image_id,
                        width: info.width,
                        height: info.height,
                    },
                );
                if let LayerRegisterOutcome::LayerFailed(err) = outcome {
                    self.layer_import_failed = Some(err);
                }
            }
            Err(error) => self.set_issue(Some(DesktopIssue::Unsupported(format!(
                "import of {fourcc} modifier {:#x}: {error}",
                info.modifier
            )))),
        }
    }

    fn accept_frame(&mut self, frame: CaptureFrame) {
        if self.capturing.map(|(crtc_id, _)| crtc_id) != Some(frame.crtc_id) {
            return;
        }
        let Some(desktop) = self.imported.get(&frame.buffer_id).copied() else {
            return;
        };
        let w = desktop.width.max(1) as f32;
        let h = desktop.height.max(1) as f32;
        let [x, y, sw, sh] = frame.source.map(|value| value as f32);
        let source_uv = if sw > 0.0 && sh > 0.0 {
            [x / w, y / h, (x + sw) / w, (y + sh) / h]
        } else {
            [0.0, 0.0, 1.0, 1.0]
        };
        let cursor = (frame.cursor_buffer_id != 0)
            .then(|| self.imported.get(&frame.cursor_buffer_id).copied())
            .flatten()
            .map(|cursor| {
                // The helper reports the cursor on the CRTC; the shader
                // works in buffer space.
                DesktopCursor::at(
                    cursor.image_id,
                    [
                        frame.cursor_position[0].saturating_add(frame.source[0] as i32),
                        frame.cursor_position[1].saturating_add(frame.source[1] as i32),
                    ],
                    [cursor.width, cursor.height],
                    [desktop.width, desktop.height],
                )
            });
        if self.issue.is_some() {
            self.set_issue(None);
        }
        if frame.hidden_overlays > 0 && !self.warned_overlays {
            self.warned_overlays = true;
            eprintln!(
                "snail-server: {} overlay plane(s) are on screen and not captured (a fullscreen app or video scanned out directly); the headset shows what is under them",
                frame.hidden_overlays
            );
        }
        crate::open_trace::mark("captured", 6);
        self.latest = Some(DesktopFrame {
            compose: DesktopCompose {
                image_id: desktop.image_id,
                source_uv,
                cursor,
            },
        });
    }

    fn release_all(&mut self, session: &mut CaptureTargets<'_>) {
        let ids: Vec<u64> = self
            .imported
            .drain()
            .map(|(_, imported)| imported.image_id)
            .collect();
        if !ids.is_empty() {
            session.unregister_batch(&ids);
        }
    }

    fn on_kms_connect_failed(&mut self) {
        self.link.set_capture_method(CaptureMethod::None);
        if self.preference == CaptureBackendPreference::Auto {
            self.kms_fallback_active = true;
        }
        self.set_issue(Some(DesktopIssue::HelperMissing));
    }

    fn on_kms_not_privileged_fallback(&mut self) {
        self.client = None;
        self.capturing = None;
        self.latest = None;
        self.listing.clear();
        self.selected = None;
        self.kms_fallback_active = true;
        self.link.set_capture_method(CaptureMethod::None);
        self.publish();
        self.set_issue(Some(DesktopIssue::Helper(CaptureStatus::NotPrivileged)));
    }

    fn disconnect(&mut self, session: &mut CaptureTargets<'_>, why: &str) {
        self.client = None;
        self.capturing = None;
        self.latest = None;
        self.release_all(session);
        self.listing.clear();
        self.link.set_capture_method(CaptureMethod::None);
        if self.preference == CaptureBackendPreference::Auto {
            self.kms_fallback_active = true;
        }
        self.publish();
        self.set_issue(Some(DesktopIssue::Disconnected(why.to_owned())));
    }

    fn publish(&self) {
        let sources = self
            .listing
            .iter()
            .filter(|output| output.active)
            .take(MAX_SOURCES)
            .map(DesktopSource::from_output)
            .collect();
        self.link.publish(sources, self.selected);
    }

    pub fn note_mode(&self, in_desktop: bool) {
        self.link.set_in_desktop(in_desktop);
    }

    fn set_issue(&mut self, issue: Option<DesktopIssue>) {
        if self.issue == issue {
            return;
        }
        match &issue {
            Some(DesktopIssue::HelperMissing) => {
                if self.preference == CaptureBackendPreference::Auto {
                    eprintln!(
                        "snail-server: snail-capture unavailable on {}; will fall back automatically to xdg-desktop-portal + PipeWire when desktop capture is requested",
                        self.socket.display()
                    );
                } else {
                    eprintln!(
                        "snail-server: desktop mode waits for snail-capture on {} (tools/install_capture_helper.sh, then snail-capture serve)",
                        self.socket.display()
                    );
                }
            }
            Some(DesktopIssue::Helper(CaptureStatus::NotPrivileged)) => eprintln!(
                "snail-server: snail-capture may not read the screen: install it with tools/install_capture_helper.sh (or rely on xdg-desktop-portal + PipeWire fallback)"
            ),
            Some(DesktopIssue::Helper(status)) => {
                eprintln!("snail-server: desktop capture paused: {status:?}")
            }
            Some(DesktopIssue::Unsupported(what)) => {
                eprintln!("snail-server: desktop capture cannot use {what}")
            }
            Some(DesktopIssue::Disconnected(why)) => {
                eprintln!("snail-server: desktop capture helper disconnected: {why}")
            }
            Some(DesktopIssue::Portal(why)) => {
                eprintln!("snail-server: portal/PipeWire desktop capture issue: {why}")
            }
            None => eprintln!(
                "snail-server: desktop capture running ({})",
                self.link.capture_method().as_str()
            ),
        }
        self.issue = issue;
    }
}

fn register_message(info: &BufferInfo, image_id: u64, vk_format: u32) -> RegisterImageMsg {
    let planes = usize::from(info.plane_count);
    // Some kernels do not report the DMA-BUF size: the last plane's end is
    // a lower bound, enough for Vulkan to validate the import.
    let size = if info.size > 0 {
        info.size
    } else {
        (0..planes)
            .map(|plane| {
                u64::from(info.offsets[plane])
                    + u64::from(info.pitches[plane]) * u64::from(info.height)
            })
            .max()
            .unwrap_or(0)
    };
    RegisterImageMsg {
        image_id,
        width: info.width,
        height: info.height,
        vk_format,
        sample_count: 1,
        drm_modifier: info.modifier,
        plane_count: info.plane_count,
        offsets: info.offsets,
        strides: info.pitches,
        mem_size: size,
    }
}

impl std::fmt::Debug for DesktopCapture {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DesktopCapture")
            .field("socket", &self.socket)
            .field("preference", &self.preference)
            .field("connected", &self.client.is_some())
            .field("portal_running", &self.portal.is_some())
            .field("capture_method", &self.link.capture_method())
            .field("selected", &self.selected)
            .field("capturing", &self.capturing)
            .field("imported", &self.imported.len())
            .field("issue", &self.issue)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snail_local_ipc::BufferKind;

    fn fourcc(code: &[u8; 4]) -> u32 {
        u32::from_le_bytes(*code)
    }

    #[test]
    fn desktop_streams_keep_pixels_one_to_one_when_they_fit() {
        assert_eq!(desktop_stream_size(1_920, 1_080), (1_920, 1_080));
        assert_eq!(desktop_stream_size(2_560, 1_440), (2_560, 1_440));
        // 1366 is not a multiple of 4.
        assert_eq!(desktop_stream_size(1_366, 768), (1_364, 768));
        // 5K is scaled to the 4096x2160 limit, keeping the aspect ratio.
        let (w, h) = desktop_stream_size(5_120, 2_880);
        assert!(w <= 4_096 && h <= 2_160 && w % 4 == 0 && h % 2 == 0);
        assert!((f64::from(w) / f64::from(h) - 16.0 / 9.0).abs() < 0.01);
    }

    #[test]
    fn register_message_falls_back_to_the_plane_extent() {
        let info = BufferInfo {
            buffer_id: 7,
            kind: BufferKind::Frame,
            width: 1_920,
            height: 1_080,
            drm_format: fourcc(b"XR24"),
            modifier: 0x0100_0000_0000_000c,
            plane_count: 2,
            offsets: [0, 8_388_608, 0, 0],
            pitches: [7_680, 64, 0, 0],
            size: 0,
        };
        let msg = register_message(&info, DESKTOP_IMAGE_BASE | 7, 44);
        assert!(msg.is_well_formed());
        assert_eq!(msg.mem_size, 8_388_608 + 64 * 1_080);
        assert_eq!(msg.plane_count, 2);
        let sized = register_message(
            &BufferInfo {
                size: 9_000_000,
                ..info
            },
            1,
            44,
        );
        assert_eq!(sized.mem_size, 9_000_000);
    }

    #[test]
    fn the_link_lists_lit_monitors_and_only_accepts_listed_ones() {
        let link = DesktopLink::default();
        assert_eq!(link.listing_since(0), None);
        let source = DesktopSource {
            id: 80,
            width: 1_920,
            height: 1_080,
            refresh_millihz: 144_000,
            name: "DP-1".into(),
        };
        link.publish(vec![source.clone()], Some(80));
        let listing = link.listing_since(0).unwrap();
        assert_eq!(listing.sources, vec![source.clone()]);
        assert_eq!(listing.active, Some(80));
        // Same content: same revision.
        link.publish(vec![source], Some(80));
        assert_eq!(link.listing_since(listing.revision), None);
        assert!(!link.request(81));
        assert!(link.request(80));
        assert_eq!(link.take_request(), Some(80));
        assert_eq!(link.take_request(), None);
        // A session without DESKTOP_V1 drops a pending request.
        link.set_session_desktop(true);
        assert!(link.request(80));
        link.set_session_desktop(false);
        assert_eq!(link.take_request(), None);
    }

    #[test]
    fn long_output_names_are_cut_to_the_wire_limit() {
        let source = DesktopSource::from_output(&OutputInfo {
            crtc_id: 3,
            name: String::new(),
            active: true,
            width: 800,
            height: 600,
            refresh_millihz: 60_000,
        });
        assert_eq!(source.name, "Monitor 3");
        let long = DesktopSource::from_output(&OutputInfo {
            name: "x".repeat(80),
            ..OutputInfo {
                crtc_id: 3,
                name: String::new(),
                active: true,
                width: 800,
                height: 600,
                refresh_millihz: 60_000,
            }
        });
        assert_eq!(long.name.len(), MAX_SOURCE_NAME_BYTES);
    }

    #[test]
    fn sequenced_overlay_rejects_stale_udp_after_tcp_close() {
        let link = DesktopLink::default();
        link.set_session_desktop(true);
        let open = DesktopOverlayState {
            visible: true,
            source_id: 0,
            position: [0.0, 1.5, -1.4],
            orientation: [0.0, 0.0, 0.0, 1.0],
            size: [1.4, 0.7875],
        };
        assert!(link.set_overlay_sequenced(Sequence::new(10), open));
        assert!(link.overlay_visible());
        assert!(link.pointer_active());

        // Newer TCP close arrives (seq 12).
        let closed = DesktopOverlayState {
            visible: false,
            ..open
        };
        assert!(link.set_overlay_sequenced(Sequence::new(12), closed));
        assert!(!link.overlay_visible());
        assert!(!link.pointer_active());

        // Stale in-flight UDP drag datagram (seq 11) arrives late and MUST be ignored.
        let stale_drag = DesktopOverlayState {
            visible: true,
            position: [0.4, 1.5, -1.4],
            ..open
        };
        assert!(!link.set_overlay_sequenced(Sequence::new(11), stale_drag));
        assert!(!link.overlay_visible());

        // Session reset clears sequence watermark so a fresh session starting at seq 1 succeeds.
        link.set_session_desktop(false);
        link.set_session_desktop(true);
        assert!(link.set_overlay_sequenced(Sequence::new(1), open));
        assert!(link.overlay_visible());
    }

    #[test]
    fn the_layer_stays_usable_while_hidden_and_openings_are_counted() {
        let link = DesktopLink::default();
        assert!(!link.layer_usable(), "nothing negotiated");
        link.set_session_desktop(true);
        link.set_session_layer(true);
        assert!(link.layer_usable() && !link.layer_wanted());
        let shown = DesktopOverlayState {
            visible: true,
            ..DesktopOverlayState::default()
        };
        let before = link.overlay_openings();
        link.set_overlay(shown);
        link.set_overlay(shown); // A drag while open is not an opening.
        assert_eq!(link.overlay_openings(), before + 1);
        assert!(link.layer_wanted());
        link.set_overlay(DesktopOverlayState::default());
        assert!(link.layer_usable() && !link.layer_wanted());
        link.set_overlay(shown);
        assert_eq!(link.overlay_openings(), before + 2);
        link.disable_layer_for_session();
        assert!(!link.layer_usable());
        let gen_before = link.layer_session_generation();
        assert!(link.restore_layer_for_session());
        assert!(link.layer_usable());
        assert_ne!(link.layer_session_generation(), gen_before);
        assert!(
            !link.restore_layer_for_session(),
            "restoring an already-usable layer is a no-op"
        );
    }

    #[test]
    fn standable_virtual_source_appears_only_while_enabled_and_reverts_when_disabled() {
        let link = DesktopLink::default();
        let mon = DesktopSource {
            id: 7,
            width: 1920,
            height: 1080,
            refresh_millihz: 60_000,
            name: "DP-1".into(),
        };
        link.publish(vec![mon.clone()], Some(7));
        assert!(!link.standable_available());
        assert!(!link.request(STANDABLE_SOURCE_ID));

        link.set_standable_available(true);
        assert!(link.standable_available());
        let listing = link.listing_since(0).unwrap();
        assert_eq!(listing.sources.len(), 2);
        assert_eq!(listing.sources[1].id, STANDABLE_SOURCE_ID);
        assert_eq!(listing.sources[1].wire().kind, SourceKind::Window);
        assert_eq!(listing.sources[1].name, STANDABLE_SOURCE_NAME);

        assert!(link.request(STANDABLE_SOURCE_ID));
        assert!(link.is_standable_selected());
        link.publish(vec![mon], Some(STANDABLE_SOURCE_ID));
        assert_eq!(link.active_source_id(), Some(STANDABLE_SOURCE_ID));

        // Switching away from Standable removes the chip and falls back to DP-1.
        link.set_standable_available(false);
        assert!(!link.standable_available());
        assert!(!link.is_standable_selected());
        let after = link.listing_since(listing.revision).unwrap();
        assert_eq!(after.sources.len(), 1);
        assert_eq!(after.sources[0].id, 7);
        assert_eq!(after.active, Some(7));
    }

    #[test]
    fn layer_av1_allowed_requires_session_layer_and_resets_on_reconnect() {
        let link = DesktopLink::default();
        assert!(!link.layer_av1_allowed());
        link.set_session_layer_av1(true);
        assert!(
            !link.layer_av1_allowed(),
            "AV1 layer must not be allowed without an active layer session"
        );
        link.set_session_desktop(true);
        link.set_session_layer(true);
        assert!(
            !link.layer_av1_allowed(),
            "set_session_layer resets AV1 permission until negotiated"
        );
        link.set_session_layer_av1(true);
        assert!(link.layer_av1_allowed());
        link.set_session_layer(false);
        assert!(!link.layer_av1_allowed());
        link.set_session_layer(true);
        link.set_session_layer_av1(true);
        link.set_session_desktop(false);
        assert!(!link.layer_av1_allowed());
    }

    #[test]
    fn layer_session_generation_tracks_session_restarts_and_clears_layer() {
        let link = DesktopLink::default();
        let g0 = link.layer_session_generation();
        link.set_session_desktop(true);
        link.set_session_layer(true);
        let g1 = link.layer_session_generation();
        assert_ne!(g0, g1);
        let cfg = DesktopLayerConfig {
            stream_id: snail_protocol::StreamId::new(9).unwrap(),
            config_revision: 1,
            initial_frame_id: snail_core::FrameId::new(1),
            codec: snail_protocol::CodecId::HEVC,
            width: 1920,
            height: 1080,
            source_id: 1,
        };
        link.set_layer(Some(cfg));
        assert_eq!(link.layer(), Some(cfg));
        assert_eq!(link.take_unsent_layer(), Some(Some(cfg)));
        // Reconnect bumps generation and clears the old layer state.
        link.set_session_layer(false);
        link.set_session_layer(true);
        assert_ne!(link.layer_session_generation(), g1);
        assert_eq!(link.layer(), None);
        assert_eq!(link.take_unsent_layer(), None);
    }

    #[test]
    fn capture_backend_preference_parses_env_overrides() {
        assert_eq!(
            CaptureBackendPreference::from_env_value(None),
            CaptureBackendPreference::Auto
        );
        assert_eq!(
            CaptureBackendPreference::from_env_value(Some("")),
            CaptureBackendPreference::Auto
        );
        assert_eq!(
            CaptureBackendPreference::from_env_value(Some("auto")),
            CaptureBackendPreference::Auto
        );
        assert_eq!(
            CaptureBackendPreference::from_env_value(Some("kms")),
            CaptureBackendPreference::KmsOnly
        );
        assert_eq!(
            CaptureBackendPreference::from_env_value(Some("DRM")),
            CaptureBackendPreference::KmsOnly
        );
        assert_eq!(
            CaptureBackendPreference::from_env_value(Some("portal")),
            CaptureBackendPreference::PortalOnly
        );
        assert_eq!(
            CaptureBackendPreference::from_env_value(Some("pipewire")),
            CaptureBackendPreference::PortalOnly
        );
        assert_eq!(
            CaptureBackendPreference::from_env_value(Some("portal_pipewire")),
            CaptureBackendPreference::PortalOnly
        );
    }

    #[test]
    fn backend_decision_covers_auto_fallback_kms_only_and_portal_only() {
        // Auto: tries KMS first when not yet fallen back.
        assert_eq!(
            decide_capture_backend(CaptureBackendPreference::Auto, false, false, false, true),
            BackendDecision::UseKms
        );
        // Auto: once KMS is unavailable or NotPrivileged, switches to Portal when capture is wanted.
        assert_eq!(
            decide_capture_backend(CaptureBackendPreference::Auto, false, true, false, true),
            BackendDecision::UsePortal
        );
        // Auto: when idle (capture not wanted) and portal isn't running, stays quiet on KMS probe.
        assert_eq!(
            decide_capture_backend(CaptureBackendPreference::Auto, false, true, false, false),
            BackendDecision::UseKms
        );
        // Auto: while portal is running, keep driving it (so capture=None tears it down cleanly).
        assert_eq!(
            decide_capture_backend(CaptureBackendPreference::Auto, false, true, true, false),
            BackendDecision::UsePortal
        );
        // Auto: connected KMS always wins over fallback.
        assert_eq!(
            decide_capture_backend(CaptureBackendPreference::Auto, true, false, false, true),
            BackendDecision::UseKms
        );
        // KmsOnly: never falls back to Portal.
        assert_eq!(
            decide_capture_backend(CaptureBackendPreference::KmsOnly, false, true, false, true),
            BackendDecision::UseKms
        );
        // PortalOnly: skips KMS, idle until capture is wanted, then runs Portal.
        assert_eq!(
            decide_capture_backend(
                CaptureBackendPreference::PortalOnly,
                false,
                true,
                false,
                false
            ),
            BackendDecision::Idle
        );
        assert_eq!(
            decide_capture_backend(
                CaptureBackendPreference::PortalOnly,
                false,
                true,
                false,
                true
            ),
            BackendDecision::UsePortal
        );
    }

    #[test]
    fn desktop_link_tracks_capture_method_and_bumps_listing_revision() {
        let link = DesktopLink::default();
        assert_eq!(link.capture_method(), CaptureMethod::None);
        assert_eq!(link.capture_method().as_str(), "none");
        assert_eq!(link.listing_since(0), None);

        // Before the first publish(), setting capture_method updates state without
        // prematurely bumping revision 0 (so waiters for the first source list never race).
        link.set_capture_method(CaptureMethod::Kms);
        assert_eq!(link.capture_method(), CaptureMethod::Kms);
        assert_eq!(link.capture_method().as_str(), "kms");
        assert_eq!(link.listing_since(0), None);

        link.publish(
            vec![DesktopSource {
                id: 1,
                width: 1920,
                height: 1080,
                refresh_millihz: 60_000,
                name: "DP-1".into(),
            }],
            Some(1),
        );
        let l1 = link.listing_since(0).unwrap();

        // Setting the same method does not bump revision.
        link.set_capture_method(CaptureMethod::Kms);
        assert_eq!(link.listing_since(l1.revision), None);

        // Switching to PortalPipeWire bumps revision once outputs exist.
        link.set_capture_method(CaptureMethod::PortalPipeWire);
        assert_eq!(link.capture_method().as_str(), "portal_pipewire");
        let l2 = link.listing_since(l1.revision).unwrap();
        assert_ne!(l2.revision, l1.revision);
    }

    #[test]
    fn kms_missing_socket_and_not_privileged_trigger_automatic_portal_fallback() {
        let link = std::sync::Arc::new(DesktopLink::default());
        let mut cap = DesktopCapture::new_with_preference(
            PathBuf::from("/nonexistent/snailxr/capture.sock"),
            std::sync::Arc::clone(&link),
            CaptureBackendPreference::Auto,
        );
        assert_eq!(cap.preference(), CaptureBackendPreference::Auto);
        assert!(!cap.kms_fallback_active);

        // Missing socket / connection refused activates portal fallback in Auto mode.
        cap.on_kms_connect_failed();
        assert!(cap.kms_fallback_active);
        assert_eq!(link.capture_method(), CaptureMethod::None);
        assert_eq!(
            decide_capture_backend(
                cap.preference,
                cap.client.is_some(),
                cap.kms_fallback_active,
                cap.portal.is_some(),
                true,
            ),
            BackendDecision::UsePortal
        );

        // NotPrivileged from an attached helper disconnects KMS and switches to Portal fallback.
        let (_conn, client) = snail_local_ipc::capture_pair().unwrap();
        cap.client = Some(client);
        cap.kms_fallback_active = false;
        link.set_capture_method(CaptureMethod::Kms);
        cap.on_kms_not_privileged_fallback();
        assert!(cap.client.is_none());
        assert!(cap.kms_fallback_active);
        assert_eq!(link.capture_method(), CaptureMethod::None);
        assert_eq!(
            cap.issue,
            Some(DesktopIssue::Helper(CaptureStatus::NotPrivileged))
        );
        assert_eq!(
            decide_capture_backend(
                cap.preference,
                cap.client.is_some(),
                cap.kms_fallback_active,
                cap.portal.is_some(),
                true,
            ),
            BackendDecision::UsePortal
        );

        // KmsOnly refuses fallback even when socket is missing.
        let mut kms_only = DesktopCapture::new_with_preference(
            PathBuf::from("/nonexistent/snailxr/capture.sock"),
            std::sync::Arc::clone(&link),
            CaptureBackendPreference::KmsOnly,
        );
        kms_only.on_kms_connect_failed();
        assert!(!kms_only.kms_fallback_active);
        assert_eq!(
            decide_capture_backend(
                kms_only.preference,
                kms_only.client.is_some(),
                kms_only.kms_fallback_active,
                kms_only.portal.is_some(),
                true,
            ),
            BackendDecision::UseKms
        );
    }
}

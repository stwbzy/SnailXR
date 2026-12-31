//! Application-drawn quad layers composed over the projection (the in-headset
//! menu, its laser and the stick-hold ring).
//!
//! The frame loop owns OpenXR and Vulkan; the application owns the content.
//! Each rendered frame the loop hands an [`OverlayClient`] the located head and
//! aim poses plus the raw controller input, and gets back the quads to compose,
//! the controller input to forward to the PC and local haptic pulses.
//!
//! Layer pixels live in fixed-size swapchains declared once by
//! [`OverlayClient::layer_specs`]. Content is uploaded only when the image
//! revision returned by [`OverlayClient::latest_image`] changes, so an idle
//! menu costs no texture uploads.
//!
//! «Gota» layers (plan `BUBBLE_MENU_ROCIO_PLAN.md`, BUB-5) are drawn by the
//! GPU instead: each frame the client describes the liquid scene as
//! [`GooUniforms`] in a [`GooQuad`], and the loop runs the compute shader of
//! `snail-ui` into the layer's swapchain, only when the uniforms or the atlas
//! ([`OverlayClient::latest_goo_atlas`]) changed. They are composed after the
//! desktop layer and before the image quads, so the laser stays on top.

use std::sync::Arc;

use snail_core::{ControllerInputSnapshot, HapticPulse, ReferenceSpaceGeneration, TimestampNs};
pub use snail_ui::GooUniforms;

/// Most quad layers an application may declare. Quest composes 16 layers per
/// frame including the projection; with the [`MAX_GOO_LAYERS`] and the desktop
/// layer this still keeps a margin: they are never all shown at once (the
/// menu hides the keyboard, the toolbar, the workspace dock, the game
/// launcher and the second laser).
pub const MAX_OVERLAY_LAYERS: usize = 17;
/// Most «Gota» layers an application may declare: the menu, the watch, the
/// «Streamers» bubble (RFC-0010) and a debug scene. Worst case per frame:
/// projection + 8 quads + 4 «Gota» + desktop layer = 14 of Quest's 16.
pub const MAX_GOO_LAYERS: usize = 4;
/// Smallest and largest side of a sky cube face in pixels.
pub const SKY_FACE_RANGE: std::ops::RangeInclusive<u32> = 16..=2048;
/// Largest side of an overlay swapchain in pixels.
pub const MAX_OVERLAY_EXTENT: u32 = 2048;

/// Position (metres) and unit orientation quaternion `[x, y, z, w]` in the
/// application's LOCAL reference space, without velocities.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RigidPose {
    pub position: [f32; 3],
    pub orientation: [f32; 4],
}

impl RigidPose {
    pub const IDENTITY: Self = Self {
        position: [0.0; 3],
        orientation: [0.0, 0.0, 0.0, 1.0],
    };
}

/// Size of one overlay swapchain, fixed for the session.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OverlayLayerSpec {
    pub width: u32,
    pub height: u32,
}

impl OverlayLayerSpec {
    pub fn is_valid(self) -> bool {
        (1..=MAX_OVERLAY_EXTENT).contains(&self.width)
            && (1..=MAX_OVERLAY_EXTENT).contains(&self.height)
    }
}

/// Size of one «Gota» layer and of its content atlas, fixed for the session.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GooLayerSpec {
    pub width: u32,
    pub height: u32,
    pub atlas_width: u32,
    pub atlas_height: u32,
}

impl GooLayerSpec {
    pub fn is_valid(self) -> bool {
        self.layer().is_valid() && self.atlas().is_valid()
    }

    /// The layer extent.
    pub fn layer(self) -> OverlayLayerSpec {
        OverlayLayerSpec {
            width: self.width,
            height: self.height,
        }
    }

    /// The atlas extent; [`OverlayClient::latest_goo_atlas`] images must match.
    pub fn atlas(self) -> OverlayLayerSpec {
        OverlayLayerSpec {
            width: self.atlas_width,
            height: self.atlas_height,
        }
    }
}

/// Tightly packed RGBA8 pixels, sRGB-encoded with premultiplied alpha, row 0
/// at the top of the quad.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OverlayImage {
    pub width: u32,
    pub height: u32,
    /// Strictly increasing per layer; the loop uploads only newer revisions.
    pub revision: u64,
    pub rgba: Vec<u8>,
}

impl OverlayImage {
    /// True when the pixel buffer matches the declared extent and `spec`.
    pub fn matches(&self, spec: OverlayLayerSpec) -> bool {
        self.width == spec.width
            && self.height == spec.height
            && self.rgba.len() == spec.width as usize * spec.height as usize * 4
    }
}

/// Minimum opacity required to submit a quad when the runtime does not support
/// `XR_KHR_composition_layer_color_scale_bias` (below this the quad is omitted
/// instead of flashing opaque).
pub const MIN_OPAQUE_FALLBACK_OPACITY: f32 = 0.02;

/// One quad to compose this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OverlayQuad {
    /// Index into [`OverlayClient::layer_specs`].
    pub layer: usize,
    /// Quad centre and orientation; the quad faces +Z of its pose.
    pub pose: RigidPose,
    /// Width and height in metres.
    pub size: [f32; 2],
    /// Layer opacity in `0.0..=1.0` (`1.0` = opaque). Applied via
    /// `XR_KHR_composition_layer_color_scale_bias` when supported.
    pub opacity: f32,
    /// Linear colour scale in `0.0..=1.0` (`1.0` = unchanged) that darkens
    /// the layer without making it transparent, e.g. the keyboard following
    /// [`OverlayFrameOutput::brightness`]. Ignored without the extension.
    pub brightness: f32,
    /// Part of the layer image shown, as `[u0, v0, u1, v1]` with a top-left
    /// origin (`[0, 0, 1, 1]` = all of it). `size` is the shown part's size.
    pub crop: [f32; 4],
}

impl OverlayQuad {
    /// Builds an opaque (`opacity = 1.0`) overlay quad.
    pub const fn new(layer: usize, pose: RigidPose, size: [f32; 2]) -> Self {
        Self {
            layer,
            pose,
            size,
            opacity: 1.0,
            brightness: 1.0,
            crop: [0.0, 0.0, 1.0, 1.0],
        }
    }

    /// Returns this quad showing only `crop` (`[u0, v0, u1, v1]`) of its image.
    pub const fn with_crop(mut self, crop: [f32; 4]) -> Self {
        self.crop = crop;
        self
    }

    /// Pixel rectangle `(x, y, width, height)` of [`Self::crop`] in an image
    /// of `width`×`height`: at least one pixel, never outside the image.
    pub fn crop_pixels(&self, width: u32, height: u32) -> (u32, u32, u32, u32) {
        let span = |from: f32, to: f32, total: u32| {
            let total_f = total as f32;
            let clamp = |value: f32| {
                if value.is_finite() {
                    (value.clamp(0.0, 1.0) * total_f).round() as u32
                } else {
                    0
                }
            };
            let start = clamp(from).min(total.saturating_sub(1));
            let end = clamp(to).max(start + 1).min(total.max(1));
            (start, end.saturating_sub(start).max(1))
        };
        let (x, w) = span(self.crop[0], self.crop[2], width);
        let (y, h) = span(self.crop[1], self.crop[3], height);
        (x, y, w, h)
    }

    /// Returns this quad with its layer opacity set to `opacity`.
    pub const fn with_opacity(mut self, opacity: f32) -> Self {
        self.opacity = opacity;
        self
    }

    /// Returns this quad darkened to the linear colour scale `brightness`.
    pub const fn with_brightness(mut self, brightness: f32) -> Self {
        self.brightness = brightness;
        self
    }
}

/// Premultiplied RGBA color scale for `XR_KHR_composition_layer_color_scale_bias`.
///
/// Overlay quads carry premultiplied alpha (`BLEND_TEXTURE_SOURCE_ALPHA`), so
/// all four channels are scaled by `opacity`; `brightness` scales only the
/// colour, so the quad gets darker without getting more transparent.
/// Non-finite values count as `1.0`. Returns `None` when both are `1.0`
/// (`>= 1.0 - 1e-4`), so no extension struct needs to be chained.
pub fn quad_color_scale(opacity: f32, brightness: f32) -> Option<[f32; 4]> {
    let unit = |value: f32| {
        if value.is_finite() {
            value.clamp(0.0, 1.0)
        } else {
            1.0
        }
    };
    let (alpha, brightness) = (unit(opacity), unit(brightness));
    if alpha >= 1.0 - 1e-4 && brightness >= 1.0 - 1e-4 {
        return None;
    }
    let colour = alpha * brightness;
    Some([colour, colour, colour, alpha])
}

/// Linear colour scale of the content (brightness plan): the projection
/// layer, the desktop screen and the native desktop layer. `1.0` by default;
/// overlay quads choose theirs with [`OverlayQuad::brightness`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContentBrightness {
    scale: f32,
}

impl Default for ContentBrightness {
    fn default() -> Self {
        Self { scale: 1.0 }
    }
}

impl ContentBrightness {
    /// `scale` clamped to `0.0..=1.0`; non-finite values mean `1.0`.
    pub fn new(scale: f32) -> Self {
        let scale = if scale.is_finite() {
            scale.clamp(0.0, 1.0)
        } else {
            1.0
        };
        Self { scale }
    }

    /// The linear colour scale.
    pub fn scale(self) -> f32 {
        self.scale
    }

    /// The colour scale to chain, or `None` when the content is unchanged.
    pub fn dimmed(self) -> Option<f32> {
        (self.scale < 1.0 - 1e-4).then_some(self.scale)
    }
}

/// One «Gota» layer to draw and compose this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GooQuad {
    /// Index into [`OverlayClient::goo_layer_specs`].
    pub layer: usize,
    /// Quad centre and orientation; the quad faces +Z of its pose.
    pub pose: RigidPose,
    /// Width and height in metres.
    pub size: [f32; 2],
    /// The scene in layer pixels (`snail_ui::GooScene::uniforms`). The layer
    /// is redrawn only when these or the atlas change.
    pub uniforms: GooUniforms,
    /// Linear colour scale in `0.0..=1.0` (`1.0` = unchanged) that darkens the
    /// layer without making it transparent, like [`OverlayQuad::brightness`]
    /// (e.g. the desktop toolbar following [`OverlayFrameOutput::brightness`]).
    /// Ignored without `XR_KHR_composition_layer_color_scale_bias`.
    pub brightness: f32,
}

impl GooQuad {
    /// Returns this quad darkened to the linear colour scale `brightness`.
    pub const fn with_brightness(mut self, brightness: f32) -> Self {
        self.brightness = brightness;
        self
    }
}

/// A video layer whose pixels a platform video decoder writes straight into
/// (`XR_KHR_android_surface_swapchain`), composed as an opaque quad after the
/// projection and before the [`OverlayQuad`]s. Used for the native desktop
/// layer stream.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SurfaceLayerRequest {
    /// Size of the surface buffers in pixels (the decoded video size).
    pub width: u32,
    pub height: u32,
    /// Quad centre and orientation; the quad faces +Z of its pose.
    pub pose: RigidPose,
    /// Width and height in metres.
    pub size: [f32; 2],
    /// Present as a curved cylinder (`XR_KHR_composition_layer_cylinder`) when supported.
    pub curved: bool,
    /// Opacity in `0.0..=1.0` applied when `XR_KHR_composition_layer_color_scale_bias` is supported.
    pub opacity: f32,
    /// Compose the quad this frame (the surface stays alive either way).
    pub visible: bool,
}

/// The six faces of a sky cube, painted by the application (zen mode). Faces
/// are square, RGBA8 like [`OverlayImage`] (sRGB, premultiplied, opaque), in
/// the order `+X, -X, +Y, -Y, +Z, -Z` of `XR_KHR_composition_layer_cube`,
/// each with row 0 at its top, one after another.
#[derive(Clone, Debug)]
pub struct SkyCube {
    /// Side of one face in pixels, within [`SKY_FACE_RANGE`].
    pub face: u32,
    /// Strictly increasing; the loop uploads only newer revisions.
    pub revision: u64,
    pub rgba: Vec<u8>,
}

impl SkyCube {
    pub const FACES: usize = 6;

    /// Bytes of the whole cube for faces of `face` pixels.
    pub const fn byte_len(face: u32) -> usize {
        face as usize * face as usize * 4 * Self::FACES
    }

    /// True when the extent is allowed and the pixels match it.
    pub fn is_valid(&self) -> bool {
        SKY_FACE_RANGE.contains(&self.face) && self.rgba.len() == Self::byte_len(self.face)
    }
}

// Two cubes of one request source are the same picture when the face size and
// revision agree: comparing megabytes of pixels each frame would be waste.
impl PartialEq for SkyCube {
    fn eq(&self, other: &Self) -> bool {
        self.face == other.face && self.revision == other.revision
    }
}

/// A sky around the user (`XR_KHR_composition_layer_cube`), composed right
/// after the PC projection so a screen layer and the overlay stay in front of
/// it. It is locked to the world and infinitely far: only the head turn moves
/// it. Needs the extension; without it the request is ignored.
#[derive(Clone, Debug, PartialEq)]
pub struct SkyRequest {
    pub cube: Arc<SkyCube>,
    /// Turn of the cube in the reference space.
    pub orientation: [f32; 4],
    /// Brightness of the cube alone in `0.0..=1.0`: it darkens without letting
    /// anything through, and the scenery keeps its light.
    pub light: f32,
    /// Opacity in `0.0..=1.0`. While it is below `1.0` the PC projection
    /// still shows through (cross-fade in and out of zen).
    pub opacity: f32,
    /// Also leave the PC projection out of the frame. Unlike
    /// [`OverlayFrameOutput::hide_projection`] it does not wait for a native
    /// screen layer: the sky itself fills the view.
    pub hide_projection: bool,
    /// The pictures of the scenery that goes with this sky, one swapchain
    /// each (at most [`MAX_SCENERY_IMAGES`]). The loop keeps them while the
    /// set of sizes stays the same and uploads a picture when its revision
    /// moves.
    pub scenery_images: Vec<Arc<OverlayImage>>,
    /// Scenery composed over the sky and under everything else, far to
    /// near. When the frame has no room for all of them the farthest go
    /// first.
    pub scenery: Vec<SceneryLayer>,
}

/// Most pictures one sky may bring along.
pub const MAX_SCENERY_IMAGES: usize = 6;

/// Shape of a [`SceneryLayer`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SceneryShape {
    /// A flat picture `size` metres wide and high, facing its pose's +Z.
    Quad { size: [f32; 2] },
    /// The inside of a cylinder round its pose's +Y, like
    /// `XrCompositionLayerCylinderKHR` (the picture's middle column at the
    /// pose's -Z). Ignored without `XR_KHR_composition_layer_cylinder`.
    Cylinder {
        radius: f32,
        central_angle: f32,
        aspect_ratio: f32,
    },
}

/// One piece of scenery round the user (a floor, a window frame, a ribbon of
/// light): a picture of [`SkyRequest::scenery_images`] with real depth.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SceneryLayer {
    /// Index into [`SkyRequest::scenery_images`].
    pub image: usize,
    pub pose: RigidPose,
    pub shape: SceneryShape,
    /// Opacity in `0.0..=1.0`, on top of the sky's own.
    pub opacity: f32,
}

/// What the PC is showing, as the loop last presented it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PcContent {
    /// No picture from the PC: not connected, or the stream has not started.
    #[default]
    Nothing,
    /// The PC desktop on a screen layer, with nothing around it.
    Desktop,
    /// A VR game in the projection.
    Game,
}

/// A reference to an Android `ANativeWindow` that a video decoder renders
/// into. Cloning acquires another reference and dropping releases one, so a
/// decoder may keep using the window after the layer was destroyed (its
/// frames then go nowhere).
pub struct NativeWindow {
    window: *mut std::ffi::c_void,
}

// SAFETY: `ANativeWindow` is reference counted and thread safe.
unsafe impl Send for NativeWindow {}
// SAFETY: as above; no method mutates through a shared reference.
unsafe impl Sync for NativeWindow {}

#[cfg(target_os = "android")]
unsafe extern "C" {
    fn ANativeWindow_acquire(window: *mut std::ffi::c_void);
    fn ANativeWindow_release(window: *mut std::ffi::c_void);
}

impl NativeWindow {
    /// Takes over one reference the caller already holds on `window`.
    ///
    /// # Safety
    ///
    /// `window` must be a valid `ANativeWindow*` whose reference the caller
    /// transfers to the returned value.
    #[cfg(target_os = "android")]
    pub(crate) unsafe fn from_owned(window: *mut std::ffi::c_void) -> Self {
        Self { window }
    }

    /// Takes a reference of its own on a `window` somebody else owns.
    ///
    /// # Safety
    ///
    /// `window` must be a valid `ANativeWindow*`.
    #[cfg(target_os = "android")]
    pub(crate) unsafe fn from_borrowed(window: *mut std::ffi::c_void) -> Self {
        // SAFETY: guaranteed by the caller.
        unsafe { ANativeWindow_acquire(window) };
        Self { window }
    }

    /// The `ANativeWindow*`, valid while `self` lives.
    pub fn as_ptr(&self) -> *mut std::ffi::c_void {
        self.window
    }
}

impl Clone for NativeWindow {
    fn clone(&self) -> Self {
        #[cfg(target_os = "android")]
        // SAFETY: `self` holds a reference, so the window is alive.
        unsafe {
            ANativeWindow_acquire(self.window);
        }
        Self {
            window: self.window,
        }
    }
}

impl Drop for NativeWindow {
    fn drop(&mut self) {
        #[cfg(target_os = "android")]
        // SAFETY: releases the reference this value owns.
        unsafe {
            ANativeWindow_release(self.window);
        }
    }
}

impl std::fmt::Debug for NativeWindow {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_tuple("NativeWindow")
            .field(&self.window)
            .finish()
    }
}

/// Most refresh rates reported by `XR_FB_display_refresh_rate`.
pub const MAX_DISPLAY_REFRESH_RATES: usize = 8;

/// Display refresh rates of the headset (`XR_FB_display_refresh_rate`).
/// Empty when the runtime lacks the extension.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DisplayRefresh {
    /// Current rate in hertz; 0 when unknown.
    pub current_hz: f32,
    supported: [f32; MAX_DISPLAY_REFRESH_RATES],
    count: u8,
}

impl DisplayRefresh {
    /// Keeps the finite positive rates, ascending and without duplicates,
    /// up to [`MAX_DISPLAY_REFRESH_RATES`].
    pub fn new(current_hz: f32, rates: &[f32]) -> Self {
        let mut refresh = Self {
            current_hz: if current_hz.is_finite() && current_hz > 0.0 {
                current_hz
            } else {
                0.0
            },
            ..Self::default()
        };
        let mut sorted: Vec<f32> = rates
            .iter()
            .copied()
            .filter(|rate| rate.is_finite() && *rate > 0.0)
            .collect();
        sorted.sort_by(f32::total_cmp);
        sorted.dedup_by(|a, b| (*a - *b).abs() < 0.01);
        for rate in sorted.into_iter().take(MAX_DISPLAY_REFRESH_RATES) {
            refresh.supported[usize::from(refresh.count)] = rate;
            refresh.count += 1;
        }
        refresh
    }

    /// Supported rates in hertz, ascending.
    pub fn supported(&self) -> &[f32] {
        &self.supported[..usize::from(self.count)]
    }

    /// The supported rate within 0.5 Hz of `hz` (runtimes report 72.0 or
    /// 72.00001 alike).
    pub fn matching(&self, hz: f32) -> Option<f32> {
        self.supported()
            .iter()
            .copied()
            .find(|rate| (rate - hz).abs() < 0.5)
    }
}

/// Backdrop blur region rounded-rectangle quad in world space (`Con blur` mode).
/// When `OverlayFrameOutput::glass_blur_quads` is empty, `snail-openxr-client`
/// performs zero GPU blur work (`0` GPU cost).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlassBlurQuad {
    /// Quad center and orientation; faces `+Z` of `pose`.
    pub pose: RigidPose,
    /// Width and height in metres.
    pub size: [f32; 2],
    /// Corner radius in metres (`0` for rectangular).
    pub corner_radius_m: f32,
    /// Fade in `0.0..=1.0`, normally the opacity of the panel it sits under.
    pub opacity: f32,
}

impl GlassBlurQuad {
    /// Returns this quad faded to `opacity`.
    #[must_use]
    pub const fn with_opacity(mut self, opacity: f32) -> Self {
        self.opacity = opacity;
        self
    }

    #[must_use]
    pub fn is_submittable(&self) -> bool {
        self.pose.position.iter().all(|v| v.is_finite())
            && self.pose.orientation.iter().all(|v| v.is_finite())
            && self.size[0].is_finite()
            && self.size[1].is_finite()
            && self.size[0] >= 1e-3
            && self.size[1] >= 1e-3
            && self.corner_radius_m.is_finite()
            && self.corner_radius_m >= 0.0
            && self.opacity.is_finite()
            && self.opacity > 0.0
    }
}

/// Maximum number of backdrop blur quads submitted per frame.
pub const MAX_GLASS_BLUR_QUADS: usize = 16;

/// State of a physical Bluetooth/USB Android gamepad forwarded from the OS.
/// Uses the exact same button bitmask and axis ranges as `snail_protocol::GamepadState`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AndroidGamepadSnapshot {
    pub buttons: u16,
    pub lt: u8,
    pub rt: u8,
    pub lx: i16,
    pub ly: i16,
    pub rx: i16,
    pub ry: i16,
}

/// What the loop knows this frame. Poses are `None` when not located (session
/// not focused, controller asleep, tracking lost).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OverlayFrameInput {
    /// Headset monotonic time when the frame is predicted to be displayed.
    pub display_time: TimestampNs,
    pub reference_space_generation: ReferenceSpaceGeneration,
    /// The session has input focus (no system UI on top).
    pub focused: bool,
    pub head: Option<RigidPose>,
    /// `[left, right]` aim poses: origin at the controller tip, pointing -Z.
    pub aim: [Option<RigidPose>; 2],
    /// `[left, right]` grip poses (`/input/grip/pose`): origin in the
    /// handle, +Y out of the top face, -Z along the closed fist.
    pub grip: [Option<RigidPose>; 2],
    /// `[left, right]` raw controller input.
    pub inputs: [Option<ControllerInputSnapshot>; 2],
    /// Headset refresh rates; empty without `XR_FB_display_refresh_rate`.
    pub display_refresh: DisplayRefresh,
    /// Active desktop screen geometry when presenting the desktop layer, so
    /// the overlay can cast controller pointers against it (`POINTER_V1`).
    pub desktop_shape: Option<crate::DesktopShape>,
    /// The «Gota» layers of [`OverlayClient::goo_layer_specs`] can be drawn.
    /// `false` when none were declared or the GPU path failed to start: the
    /// client then falls back to plain image quads (plan B).
    pub goo_available: bool,
    /// `XR_KHR_composition_layer_color_scale_bias` is available, so
    /// [`OverlayQuad::opacity`] smoothly fades quad layers.
    pub opacity_available: bool,
    /// `[left, right]` tracked bare hands that replaced their controller, in
    /// the same space as `head`. Their pinches are already in `inputs`.
    pub optical_hands: [Option<snail_core::HandTrackingHand>; 2],
    /// Measured GPU cost of backdrop glass blur in microseconds (`0` when inactive).
    pub glass_blur_gpu_us: u32,
    /// Last frame had something to blur (PC stream or sky). Without it glass
    /// panels should fall back to their solid look.
    pub glass_blur_source: bool,
    /// Physical Bluetooth/USB Android gamepad snapshot, when one has reported input.
    pub android_gamepad: Option<AndroidGamepadSnapshot>,
}

/// What the client wants this frame. The loop clears it before each call and
/// copies `inputs` into `forwarded_inputs`, so a client that does nothing
/// forwards everything unchanged.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OverlayFrameOutput {
    /// Real GPU backdrop blur quads composed behind [`Self::goo`] and [`Self::quads`].
    pub glass_blur_quads: Vec<GlassBlurQuad>,
    /// Composed in order, after the projection layer and [`Self::goo`].
    pub quads: Vec<OverlayQuad>,
    /// «Gota» layers, composed in order before [`Self::quads`] (cleared each
    /// frame). Ignored unless [`OverlayFrameInput::goo_available`].
    pub goo: Vec<GooQuad>,
    /// Closer «Gota» layers (such as the controller watch), composed in order
    /// *after* [`Self::quads`] so the distant menu panel cannot occlude them.
    pub foreground_goo: Vec<GooQuad>,
    /// Image quads (such as the watch laser/cursor) composed in order *after*
    /// [`Self::foreground_goo`].
    pub foreground_quads: Vec<OverlayQuad>,
    /// `[left, right]` input published to the PC instead of the raw input.
    pub forwarded_inputs: [Option<ControllerInputSnapshot>; 2],
    /// `[left, right]` bare hands whose pinch a headset gesture owns, so it
    /// is withheld from the PC (cleared each frame).
    pub pinch_claimed: [bool; 2],
    /// Local vibrations (at most a few per frame are applied).
    pub haptics: Vec<HapticPulse>,
    /// Display refresh rate to switch to; ignored unless it is one of
    /// [`DisplayRefresh::supported`] and differs from the current one.
    pub request_refresh_hz: Option<f32>,
    /// Size and shape of the desktop screen (UX-11). Kept between frames.
    pub desktop_layout: crate::DesktopLayout,
    /// Place the desktop screen in front of the head again (cleared each frame).
    pub desktop_recenter: bool,
    /// Brightness of the content the PC sends (projection, desktop screen
    /// and native desktop layer). Kept between frames.
    pub brightness: ContentBrightness,
    /// How the PC's picture is composed. Kept between frames.
    pub compositor: CompositorPrefs,
    /// Native video layer to keep alive and compose (cleared each frame).
    /// The loop creates its surface on the first request, recreates it when
    /// the size changes and destroys it once no request comes.
    pub surface_layer: Option<SurfaceLayerRequest>,
    /// Leave the PC projection out of the frame, so only the overlay layers
    /// show (desktop mode). Honoured only while a native surface layer is
    /// composed; otherwise the screen would vanish with it (cleared each
    /// frame).
    pub hide_projection: bool,
    /// Sky cube to compose right after the projection (cleared each frame).
    pub sky: Option<SkyRequest>,
    /// The room seen through the headset's cameras (cleared each frame).
    pub passthrough: Option<PassthroughRequest>,
    /// The room as measured by the depth sensor (cleared each frame).
    pub room_tones: Option<RoomTones>,
    /// 3D controllers, composed over [`Self::quads`] (a panel farther away must
    /// not cover the user's hands) and under the foreground ones; at most
    /// [`MAX_CONTROLLERS`] (cleared each frame).
    pub controllers: Vec<ControllerModel>,
    /// Leave the PC's desktop screen out of the frame (cleared each frame).
    pub hide_desktop: bool,
}

/// Most [`ControllerModel`]s drawn in one frame.
pub const MAX_CONTROLLERS: usize = 4;

/// What of a controller can be lit, as an index into [`ControllerModel::lit`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ControllerPart {
    Trigger,
    Grip,
    Stick,
    /// A, or X on the left.
    Low,
    /// B, or Y on the left.
    High,
    /// The ≡ button; only on the left.
    Menu,
}

impl ControllerPart {
    pub const COUNT: usize = 6;
}

/// A Touch Plus controller drawn in 3D.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ControllerModel {
    pub right: bool,
    /// Its aim pose: origin at the tip, pointing -Z.
    pub pose: RigidPose,
    /// Around the aim origin; `1.0` is the real size.
    pub scale: f32,
    /// See-through, for a controller that is not the user's.
    pub ghost: bool,
    pub opacity: f32,
    /// What its buttons do.
    pub input: ControllerInputSnapshot,
    /// How much each [`ControllerPart`] is lit, in `0.0..=1.0`.
    pub lit: [f32; ControllerPart::COUNT],
}

/// The room around the user as black squares and straight lines, from the
/// depth sensor
/// (`XR_META_environment_depth`), also in the dark. Composed over the PC
/// projection, the sky and [`PassthroughRequest`], under every screen and
/// panel. The runtime measures only while passthrough runs, so a client asks
/// for both (the cameras may be at opacity `0.0`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RoomTones {
    /// Fade in `0.0..=1.0`, the hands included.
    pub opacity: f32,
    /// How bright the lines are; `1.0` is the usual.
    pub strength: f32,
    /// Cover of the black squares between the lines in `0.0..=1.0`.
    pub squares: f32,
    pub color: [f32; 3],
    /// Show only what is near the head or the hands.
    pub near_only: bool,
}

impl RoomTones {
    /// The fade to apply: within `0.0..=1.0`, and `0.0` when not a number.
    #[must_use]
    pub fn opacity(&self) -> f32 {
        if self.opacity.is_finite() {
            self.opacity.clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    /// The cover to apply: within `0.0..=1.0`, and `0.0` when not a number.
    #[must_use]
    pub fn squares(&self) -> f32 {
        if self.squares.is_finite() {
            self.squares.clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    /// The brightness to apply: within `0.0..=4.0`, and `0.0` when not a number.
    #[must_use]
    pub fn strength(&self) -> f32 {
        if self.strength.is_finite() {
            self.strength.clamp(0.0, 4.0)
        } else {
            0.0
        }
    }

    /// The colour to apply, each channel within `0.0..=1.0`.
    #[must_use]
    pub fn color(&self) -> [f32; 3] {
        self.color.map(|v| {
            if v.is_finite() {
                v.clamp(0.0, 1.0)
            } else {
                0.0
            }
        })
    }
}

/// The room around the user (`XR_FB_passthrough`), composed by the system
/// over the PC projection and the sky, and under every screen and panel. The
/// cameras run while requests keep coming, also at opacity `0.0`, and stop
/// shortly after the last one. Without the extension it is ignored.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PassthroughRequest {
    /// Opacity in `0.0..=1.0`: below `1.0` what is underneath shows through.
    pub opacity: f32,
    /// Colour and alpha of real-time camera edge detection (`XrPassthroughStyleFB::edge_color`).
    /// Alpha `0.0` disables edge rendering; values in `0.0..=1.0` draw glowing room outlines over the VR view.
    pub edge_color: [f32; 4],
    /// Boost passthrough brightness and contrast (`XrPassthroughBrightnessContrastSaturationFB`)
    /// to improve edge visibility in dim rooms.
    pub low_light_boost: bool,
    /// Also leave the PC projection out of the frame: the room fills the
    /// view. Honoured only while the room is actually composed.
    pub hide_projection: bool,
    /// Show the room only on this rectangle instead of all around
    /// (`XR_FB_triangle_mesh`).
    pub window: Option<PassthroughWindow>,
}

/// A rectangle of the room, fixed in the tracking space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PassthroughWindow {
    /// Centre of the rectangle; it faces its `+Z`.
    pub pose: RigidPose,
    /// Width and height in metres.
    pub size: [f32; 2],
}

impl PassthroughWindow {
    /// True when the pose is finite and both extents are positive and finite.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.pose.position.iter().all(|v| v.is_finite())
            && self.pose.orientation.iter().all(|v| v.is_finite())
            && self.size[0].is_finite()
            && self.size[1].is_finite()
            && self.size[0] > 0.0
            && self.size[1] > 0.0
    }
}

impl PassthroughRequest {
    /// The opacity to apply: within `0.0..=1.0`, and `0.0` when not a number.
    #[must_use]
    pub fn opacity(&self) -> f32 {
        if self.opacity.is_finite() {
            self.opacity.clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    /// The edge colour to apply: each channel clamped to `0.0..=1.0`, and `0.0`
    /// when not finite.
    #[must_use]
    pub fn edge_color(&self) -> [f32; 4] {
        self.edge_color.map(|v| {
            if v.is_finite() {
                v.clamp(0.0, 1.0)
            } else {
                0.0
            }
        })
    }

    /// True when either the camera image or its detected edges are visible.
    #[must_use]
    pub fn is_visible(&self) -> bool {
        self.opacity() > 0.001 || self.edge_color()[3] > 0.001
    }
}

/// Colour space the panel reads the app's pictures in (`XR_FB_color_space`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PanelColorSpace {
    /// Never set: whatever the runtime does on its own.
    #[default]
    Default,
    /// The one the PC encodes in.
    Rec709,
    /// The Quest's own.
    Quest,
    /// The panel's full gamut, unconverted.
    Unmanaged,
}

impl PanelColorSpace {
    pub const ALL: [Self; 4] = [Self::Default, Self::Rec709, Self::Quest, Self::Unmanaged];
}

/// How the headset shows the PC's picture. All off by default.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CompositorPrefs {
    /// Draw the projection at the size of the stream instead of the size the
    /// runtime recommends, so the picture is not scaled twice.
    pub stream_sized: bool,
    /// The compositor sharpens the PC's picture
    /// (`XR_FB_composition_layer_settings`). The PC's own sharpening adds up.
    pub sharpen: bool,
    pub color_space: PanelColorSpace,
    /// Draw the decoder's image straight onto the swapchain (VQ-5).
    pub single_pass: bool,
}

/// Application side of the overlay layers. Called on the XR thread: every
/// method must return quickly and never block.
pub trait OverlayClient {
    /// Swapchain sizes, queried once before the frame loop.
    fn layer_specs(&self) -> Vec<OverlayLayerSpec>;

    /// Called once per rendered frame.
    fn frame(&mut self, input: &OverlayFrameInput, output: &mut OverlayFrameOutput);

    /// The newest image of `layer` when its revision is greater than
    /// `uploaded_revision` (0 = nothing uploaded yet), otherwise `None`.
    fn latest_image(&mut self, layer: usize, uploaded_revision: u64) -> Option<Arc<OverlayImage>>;

    /// «Gota» layer sizes, queried once before the frame loop. At most
    /// [`MAX_GOO_LAYERS`].
    fn goo_layer_specs(&self) -> Vec<GooLayerSpec> {
        Vec::new()
    }

    /// The newest content atlas of «Gota» layer `layer`, like
    /// [`Self::latest_image`]. Until one arrives the atlas is transparent.
    fn latest_goo_atlas(
        &mut self,
        layer: usize,
        uploaded_revision: u64,
    ) -> Option<Arc<OverlayImage>> {
        let _ = (layer, uploaded_revision);
        None
    }

    /// The surface of [`OverlayFrameOutput::surface_layer`] exists now:
    /// decoders render into `window` (`width × height` buffers).
    fn surface_layer_created(&mut self, window: NativeWindow, width: u32, height: u32) {
        let _ = (window, width, height);
    }

    /// The surface layer is gone (no more requests, a new size, or the
    /// runtime refused it); frames rendered into the old window are lost.
    fn surface_layer_destroyed(&mut self) {}

    /// The OpenXR runtime refused to create the surface swapchain for the
    /// native desktop layer; fall back to PC eye-compositing if available.
    fn surface_layer_unavailable(&mut self) {}

    /// Anchor of the desktop screen (UX-11) recentred in front of `head`:
    /// when the desktop first shows and on
    /// [`OverlayFrameOutput::desktop_recenter`]. The screen goes `distance`
    /// metres along the anchor's -Z, facing its +Z. Defaults to
    /// [`crate::desktop_anchor`] (the head's heading on the horizon).
    fn desktop_anchor(&self, head: RigidPose) -> RigidPose {
        crate::desktop_anchor(head)
    }

    /// What the PC showed in the frame before this one; called before
    /// [`Self::frame`]. A client may fill the empty view around it.
    fn pc_content(&mut self, _content: PcContent) {}

    /// Whether [`OverlayFrameOutput::passthrough`] can be honoured (`full`),
    /// and also with a [`PassthroughWindow`] (`window`); called
    /// before [`Self::frame`]. A client should not offer it otherwise.
    fn passthrough_available(&mut self, _full: bool, _window: bool) {}

    /// Whether [`OverlayFrameOutput::room_tones`] can be honoured, given the
    /// permission to measure the room; called before [`Self::frame`].
    fn room_tones_available(&mut self, _available: bool) {}

    /// The wearer is resting (sleep mode), so the headset may slow down.
    fn resting(&self) -> bool {
        false
    }

    /// The hands are not needed for now, so the headset may stop looking for
    /// them (it takes cameras and a fast loop of its own).
    fn hands_resting(&self) -> bool {
        false
    }

    /// Called whenever OpenXR reports initial or changed physical headset
    /// optics (IPD and per-eye FOV).
    fn on_headset_optics(&mut self, _optics: snail_core::HeadsetOptics) {}

    /// Whether optical OpenXR hand tracking (`XR_EXT_hand_tracking`) should be
    /// polled on this frame (controlled by the PC server; defaults to `true`).
    fn hand_tracking_enabled(&self) -> bool {
        true
    }

    /// The PC receives tracked hands this session, so a bare hand may replace
    /// its controller.
    fn hand_tracking_streaming(&self) -> bool {
        false
    }

    /// Publishes the latest optical OpenXR hand tracking sample (`[left, right]`).
    fn on_hand_tracking(&mut self, _snapshot: snail_core::HandTrackingSnapshot) {}

    /// Called when OpenXR reports user presence change via `XR_EXT_user_presence`.
    fn on_user_presence(&mut self, _present: bool) {}

    /// What the Meta body tracker should do, read every frame. Off by default.
    fn meta_body_request(&self) -> snail_core::MetaBodyRequest {
        snail_core::MetaBodyRequest::default()
    }

    /// Publishes the latest Meta body sample while the tracker runs.
    fn on_meta_body(&mut self, _snapshot: snail_core::MetaBodySnapshot) {}

    /// The user's rest skeleton, once per `skeleton_changed_count`.
    fn on_meta_body_skeleton(&mut self, _skeleton: snail_core::MetaBodySkeletonSnapshot) {}
}

/// Overlay that draws nothing and forwards input unchanged.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoOverlay;

impl OverlayClient for NoOverlay {
    fn layer_specs(&self) -> Vec<OverlayLayerSpec> {
        Vec::new()
    }

    fn frame(&mut self, _input: &OverlayFrameInput, _output: &mut OverlayFrameOutput) {}

    fn latest_image(
        &mut self,
        _layer: usize,
        _uploaded_revision: u64,
    ) -> Option<Arc<OverlayImage>> {
        None
    }
}

/// An optional overlay: `None` behaves like [`NoOverlay`].
impl<T: OverlayClient> OverlayClient for Option<T> {
    fn layer_specs(&self) -> Vec<OverlayLayerSpec> {
        self.as_ref().map(T::layer_specs).unwrap_or_default()
    }

    fn frame(&mut self, input: &OverlayFrameInput, output: &mut OverlayFrameOutput) {
        if let Some(overlay) = self {
            overlay.frame(input, output);
        }
    }

    fn latest_image(&mut self, layer: usize, uploaded_revision: u64) -> Option<Arc<OverlayImage>> {
        self.as_mut()?.latest_image(layer, uploaded_revision)
    }

    fn goo_layer_specs(&self) -> Vec<GooLayerSpec> {
        self.as_ref().map(T::goo_layer_specs).unwrap_or_default()
    }

    fn latest_goo_atlas(
        &mut self,
        layer: usize,
        uploaded_revision: u64,
    ) -> Option<Arc<OverlayImage>> {
        self.as_mut()?.latest_goo_atlas(layer, uploaded_revision)
    }

    fn surface_layer_created(&mut self, window: NativeWindow, width: u32, height: u32) {
        if let Some(overlay) = self {
            overlay.surface_layer_created(window, width, height);
        }
    }

    fn surface_layer_destroyed(&mut self) {
        if let Some(overlay) = self {
            overlay.surface_layer_destroyed();
        }
    }

    fn surface_layer_unavailable(&mut self) {
        if let Some(overlay) = self {
            overlay.surface_layer_unavailable();
        }
    }

    fn desktop_anchor(&self, head: RigidPose) -> RigidPose {
        match self {
            Some(overlay) => overlay.desktop_anchor(head),
            None => crate::desktop_anchor(head),
        }
    }

    fn on_headset_optics(&mut self, optics: snail_core::HeadsetOptics) {
        if let Some(overlay) = self {
            overlay.on_headset_optics(optics);
        }
    }

    fn hand_tracking_enabled(&self) -> bool {
        self.as_ref().is_none_or(T::hand_tracking_enabled)
    }

    fn pc_content(&mut self, content: PcContent) {
        if let Some(overlay) = self {
            overlay.pc_content(content);
        }
    }

    fn passthrough_available(&mut self, full: bool, window: bool) {
        if let Some(overlay) = self {
            overlay.passthrough_available(full, window);
        }
    }

    fn room_tones_available(&mut self, available: bool) {
        if let Some(overlay) = self {
            overlay.room_tones_available(available);
        }
    }

    fn resting(&self) -> bool {
        self.as_ref().is_some_and(T::resting)
    }

    fn hands_resting(&self) -> bool {
        self.as_ref().is_some_and(T::hands_resting)
    }

    fn hand_tracking_streaming(&self) -> bool {
        self.as_ref().is_some_and(T::hand_tracking_streaming)
    }

    fn on_hand_tracking(&mut self, snapshot: snail_core::HandTrackingSnapshot) {
        if let Some(overlay) = self {
            overlay.on_hand_tracking(snapshot);
        }
    }

    fn meta_body_request(&self) -> snail_core::MetaBodyRequest {
        self.as_ref().map(T::meta_body_request).unwrap_or_default()
    }

    fn on_meta_body(&mut self, snapshot: snail_core::MetaBodySnapshot) {
        if let Some(overlay) = self {
            overlay.on_meta_body(snapshot);
        }
    }

    fn on_meta_body_skeleton(&mut self, skeleton: snail_core::MetaBodySkeletonSnapshot) {
        if let Some(overlay) = self {
            overlay.on_meta_body_skeleton(skeleton);
        }
    }

    fn on_user_presence(&mut self, present: bool) {
        if let Some(overlay) = self {
            overlay.on_user_presence(present);
        }
    }
}

/// Copies premultiplied RGBA8 `source` into `destination`, swapping red and
/// blue when the swapchain is BGRA.
pub fn copy_overlay_pixels(source: &[u8], destination: &mut [u8], bgra: bool) {
    let length = source.len().min(destination.len());
    let (source, destination) = (&source[..length], &mut destination[..length]);
    if !bgra {
        destination.copy_from_slice(source);
        return;
    }
    let (source, _) = source.as_chunks::<4>();
    let (destination, _) = destination.as_chunks_mut::<4>();
    for (from, to) in source.iter().zip(destination) {
        *to = [from[2], from[1], from[0], from[3]];
    }
}

/// True when `quad` can be submitted: known layer, finite pose with a unit
/// quaternion, positive finite size, and finite positive opacity in `0.0..=1.0`.
pub fn quad_is_submittable(quad: &OverlayQuad, layer_count: usize) -> bool {
    let finite = |values: &[f32]| values.iter().all(|value| value.is_finite());
    let [x, y, z, w] = quad.pose.orientation;
    let norm = x * x + y * y + z * z + w * w;
    quad.layer < layer_count
        && finite(&quad.pose.position)
        && finite(&quad.pose.orientation)
        && (norm - 1.0).abs() < 1e-3
        && quad.size.iter().all(|side| side.is_finite() && *side > 0.0)
        && quad.opacity.is_finite()
        && quad.opacity > 0.0
        && quad.opacity <= 1.0
}

/// True when `quad` should be submitted given runtime opacity support.
///
/// Without `XR_KHR_composition_layer_color_scale_bias`, quads below
/// [`MIN_OPAQUE_FALLBACK_OPACITY`] are skipped instead of rendering opaque.
pub fn quad_should_submit(quad: &OverlayQuad, layer_count: usize, opacity_supported: bool) -> bool {
    quad_is_submittable(quad, layer_count)
        && (opacity_supported || quad.opacity >= MIN_OPAQUE_FALLBACK_OPACITY)
}

/// True when `quad` can be submitted: known layer, finite pose with a unit
/// quaternion and a positive finite size.
pub fn goo_quad_is_submittable(quad: &GooQuad, layer_count: usize) -> bool {
    quad_is_submittable(
        &OverlayQuad::new(quad.layer, quad.pose, quad.size),
        layer_count,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quad(layer: usize) -> OverlayQuad {
        OverlayQuad::new(layer, RigidPose::IDENTITY, [1.0, 0.5])
    }

    #[test]
    fn crop_maps_to_a_pixel_rectangle_inside_the_image() {
        assert_eq!(quad(0).crop_pixels(160, 720), (0, 0, 160, 720));
        let right_half = quad(0).with_crop([0.5, 0.0, 1.0, 1.0]);
        assert_eq!(right_half.crop_pixels(160, 720), (80, 0, 80, 720));
        let sliver = quad(0).with_crop([1.0, 0.0, 1.0, 1.0]);
        assert_eq!(sliver.crop_pixels(160, 720), (159, 0, 1, 720));
        let wild = quad(0).with_crop([f32::NAN, -1.0, 9.0, 0.5]);
        assert_eq!(wild.crop_pixels(160, 720), (0, 0, 160, 360));
    }

    /// Records what reaches it through the `Option` wrapper the app uses.
    #[derive(Default)]
    struct HandProbe {
        received: usize,
    }

    impl OverlayClient for HandProbe {
        fn layer_specs(&self) -> Vec<OverlayLayerSpec> {
            Vec::new()
        }

        fn frame(&mut self, _input: &OverlayFrameInput, _output: &mut OverlayFrameOutput) {}

        fn latest_image(&mut self, _layer: usize, _revision: u64) -> Option<Arc<OverlayImage>> {
            None
        }

        fn hand_tracking_enabled(&self) -> bool {
            false
        }

        fn hand_tracking_streaming(&self) -> bool {
            true
        }

        fn on_hand_tracking(&mut self, _snapshot: snail_core::HandTrackingSnapshot) {
            self.received += 1;
        }
    }

    #[test]
    fn an_optional_overlay_forwards_hand_tracking() {
        use snail_core::{ClockDomain, ReferenceSpaceGeneration, TimestampNs};

        let mut overlay = Some(HandProbe::default());
        assert!(!overlay.hand_tracking_enabled());
        assert!(overlay.hand_tracking_streaming());
        let time = TimestampNs::new(ClockDomain::Headset, 1);
        overlay.on_hand_tracking(snail_core::HandTrackingSnapshot {
            observed_time: time,
            pose_time: time,
            reference_space_generation: ReferenceSpaceGeneration::INITIAL,
            hands: [None; 2],
        });
        assert_eq!(overlay.map(|probe| probe.received), Some(1));
        assert!(None::<HandProbe>.hand_tracking_enabled());
        assert!(!None::<HandProbe>.hand_tracking_streaming());
    }

    #[test]
    fn bgra_copy_swaps_red_and_blue_only() {
        let source = [1, 2, 3, 4, 5, 6, 7, 8];
        let mut rgba = [0; 8];
        copy_overlay_pixels(&source, &mut rgba, false);
        assert_eq!(rgba, source);
        let mut bgra = [0; 8];
        copy_overlay_pixels(&source, &mut bgra, true);
        assert_eq!(bgra, [3, 2, 1, 4, 7, 6, 5, 8]);
    }

    #[test]
    fn invalid_quads_are_not_submitted() {
        assert!(quad_is_submittable(&quad(0), 1));
        assert!(!quad_is_submittable(&quad(1), 1));
        let mut bad = quad(0);
        bad.pose.orientation = [0.0, 0.0, 0.0, 2.0];
        assert!(!quad_is_submittable(&bad, 1));
        bad = quad(0);
        bad.pose.position[1] = f32::NAN;
        assert!(!quad_is_submittable(&bad, 1));
        bad = quad(0);
        bad.size = [0.0, 1.0];
        assert!(!quad_is_submittable(&bad, 1));
        assert!(!quad_is_submittable(&quad(0).with_opacity(0.0), 1));
        assert!(!quad_is_submittable(&quad(0).with_opacity(-0.1), 1));
        assert!(!quad_is_submittable(&quad(0).with_opacity(1.1), 1));
        assert!(!quad_is_submittable(&quad(0).with_opacity(f32::NAN), 1));
        assert!(quad_is_submittable(&quad(0).with_opacity(0.5), 1));
    }

    #[test]
    fn quad_opacity_builds_premultiplied_scale_and_fallback_cutoff() {
        assert_eq!(quad_color_scale(1.0, 1.0), None);
        assert_eq!(quad_color_scale(0.99995, 1.0), None);
        assert_eq!(quad_color_scale(0.5, 1.0), Some([0.5, 0.5, 0.5, 0.5]));
        assert_eq!(quad_color_scale(0.0, 1.0), Some([0.0, 0.0, 0.0, 0.0]));
        assert_eq!(quad_color_scale(f32::NAN, 1.0), None);

        let faint = quad(0).with_opacity(0.01);
        assert!(quad_should_submit(&quad(0).with_brightness(0.03), 1, false));
        assert!(quad_should_submit(&faint, 1, true));
        assert!(!quad_should_submit(&faint, 1, false));
        let visible = quad(0).with_opacity(0.05);
        assert!(quad_should_submit(&visible, 1, true));
        assert!(quad_should_submit(&visible, 1, false));
    }

    #[test]
    fn brightness_darkens_colour_but_keeps_alpha() {
        assert_eq!(quad_color_scale(1.0, 0.25), Some([0.25, 0.25, 0.25, 1.0]));
        assert_eq!(quad_color_scale(0.5, 0.5), Some([0.25, 0.25, 0.25, 0.5]));
        assert_eq!(quad_color_scale(1.0, f32::INFINITY), None);
        assert_eq!(quad_color_scale(1.0, 2.0), None);
        assert_eq!(quad_color_scale(1.0, -1.0), Some([0.0, 0.0, 0.0, 1.0]));

        assert_eq!(OverlayFrameOutput::default().brightness.scale(), 1.0);
        assert_eq!(ContentBrightness::default().dimmed(), None);
        assert_eq!(ContentBrightness::new(0.4).dimmed(), Some(0.4));
        assert_eq!(ContentBrightness::new(f32::NAN).dimmed(), None);
        assert_eq!(ContentBrightness::new(3.0).scale(), 1.0);
        assert_eq!(ContentBrightness::new(-3.0).scale(), 0.0);
    }

    #[test]
    fn image_and_spec_validation() {
        let spec = OverlayLayerSpec {
            width: 2,
            height: 3,
        };
        assert!(spec.is_valid());
        assert!(!OverlayLayerSpec {
            width: 0,
            height: 3
        }
        .is_valid());
        let image = OverlayImage {
            width: 2,
            height: 3,
            revision: 1,
            rgba: vec![0; 24],
        };
        assert!(image.matches(spec));
        assert!(!OverlayImage {
            rgba: vec![0; 20],
            ..image
        }
        .matches(spec));
    }

    #[test]
    fn refresh_rates_are_sorted_and_matched_loosely() {
        let refresh = DisplayRefresh::new(72.0, &[90.0, 72.0, f32::NAN, 120.0, 72.00001, -1.0]);
        assert_eq!(refresh.supported(), [72.0, 90.0, 120.0]);
        assert_eq!(refresh.matching(90.2), Some(90.0));
        assert_eq!(refresh.matching(80.0), None);
        assert_eq!(DisplayRefresh::new(f32::INFINITY, &[]).current_hz, 0.0);
        let many: Vec<f32> = (1..=20).map(|hz| hz as f32 * 10.0).collect();
        assert_eq!(
            DisplayRefresh::new(0.0, &many).supported().len(),
            MAX_DISPLAY_REFRESH_RATES
        );
    }

    #[test]
    fn no_overlay_is_inert() {
        let mut overlay = NoOverlay;
        assert!(overlay.layer_specs().is_empty());
        assert!(overlay.latest_image(0, 0).is_none());
        assert!(overlay.goo_layer_specs().is_empty());
        assert!(overlay.latest_goo_atlas(0, 0).is_none());
        let mut none: Option<NoOverlay> = None;
        assert!(none.goo_layer_specs().is_empty());
        assert!(none.latest_goo_atlas(0, 0).is_none());
    }

    #[test]
    fn goo_specs_and_quads_are_validated() {
        let spec = GooLayerSpec {
            width: 1024,
            height: 640,
            atlas_width: 1024,
            atlas_height: 1024,
        };
        assert!(spec.is_valid());
        assert_eq!(spec.atlas().width, 1024);
        assert!(!GooLayerSpec {
            atlas_height: MAX_OVERLAY_EXTENT + 1,
            ..spec
        }
        .is_valid());
        let scene = snail_ui::GooScene::new(
            snail_ui::GooField::new(10.0),
            snail_ui::Appearance::Nacar.liquid(),
        );
        let quad = GooQuad {
            layer: 0,
            pose: RigidPose::IDENTITY,
            size: [0.8, 0.5],
            uniforms: scene.uniforms(),
            brightness: 1.0,
        };
        assert!(goo_quad_is_submittable(&quad, 1));
        assert!(!goo_quad_is_submittable(&quad, 0));
        assert!(!goo_quad_is_submittable(
            &GooQuad {
                size: [f32::NAN, 0.5],
                ..quad
            },
            1
        ));
    }

    #[test]
    fn passthrough_opacity_stays_in_range() {
        let opacity = |value: f32| {
            PassthroughRequest {
                opacity: value,
                ..PassthroughRequest::default()
            }
            .opacity()
        };
        assert_eq!(opacity(0.25), 0.25);
        assert_eq!(opacity(-1.0), 0.0);
        assert_eq!(opacity(2.0), 1.0);
        assert_eq!(opacity(f32::NAN), 0.0);
    }

    #[test]
    fn room_tones_stay_in_range() {
        let wild = RoomTones {
            opacity: f32::NAN,
            strength: 9.0,
            squares: 3.0,
            color: [-1.0, 0.5, f32::INFINITY],
            near_only: false,
        };
        assert_eq!(wild.opacity(), 0.0);
        assert_eq!(wild.strength(), 4.0);
        assert_eq!(wild.squares(), 1.0);
        assert_eq!(wild.color(), [0.0, 0.5, 0.0]);
    }

    #[test]
    fn passthrough_edge_color_clamps_and_handles_non_finite() {
        let clamped = PassthroughRequest {
            edge_color: [-0.5, 0.25, 1.5, f32::NAN],
            ..PassthroughRequest::default()
        }
        .edge_color();
        assert_eq!(clamped, [0.0, 0.25, 1.0, 0.0]);

        let inf = PassthroughRequest {
            edge_color: [f32::INFINITY, f32::NEG_INFINITY, 0.5, 1.0],
            ..PassthroughRequest::default()
        }
        .edge_color();
        assert_eq!(inf, [0.0, 0.0, 0.5, 1.0]);
    }

    #[test]
    fn passthrough_is_visible_for_pure_wireframe() {
        let hidden = PassthroughRequest::default();
        assert!(!hidden.is_visible());

        let wireframe = PassthroughRequest {
            opacity: 0.0,
            edge_color: [0.0, 1.0, 0.5, 0.8],
            ..PassthroughRequest::default()
        };
        assert!(wireframe.is_visible());

        let tiny_alpha = PassthroughRequest {
            opacity: 0.0,
            edge_color: [0.0, 1.0, 0.5, 0.001],
            ..PassthroughRequest::default()
        };
        assert!(!tiny_alpha.is_visible());
    }
}

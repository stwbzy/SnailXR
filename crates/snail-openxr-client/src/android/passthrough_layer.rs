//! The room seen through the headset's cameras (`XR_FB_passthrough`).
//!
//! The system compositor draws the picture: the app never sees the pixels, so
//! nothing of the room can reach the PC or a clip. The feature and its layer
//! only exist while the application asks for them, because running cameras
//! cost power.
//!
//! A window is the same layer with the `PROJECTED` purpose: the cameras show
//! only on a triangle mesh placed in the tracking space.
//!
//! Both objects are created already running: `openxr` 0.21.1 implements
//! `Passthrough::start` with `xrPassthroughPauseFB` and does not expose the
//! handle needed to call the right function, so stopping is destroying.

use openxr as xr;
use xr::sys::Handle as _;

use crate::{PassthroughRequest, PassthroughWindow, RigidPose};

/// Frames without a request before the cameras stop (about two seconds), so
/// leaving and coming back does not restart them.
const IDLE_FRAMES: u32 = 180;

/// The rectangle a `PROJECTED` layer shows the room on: a unit quad, placed
/// and sized by its geometry instance.
struct Surface {
    geometry: xr::sys::GeometryInstanceFB,
    mesh: xr::sys::TriangleMeshFB,
    destroy_geometry: xr::sys::pfn::DestroyGeometryInstanceFB,
    destroy_mesh: xr::sys::pfn::DestroyTriangleMeshFB,
    placed: PassthroughWindow,
}

impl Drop for Surface {
    fn drop(&mut self) {
        // SAFETY: both handles are live, owned by `self` and destroyed once,
        // the instance before the mesh it uses.
        unsafe {
            (self.destroy_geometry)(self.geometry);
            (self.destroy_mesh)(self.mesh);
        }
    }
}

const fn posef(pose: RigidPose) -> xr::Posef {
    let [x, y, z, w] = pose.orientation;
    let [px, py, pz] = pose.position;
    xr::Posef {
        orientation: xr::Quaternionf { x, y, z, w },
        position: xr::Vector3f {
            x: px,
            y: py,
            z: pz,
        },
    }
}

const fn scale(size: [f32; 2]) -> xr::Vector3f {
    xr::Vector3f {
        x: size[0],
        y: size[1],
        z: 1.0,
    }
}

impl Surface {
    fn create(
        instance: &xr::Instance,
        session: &xr::Session<xr::Vulkan>,
        layer: xr::sys::PassthroughLayerFB,
        space: xr::sys::Space,
        window: PassthroughWindow,
    ) -> Result<Self, xr::sys::Result> {
        const CORNERS: [[f32; 2]; 4] = [[-0.5, -0.5], [0.5, -0.5], [0.5, 0.5], [-0.5, 0.5]];
        const TRIANGLES: [u32; 6] = [0, 1, 2, 0, 2, 3];
        let missing = xr::sys::Result::ERROR_EXTENSION_NOT_PRESENT;
        let meshes = instance.exts().fb_triangle_mesh.as_ref().ok_or(missing)?;
        let passthrough = instance.exts().fb_passthrough.as_ref().ok_or(missing)?;
        let vertices = CORNERS.map(|[x, y]| xr::Vector3f { x, y, z: 0.0 });
        let mesh_info = xr::sys::TriangleMeshCreateInfoFB {
            ty: xr::sys::TriangleMeshCreateInfoFB::TYPE,
            next: std::ptr::null(),
            flags: xr::sys::TriangleMeshFlagsFB::EMPTY,
            winding_order: xr::sys::WindingOrderFB::UNKNOWN,
            vertex_count: 4,
            vertex_buffer: vertices.as_ptr(),
            triangle_count: 2,
            index_buffer: TRIANGLES.as_ptr(),
        };
        let mut mesh = xr::sys::TriangleMeshFB::NULL;
        // SAFETY: the session is live, and the buffers hold the counts given
        // and outlive the call, which copies them (the mesh is immutable).
        let result =
            unsafe { (meshes.create_triangle_mesh)(session.as_raw(), &mesh_info, &mut mesh) };
        if result.into_raw() < 0 {
            return Err(result);
        }
        let info = xr::sys::GeometryInstanceCreateInfoFB {
            ty: xr::sys::GeometryInstanceCreateInfoFB::TYPE,
            next: std::ptr::null(),
            layer,
            mesh,
            base_space: space,
            pose: posef(window.pose),
            scale: scale(window.size),
        };
        let mut geometry = xr::sys::GeometryInstanceFB::NULL;
        // SAFETY: session, layer, mesh and space are live and `info` complete.
        let result = unsafe {
            (passthrough.create_geometry_instance)(session.as_raw(), &info, &mut geometry)
        };
        if result.into_raw() < 0 {
            // SAFETY: the mesh was just created and nothing uses it.
            unsafe { (meshes.destroy_triangle_mesh)(mesh) };
            return Err(result);
        }
        Ok(Self {
            geometry,
            mesh,
            destroy_geometry: passthrough.destroy_geometry_instance,
            destroy_mesh: meshes.destroy_triangle_mesh,
            placed: window,
        })
    }

    fn place(
        &mut self,
        instance: &xr::Instance,
        space: xr::sys::Space,
        time: xr::Time,
        window: PassthroughWindow,
    ) {
        if window == self.placed {
            return;
        }
        let Some(passthrough) = instance.exts().fb_passthrough.as_ref() else {
            return;
        };
        let transform = xr::sys::GeometryInstanceTransformFB {
            ty: xr::sys::GeometryInstanceTransformFB::TYPE,
            next: std::ptr::null(),
            base_space: space,
            time,
            pose: posef(window.pose),
            scale: scale(window.size),
        };
        // SAFETY: the instance handle is live (owned by `self`) and
        // `transform` is complete and outlives the call.
        let result =
            unsafe { (passthrough.geometry_instance_set_transform)(self.geometry, &transform) };
        if result.into_raw() >= 0 {
            self.placed = window;
        } else {
            log::warn!("passthrough window could not move: {result}");
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct AppliedStyle {
    opacity: f32,
    edge_color: [f32; 4],
    low_light_boost: bool,
}

struct Running {
    // Declared in the order they are destroyed: what is on the layer, the
    // layer, then its feature.
    surface: Option<Surface>,
    layer: xr::PassthroughLayerFB,
    _feature: xr::Passthrough,
    style: AppliedStyle,
}

impl Running {
    fn create(
        instance: &xr::Instance,
        session: &xr::Session<xr::Vulkan>,
        space: xr::sys::Space,
        window: Option<PassthroughWindow>,
    ) -> Result<Self, xr::sys::Result> {
        let flags = xr::PassthroughFlagsFB::IS_RUNNING_AT_CREATION;
        let feature = session.create_passthrough(flags)?;
        let layer = session.create_passthrough_layer(
            &feature,
            flags,
            if window.is_some() {
                xr::PassthroughLayerPurposeFB::PROJECTED
            } else {
                xr::PassthroughLayerPurposeFB::RECONSTRUCTION
            },
        )?;
        let surface = window
            .map(|window| Surface::create(instance, session, layer.as_raw(), space, window))
            .transpose()?;
        Ok(Self {
            surface,
            layer,
            _feature: feature,
            style: AppliedStyle {
                opacity: 1.0,
                edge_color: [0.0; 4],
                low_light_boost: false,
            },
        })
    }

    fn set_style(
        &mut self,
        instance: &xr::Instance,
        opacity: f32,
        edge_color: [f32; 4],
        low_light_boost: bool,
    ) {
        if (opacity - self.style.opacity).abs() < 1e-3
            && edge_color
                .iter()
                .zip(self.style.edge_color.iter())
                .all(|(a, b)| (a - b).abs() < 1e-3)
            && low_light_boost == self.style.low_light_boost
        {
            return;
        }
        let Some(functions) = instance.exts().fb_passthrough.as_ref() else {
            return;
        };
        let bcs = xr::sys::PassthroughBrightnessContrastSaturationFB {
            ty: xr::sys::PassthroughBrightnessContrastSaturationFB::TYPE,
            next: std::ptr::null(),
            brightness: 25.0,
            contrast: 1.55,
            saturation: 0.75,
        };
        let style = xr::sys::PassthroughStyleFB {
            ty: xr::sys::PassthroughStyleFB::TYPE,
            next: if low_light_boost {
                std::ptr::from_ref(&bcs).cast()
            } else {
                std::ptr::null()
            },
            texture_opacity_factor: opacity,
            edge_color: xr::sys::Color4f {
                r: edge_color[0],
                g: edge_color[1],
                b: edge_color[2],
                a: edge_color[3],
            },
        };
        // SAFETY: `self.layer` is live (owned by `self`), and `style` (plus
        // `bcs` when chained via `style.next`) are complete structures on the
        // stack that outlive the call.
        let result =
            unsafe { (functions.passthrough_layer_set_style)(self.layer.as_raw(), &style) };
        if result.into_raw() >= 0 {
            self.style = AppliedStyle {
                opacity,
                edge_color,
                low_light_boost,
            };
        } else {
            log::warn!("passthrough style was refused: {result}");
        }
    }
}

/// The passthrough of one session.
pub(super) struct PassthroughLayer {
    /// `XR_FB_passthrough` is enabled.
    enabled: bool,
    /// And `XR_FB_triangle_mesh`, for windows.
    meshes: bool,
    running: Option<Running>,
    /// Creating the whole view, or a window, failed: not retried until the
    /// requests stop.
    refused: bool,
    window_refused: bool,
    idle_frames: u32,
    /// The current frame asked for a picture.
    shown: bool,
}

impl PassthroughLayer {
    pub(super) fn new(enabled: bool, meshes: bool) -> Self {
        Self {
            enabled,
            meshes,
            running: None,
            refused: false,
            window_refused: false,
            idle_frames: 0,
            shown: false,
        }
    }

    /// The room can be shown.
    pub(super) fn available(&self) -> bool {
        self.enabled && !self.refused
    }

    /// A window of the room can be shown.
    pub(super) fn window_available(&self) -> bool {
        self.available() && self.meshes && !self.window_refused
    }

    /// Follows this frame's request: starts the cameras, sets the opacity,
    /// moves the window, or stops them once nothing has asked for a while.
    /// Window poses are in `space`.
    pub(super) fn update(
        &mut self,
        instance: &xr::Instance,
        session: &xr::Session<xr::Vulkan>,
        space: xr::sys::Space,
        time: xr::Time,
        request: Option<PassthroughRequest>,
    ) {
        self.shown = false;
        let usable = |request: &PassthroughRequest| {
            self.enabled
                && match request.window {
                    Some(window) => self.meshes && window.is_valid(),
                    None => true,
                }
        };
        let Some(request) = request.filter(usable) else {
            self.idle_frames = self.idle_frames.saturating_add(1);
            if self.idle_frames > IDLE_FRAMES {
                if self.running.take().is_some() {
                    log::info!("passthrough stopped");
                }
                self.refused = false;
                self.window_refused = false;
            }
            return;
        };
        self.idle_frames = 0;
        let windowed = request.window.is_some();
        // The purpose of a layer is fixed: changing it starts another.
        if self
            .running
            .as_ref()
            .is_some_and(|running| running.surface.is_some() != windowed)
        {
            self.running = None;
        }
        let refused = if windowed {
            self.window_refused
        } else {
            self.refused
        };
        if self.running.is_none() && !refused {
            match Running::create(instance, session, space, request.window) {
                Ok(running) => {
                    log::info!("passthrough started window={windowed}");
                    self.running = Some(running);
                }
                Err(error) => {
                    log::warn!("passthrough unavailable window={windowed}: {error}");
                    if windowed {
                        self.window_refused = true;
                    } else {
                        self.refused = true;
                    }
                }
            }
        }
        let opacity = request.opacity();
        let edge_color = request.edge_color();
        if let Some(running) = self.running.as_mut() {
            if let (Some(surface), Some(window)) = (running.surface.as_mut(), request.window) {
                surface.place(instance, space, time, window);
            }
            running.set_style(instance, opacity, edge_color, request.low_light_boost);
            self.shown = request.is_visible();
        }
    }

    /// The layer to compose this frame, blended over what is below it. View it
    /// with [`base`] to submit it.
    pub(super) fn composition(&self) -> Option<xr::sys::CompositionLayerPassthroughFB> {
        self.running.as_ref().filter(|_| self.shown).map(|running| {
            xr::sys::CompositionLayerPassthroughFB {
                ty: xr::sys::CompositionLayerPassthroughFB::TYPE,
                next: std::ptr::null(),
                flags: xr::CompositionLayerFlags::BLEND_TEXTURE_SOURCE_ALPHA,
                space: xr::sys::Space::NULL,
                layer_handle: running.layer.as_raw(),
            }
        })
    }
}

/// The layer as `xrEndFrame` takes it. `openxr` 0.21.1 has a builder for it but
/// does not export it.
pub(super) fn base(
    layer: &xr::sys::CompositionLayerPassthroughFB,
) -> &xr::CompositionLayerBase<'_, xr::Vulkan> {
    // SAFETY: `CompositionLayerBase` is a transparent wrapper of
    // `XrCompositionLayerBaseHeader` (type, next, flags, space), which is how
    // `XrCompositionLayerPassthroughFB` begins; the reference cannot outlive
    // the structure it points at.
    unsafe { &*std::ptr::from_ref(layer).cast::<xr::CompositionLayerBase<'_, xr::Vulkan>>() }
}

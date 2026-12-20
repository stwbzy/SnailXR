//! OpenGL ES 3 through EGL: on a window (Wayland or X11) or, for the pictures of `--selftest`,
//! on no window at all. Anything that fails here means "draw with the CPU", never an error the
//! user sees.

#![allow(unsafe_code)]

use std::num::NonZeroU32;
use std::rc::Rc;

use glutin::api::egl;
use glutin::config::{ConfigSurfaceTypes, ConfigTemplateBuilder, GlConfig};
use glutin::context::{
    ContextApi, ContextAttributesBuilder, NotCurrentGlContext, PossiblyCurrentContext,
    PossiblyCurrentGlContext, Version,
};
use glutin::display::{Display, DisplayApiPreference, GlDisplay};
use glutin::surface::{
    GlSurface, PbufferSurface, Surface, SurfaceAttributesBuilder, SwapInterval, WindowSurface,
};
use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use winit::window::Window;

/// Programs that draw OpenGL with the CPU: `soft` does it better.
const SOFTWARE: [&str; 3] = ["llvmpipe", "softpipe", "swrast"];

fn software(gl: &glow::Context) -> bool {
    use glow::HasContext;
    // SAFETY: the context behind `gl` is current on this thread.
    let name = unsafe { gl.get_parameter_string(glow::RENDERER) }.to_lowercase();
    SOFTWARE.iter().any(|s| name.contains(s))
}

fn size(width: u32, height: u32) -> (NonZeroU32, NonZeroU32) {
    (
        NonZeroU32::new(width).unwrap_or(NonZeroU32::MIN),
        NonZeroU32::new(height).unwrap_or(NonZeroU32::MIN),
    )
}

/// OpenGL on the window. Drops the surface only after making the context not current.
pub struct WindowGl {
    surface: Option<Surface<WindowSurface>>,
    context: Option<PossiblyCurrentContext>,
    _window: Rc<Window>,
}

impl Drop for WindowGl {
    fn drop(&mut self) {
        if let Some(context) = self.context.take() {
            let _ = context.make_not_current();
        }
        self.surface.take();
    }
}

impl WindowGl {
    /// A current context on `window`.
    pub fn new(window: &Rc<Window>) -> Result<(Self, glow::Context), String> {
        let text = |e: glutin::error::Error| e.to_string();
        let raw_display = window.display_handle().map_err(|e| e.to_string())?.as_raw();
        let raw_window = window.window_handle().map_err(|e| e.to_string())?.as_raw();
        // SAFETY: the display handle comes from a live window, which outlives the result.
        let display =
            unsafe { Display::new(raw_display, DisplayApiPreference::Egl) }.map_err(text)?;
        // Around the panel the window is see-through. In X11 the window was made with a visual
        // that has alpha, or nothing here is compatible with it.
        let template = ConfigTemplateBuilder::new()
            .with_alpha_size(8)
            .with_transparency(true)
            .compatible_with_native_window(raw_window)
            .build();
        // SAFETY: the template's window handle is valid (see above).
        let config = unsafe { display.find_configs(template) }
            .map_err(text)?
            .min_by_key(|c| (c.num_samples(), c.depth_size(), c.stencil_size()))
            .ok_or("no OpenGL configuration for this window")?;
        let attributes = ContextAttributesBuilder::new()
            .with_context_api(ContextApi::Gles(Some(Version::new(3, 0))))
            .build(Some(raw_window));
        // SAFETY: as above.
        let context = unsafe { display.create_context(&config, &attributes) }.map_err(text)?;
        let inner = window.inner_size();
        let (w, h) = size(inner.width, inner.height);
        let attributes = SurfaceAttributesBuilder::<WindowSurface>::new().build(raw_window, w, h);
        // SAFETY: as above.
        let surface =
            unsafe { display.create_window_surface(&config, &attributes) }.map_err(text)?;
        let context = context.make_current(&surface).map_err(text)?;
        // Frames are paced by the compositor's redraw requests. Waiting in the swap would hang
        // the window's thread while it is on a hidden workspace.
        let _ = surface.set_swap_interval(&context, SwapInterval::DontWait);
        // SAFETY: the context is current, so its functions can be loaded.
        let gl = unsafe {
            glow::Context::from_loader_function_cstr(|name| display.get_proc_address(name))
        };
        if software(&gl) {
            let _ = context.make_not_current();
            return Err("OpenGL runs on the CPU here".into());
        }
        Ok((
            Self {
                surface: Some(surface),
                context: Some(context),
                _window: window.clone(),
            },
            gl,
        ))
    }

    /// The window changed size.
    pub fn resize(&self, width: u32, height: u32) {
        if let (Some(surface), Some(context)) = (&self.surface, &self.context) {
            let (w, h) = size(width, height);
            surface.resize(context, w, h);
        }
    }

    /// Shows what was drawn.
    pub fn present(&self) -> Result<(), String> {
        let (Some(surface), Some(context)) = (&self.surface, &self.context) else {
            return Err("window context closed".into());
        };
        surface.swap_buffers(context).map_err(|e| e.to_string())
    }
}

/// OpenGL without a window, on the first graphics card that works.
pub struct Headless {
    surface: Option<egl::surface::Surface<PbufferSurface>>,
    context: Option<egl::context::PossiblyCurrentContext>,
}

impl Drop for Headless {
    fn drop(&mut self) {
        if let Some(context) = self.context.take() {
            let _ = context.make_not_current();
        }
        self.surface.take();
    }
}

impl Headless {
    /// A current context that draws into a `width × height` buffer.
    pub fn new(width: u32, height: u32) -> Result<(Self, glow::Context), String> {
        let devices =
            egl::device::Device::query_devices().map_err(|e| format!("no EGL devices: {e}"))?;
        let mut last = "no EGL device".to_owned();
        for device in devices {
            match Self::on(&device, width, height) {
                Ok(done) => return Ok(done),
                Err(error) => last = error,
            }
        }
        Err(last)
    }

    fn on(
        device: &egl::device::Device,
        width: u32,
        height: u32,
    ) -> Result<(Self, glow::Context), String> {
        let text = |e: glutin::error::Error| e.to_string();
        // SAFETY: no native display is passed, so there is no handle to outlive.
        let display = unsafe { egl::display::Display::with_device(device, None) }.map_err(text)?;
        let template = ConfigTemplateBuilder::new()
            .with_alpha_size(8)
            .with_surface_type(ConfigSurfaceTypes::PBUFFER)
            .build();
        // SAFETY: the template names no window.
        let config = unsafe { display.find_configs(template) }
            .map_err(text)?
            .min_by_key(|c| (c.num_samples(), c.depth_size()))
            .ok_or("no OpenGL configuration")?;
        let attributes = ContextAttributesBuilder::new()
            .with_context_api(ContextApi::Gles(Some(Version::new(3, 0))))
            .build(None);
        // SAFETY: no window handle is involved.
        let context = unsafe { display.create_context(&config, &attributes) }.map_err(text)?;
        let (w, h) = size(width, height);
        let attributes = SurfaceAttributesBuilder::<PbufferSurface>::new().build(w, h);
        // SAFETY: as above.
        let surface =
            unsafe { display.create_pbuffer_surface(&config, &attributes) }.map_err(text)?;
        let context = context.make_current(&surface).map_err(text)?;

        // SAFETY: the context is current, so its functions can be loaded.
        let gl = unsafe {
            glow::Context::from_loader_function_cstr(|name| display.get_proc_address(name))
        };
        if software(&gl) {
            let _ = context.make_not_current();
            return Err("OpenGL runs on the CPU here".into());
        }
        Ok((
            Self {
                surface: Some(surface),
                context: Some(context),
            },
            gl,
        ))
    }
}

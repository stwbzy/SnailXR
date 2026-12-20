//! Two things winit has no words for: where a window goes, which in Wayland only Plasma lets one
//! say (with the protocol of its own panels), and which part of it takes the clicks. Without them
//! the desktop places the window and the empty border is a little in the way: nothing breaks.

#![allow(unsafe_code)]

use std::rc::Rc;

use wayland_backend::client::{Backend, ObjectId};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_compositor, wl_region, wl_registry, wl_surface};
use wayland_client::{delegate_noop, Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols_plasma::plasma_shell::client::{
    org_kde_plasma_shell, org_kde_plasma_surface,
};
use winit::raw_window_handle::{
    HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle,
};
use winit::window::Window;

use org_kde_plasma_surface::Role;

struct Quiet;

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Quiet {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
delegate_noop!(Quiet: ignore wl_compositor::WlCompositor);
delegate_noop!(Quiet: ignore wl_region::WlRegion);
delegate_noop!(Quiet: ignore org_kde_plasma_shell::OrgKdePlasmaShell);
delegate_noop!(Quiet: ignore org_kde_plasma_surface::OrgKdePlasmaSurface);

/// What is asked of the compositor about the panel's window.
pub struct Native {
    conn: Connection,
    queue: QueueHandle<Quiet>,
    compositor: wl_compositor::WlCompositor,
    surface: wl_surface::WlSurface,
    plasma: Option<org_kde_plasma_surface::OrgKdePlasmaSurface>,
    /// The part that takes clicks, as it was last said.
    touched: Option<[i32; 4]>,
    /// The connection and the surface are the window's: it outlives them.
    _window: Rc<Window>,
}

impl Drop for Native {
    fn drop(&mut self) {
        // Before the surface it is about.
        if let Some(plasma) = &self.plasma {
            plasma.destroy();
        }
        let _ = self.conn.flush();
    }
}

impl Native {
    /// Takes hold of `window`. `None` if this is not Wayland.
    pub fn new(window: &Rc<Window>) -> Option<Self> {
        let RawDisplayHandle::Wayland(display) = window.display_handle().ok()?.as_raw() else {
            return None;
        };
        let RawWindowHandle::Wayland(handle) = window.window_handle().ok()?.as_raw() else {
            return None;
        };
        // SAFETY: winit's live connection, which the window kept in `Self` holds open.
        let backend = unsafe { Backend::from_foreign_display(display.display.as_ptr().cast()) };
        let conn = Connection::from_backend(backend);
        let (globals, queue) = registry_queue_init::<Quiet>(&conn).ok()?;
        let queue = queue.handle();
        // SAFETY: a live `wl_surface` of the same connection, as the window is in `Self`.
        let id = unsafe {
            ObjectId::from_ptr(
                wl_surface::WlSurface::interface(),
                handle.surface.as_ptr().cast(),
            )
        };
        let surface = wl_surface::WlSurface::from_id(&conn, id.ok()?).ok()?;
        let compositor = globals.bind(&queue, 1..=4, ()).ok()?;
        let shell: Option<org_kde_plasma_shell::OrgKdePlasmaShell> =
            globals.bind(&queue, 2..=8, ()).ok();
        let plasma = shell.map(|shell| shell.get_surface(&surface, &queue, ()));
        Some(Self {
            conn,
            queue,
            compositor,
            surface,
            plasma,
            touched: None,
            _window: window.clone(),
        })
    }

    /// Puts the window at `(x, y)` of the desktop, like the pop-ups of the bar: out of the list of
    /// windows. Only Plasma does it. To be said before the first frame.
    pub fn place(&self, x: i32, y: i32) {
        let Some(plasma) = &self.plasma else {
            return;
        };
        if plasma.version() >= 8 {
            plasma.set_role(Role::Appletpopup as u32);
        }
        plasma.set_position(x, y);
        plasma.set_skip_taskbar(1);
        if plasma.version() >= 5 {
            plasma.set_skip_switcher(1);
        }
        let _ = self.conn.flush();
    }

    /// Only `area` (x, y, width, height from the window's corner) takes clicks. It counts from the
    /// next frame shown.
    pub fn touchable(&mut self, area: [i32; 4]) {
        if self.touched == Some(area) {
            return;
        }
        self.touched = Some(area);
        let region = self.compositor.create_region(&self.queue, ());
        let [x, y, w, h] = area;
        region.add(x, y, w, h);
        self.surface.set_input_region(Some(&region));
        region.destroy();
    }
}

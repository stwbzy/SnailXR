//! SnailXR Server on the desktop (ADR-0014): an icon in the tray and the panel that comes out of
//! it. Where there is no tray, the same panel in a window of its own.
//!
//! One binary, several modes:
//!
//! * no arguments: the icon and the panel. It starts (or finds) the background daemon.
//! * `--daemon [flags]`: the daemon itself, the same as `snailxr-hub-cli daemon`. The panel
//!   starts it this way so that quitting can leave the server running.
//! * `--selftest [--dir DIR] [--gpu]`: renders every page headless (no display needed), checks
//!   that something was drawn and, with `--dir`, writes one PPM per page for a human to look at.
//!   `--gpu` draws them with OpenGL, as the window does, instead of the CPU.
//!
//! A frame goes `Model` + `Input` → [`stage::Stage`] (pages, controls) → `scene::Scene`
//! → `gpu` or `soft`.

mod desktop;
mod gl_context;
mod glyphs;
mod gpu;
mod hyprland;
mod instance;
mod kit;
mod lang;
mod look;
mod model;
mod pages;
mod place;
mod samples;
mod says;
mod scene;
mod selftest;
mod soft;
mod spring;
mod stage;
#[cfg(test)]
mod stage_tests;
mod tray;
mod wayland;
mod worker;

use std::num::NonZeroU32;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use snail_hub_core::cli;
use snail_hub_core::paths::Paths;
use snail_hub_core::signal;
use snail_hub_core::store::HubConfig;
use snail_ui::{Canvas, Language};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key as WinKey, ModifiersState, NamedKey};
use winit::window::{ActivationToken, CursorIcon, Window, WindowId};

use desktop::Desktop;
use gl_context::WindowGl;
use glyphs::Glyphs;
use kit::{Input, Key};
use look::Theme;
use model::{ClosePlan, Copied, Model, Notice, Page, Setup};
use pages::Action;
use place::Monitor;
use says::{t, Main, Pose};
use scene::Scene;
use stage::{Anchor, Stage, View, MOST, SIDE, WIDTH};
use tray::{Dot, Press, Tray};
use wayland::Native;
use worker::{Command, Update, Wake};

/// The Wayland app id / X11 class: what the desktop matches to the `.desktop` file and icon.
const APP_ID: &str = "io.github.stwbzy.snailxr.server";
/// How often the clock-driven parts of the panel (pairing countdown, messages) repaint.
const TICK: Duration = Duration::from_secs(1);
/// Pressing the icon takes the focus from the panel, which closes it; the press that comes right
/// after is the one that wanted it closed.
const SAME_PRESS: Duration = Duration::from_millis(350);

enum UserEvent {
    /// The worker has something to read.
    Updates,
    /// The user did something with the icon in the tray.
    Press(Press),
    /// The app was opened again; this is its token to come to the front.
    Opened(String),
    /// The desktop is now dark, or light.
    Dark(bool),
}

struct Waker(EventLoopProxy<UserEvent>);

impl Wake for Waker {
    fn wake(&self) {
        // The only failure is that the window is already gone.
        let _ = self.0.send_event(UserEvent::Updates);
    }
}

/// The clipboard, for the desktops where the app cannot reach it itself.
fn copy_via_command(text: &str) -> bool {
    let run = |program: &str, args: &[&str]| {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let Ok(mut child) = Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            return false;
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
        }
        child.wait().is_ok_and(|status| status.success())
    };
    if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty()) && run("wl-copy", &[]) {
        return true;
    }
    if std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
        && (run("xclip", &["-selection", "clipboard"]) || run("xsel", &["--clipboard", "--input"]))
    {
        return true;
    }
    false
}

/// The language of the window for the settings in `config` and the language of the desktop, if the
/// window speaks it; and whether it goes on following the desktop.
fn first_language(config: &HubConfig, desktop: Option<Language>) -> (Language, bool) {
    if let Some(choice) = config.ui_language.as_deref() {
        // One of a newer version counts as none.
        if let Some(chosen) = Language::from_code(choice) {
            return (chosen, false);
        }
        return (desktop.unwrap_or_default(), true);
    }
    // Older versions had two languages and wrote one even if nobody chose it. English is what they
    // fell back to on a desktop in any other.
    let saved = config.language.as_deref().and_then(Language::from_code);
    match (saved, desktop) {
        (Some(Language::Spanish), desktop) if desktop != Some(Language::Spanish) => {
            (Language::Spanish, false)
        }
        (Some(Language::English), Some(Language::Spanish)) => (Language::English, false),
        (_, desktop) => (desktop.unwrap_or_default(), true),
    }
}

/// Says why there is no window, also to somebody who opened the app with a click.
fn no_window(error: &str) {
    eprintln!("snailxr-hub: {error}");
    let text = match error.split_once("Library lib") {
        // winit panics when one of the libraries it looks for is not there.
        Some((_, rest)) => {
            let name = rest.split(".so").next().unwrap_or_default();
            format!("lib{name} is missing. Install it with your package manager (Debian and Ubuntu: lib{name}0)")
        }
        None => error.to_owned(),
    };
    let _ = std::process::Command::new("notify-send")
        .args(["--app-name=SnailXR Server", "SnailXR Server cannot open"])
        .arg(text)
        .status();
}

type Surface = softbuffer::Surface<Rc<Window>, Rc<Window>>;

/// What puts a [`Scene`] on the window.
enum Screen {
    /// OpenGL.
    Gpu {
        painter: Box<gpu::Painter>,
        window: WindowGl,
        size: (u32, u32),
    },
    /// The CPU.
    Soft { surface: Surface, canvas: Canvas },
}

impl Screen {
    fn new(window: &Rc<Window>) -> Result<Self, String> {
        // `SNAILXR_HUB_RENDERER=cpu`: the way out when a driver draws garbage.
        let cpu = std::env::var("SNAILXR_HUB_RENDERER").is_ok_and(|v| v == "cpu");
        let gpu = if cpu {
            Err("asked for with SNAILXR_HUB_RENDERER=cpu".to_owned())
        } else {
            WindowGl::new(window).and_then(|(window, gl)| Ok((window, gpu::Painter::new(gl)?)))
        };
        match gpu {
            Ok((window, painter)) => Ok(Self::Gpu {
                painter: Box::new(painter),
                window,
                size: (0, 0),
            }),
            Err(error) => {
                eprintln!("snailxr-hub: drawing with the CPU ({error})");
                let surface = softbuffer::Context::new(window.clone())
                    .and_then(|context| softbuffer::Surface::new(&context, window.clone()))
                    .map_err(|e| e.to_string())?;
                Ok(Self::Soft {
                    surface,
                    canvas: Canvas::new(1, 1),
                })
            }
        }
    }

    /// The GPU has not finished the last frame: drawing another would only add to the queue.
    fn busy(&mut self) -> bool {
        match self {
            Self::Gpu { painter, .. } => painter.busy(),
            Self::Soft { .. } => false,
        }
    }

    fn show(&mut self, scene: &Scene, glyphs: &mut Glyphs, w: u32, h: u32) -> Result<(), String> {
        match self {
            Self::Gpu {
                painter,
                window,
                size,
            } => {
                if *size != (w, h) {
                    window.resize(w, h);
                    *size = (w, h);
                }
                painter.draw(scene, glyphs, w, h);
                window.present()
            }
            Self::Soft { surface, canvas } => {
                if (canvas.width(), canvas.height()) != (w, h) {
                    *canvas = Canvas::new(w, h);
                }
                soft::draw(scene, glyphs, canvas);
                let (Some(width), Some(height)) = (NonZeroU32::new(w), NonZeroU32::new(h)) else {
                    return Ok(());
                };
                surface.resize(width, height).map_err(|e| e.to_string())?;
                let mut buffer = surface.buffer_mut().map_err(|e| e.to_string())?;
                for (out, px) in buffer.iter_mut().zip(canvas.pixels()) {
                    // The top byte is alpha: without it the compositor sees through the window.
                    let [r, g, b, _] = px.map(u32::from);
                    *out = 0xFF00_0000 | (r << 16) | (g << 8) | b;
                }
                buffer.present().map_err(|e| e.to_string())
            }
        }
    }
}

struct App {
    paths: Paths,
    config: HubConfig,
    model: Model,
    stage: Stage,
    commands: Sender<Command>,
    updates: Receiver<Update>,
    worker: Option<std::thread::JoinHandle<()>>,
    desktop: Desktop,
    tray: Option<Tray>,
    // Dropped in this order: what draws before the window it draws on.
    screen: Option<Screen>,
    native: Option<Native>,
    window: Option<Rc<Window>>,
    /// The window cannot be see-through: only the CPU draws here.
    plain: bool,
    clipboard: Option<arboard::Clipboard>,
    input: Input,
    modifiers: ModifiersState,
    /// What is on screen, to skip frames that would look the same.
    shown: Option<Scene>,
    /// When the last frame was built.
    last: Instant,
    /// When the next one is due, if something moves.
    next: Option<Instant>,
    /// The panel has had the focus since it opened.
    focused: bool,
    /// When losing it closed the panel.
    left: Option<Instant>,
    covered: bool,
    hand: bool,
    /// The code the panel came out for, so that it does it once.
    code: Option<String>,
    /// The app was asked to end and is waiting for the daemon to do it first.
    closing: bool,
}

impl App {
    fn redraw_soon(&self) {
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn notice(&mut self, ok: bool, text: impl Into<String>) {
        self.model.notice = Some(Notice {
            ok,
            text: text.into(),
            at: Instant::now(),
        });
    }

    fn send(&self, command: Command) {
        // The worker only ends when told to or when the window drops its sender.
        let _ = self.commands.send(command);
    }

    fn copy(&mut self, text: String, what: Copied) {
        if self.clipboard.is_none() {
            self.clipboard = arboard::Clipboard::new().ok();
        }
        let result = match self.clipboard.as_mut() {
            Some(clipboard) => clipboard.set_text(&text).map_err(|e| e.to_string()),
            None => Err("no clipboard available".to_owned()),
        };
        let result = result.or_else(|error| {
            if copy_via_command(&text) {
                Ok(())
            } else {
                Err(error)
            }
        });
        match result {
            Ok(()) => self.model.copied = Some((what, Instant::now())),
            Err(error) => self.notice(false, error),
        }
    }

    fn save_settings(&mut self) {
        let language = self.model.language;
        self.config.ui_language = Some(if self.model.language_auto {
            "auto".to_owned()
        } else {
            language.code().to_owned()
        });
        // For the versions that only have these two.
        let older = if language == Language::Spanish {
            language
        } else {
            Language::English
        };
        self.config.language = Some(older.code().to_owned());
        self.config.appearance = Some(self.model.theme.key().to_owned());
        self.config.background_on_close = self.model.background_on_close;
        self.config.wizard_done = self.model.permits_done;
        if let Err(error) = self.config.save(&self.paths.hub_conf()) {
            self.notice(false, format!("settings: {error}"));
        }
    }

    fn run(&mut self, actions: Vec<Action>) {
        for action in actions {
            match action {
                Action::Start => self.send(Command::Start),
                Action::Stop => self.send(Command::Stop),
                Action::Forget(id) => self.send(Command::Forget(id)),
                Action::ForgetAll => self.send(Command::ResetPairings),
                Action::RefreshPaired => self.send(Command::RefreshPaired),
                Action::Install => {
                    // The worker says the same in a moment; a second click must not fit between.
                    self.model.setup = model::Setup::Installing;
                    self.send(Command::Install);
                }
                Action::Register => self.send(Command::Register),
                Action::SkipPermits => {
                    self.model.permits_done = true;
                    self.save_settings();
                }
                Action::Recheck => self.send(Command::Recheck),
                Action::Autostart(on) => {
                    self.send(Command::Autostart(on));
                }
                Action::AutostartFix => self.send(Command::AutostartFix),
                Action::ObsPlugin(on) => {
                    // Until the worker answers, a second click must not send it twice.
                    self.model.obs_busy = true;
                    self.send(Command::ObsPlugin(on));
                }
                Action::SetupRobloxVr => {
                    self.model.roblox_busy = true;
                    self.send(Command::SetupRobloxVr);
                }
                Action::LaunchRobloxVr => {
                    self.model.roblox_busy = true;
                    self.send(Command::LaunchRobloxVr);
                }
                Action::UninstallRobloxVr => {
                    self.model.roblox_busy = true;
                    self.send(Command::UninstallRobloxVr);
                }
                Action::ConnectUsb => {
                    self.model.usb_busy = true;
                    self.send(Command::ConnectUsb);
                }
                Action::CopyAutostart(line) => self.copy(line, Copied::Autostart),
                Action::PrepareScript => self.send(Command::PrepareScript),
                Action::Set(name, value) => self.send(Command::Set(name, value)),
                Action::CopyCommand => {
                    if let Some(Ok(script)) = &self.model.script {
                        let text = script.one_liner.clone();
                        self.copy(text, Copied::Command);
                    }
                }
                Action::CopyReport => {
                    let text = self.model.report_text();
                    self.copy(text, Copied::Report);
                }
                Action::CopyLog => {
                    let text = self.model.log_text();
                    self.copy(text, Copied::Log);
                }
                Action::SaveSettings => self.save_settings(),
                Action::QuitAndStop => {
                    self.closing = true;
                    self.send(Command::QuitDaemon);
                }
            }
        }
    }

    /// The user is done with the panel: it goes back into its icon. Without one, the app ends.
    fn put_away(&mut self, event_loop: &ActiveEventLoop) {
        if self.tray.is_some() && !self.model.leaving {
            self.stage.hide();
            self.redraw_soon();
        } else {
            self.close_requested(event_loop);
        }
    }

    /// What ending the app does: leave the server running, or stop everything first.
    fn close_requested(&mut self, event_loop: &ActiveEventLoop) {
        if self.closing {
            event_loop.exit();
            return;
        }
        match self.model.close_plan() {
            ClosePlan::LeaveRunning => {
                self.send(Command::Detach);
                event_loop.exit();
            }
            ClosePlan::EndDaemon => {
                // Stay open, saying so, until the daemon (and with it the server and the
                // capture helper) is really gone: closing must not leave orphans.
                self.closing = true;
                self.model.leaving = true;
                self.model.page = Page::Home;
                self.send(Command::QuitDaemon);
                self.redraw_soon();
            }
        }
    }

    fn drain(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        let mut changed = false;
        while let Ok(update) = self.updates.try_recv() {
            if let worker::Update::Autostart(ref status) = update {
                if self.config.autostart != status.enabled {
                    self.config.autostart = status.enabled;
                    self.save_settings();
                }
            }
            changed |= self.model.apply(update, now);
        }
        if self.model.gone {
            event_loop.exit();
            return;
        }
        if self.model.permits_done != self.config.wizard_done {
            self.save_settings();
        }
        if !changed {
            return;
        }
        self.tell_tray();
        // A headset asks for its code: here it is, without looking for it.
        let code = match says::face(&self.model, now).pose {
            Pose::Code(code) => Some(code),
            _ => None,
        };
        if code != self.code {
            self.code = code;
            if self.code.is_some() && self.tray.is_some() {
                self.model.page = Page::Home;
                self.model.reading_script = false;
                self.open(event_loop, None, None);
            }
        }
        self.redraw_soon();
    }

    /// The icon says what the panel would.
    fn tell_tray(&mut self) {
        let look = tray_look(&self.model);
        if let Some(tray) = &mut self.tray {
            tray.set(look);
        }
    }

    fn pressed(&mut self, event_loop: &ActiveEventLoop, press: Press) {
        match press {
            Press::Toggle(x, y, token) => {
                let same = self.left.take().is_some_and(|at| at.elapsed() < SAME_PRESS);
                if self.window.is_some() && self.stage.is_open() {
                    self.put_away(event_loop);
                } else if !same {
                    let icon = (x as f32, y as f32);
                    place::remember(&self.paths.state.join("icon-spot"), icon);
                    self.open(event_loop, Some(icon), token);
                }
            }
            Press::Open(token) => self.open(event_loop, None, token),
            Press::Power => match says::face(&self.model, Instant::now()).main {
                Main::Start => self.send(Command::Start),
                Main::Stop => self.send(Command::Stop),
                _ => {}
            },
            Press::Quit => self.close_requested(event_loop),
        }
    }

    /// What the user has to finish before anything else keeps the panel out even if they go to
    /// another window, where the terminal or the headset's instructions are.
    fn stays(&self) -> bool {
        self.model.leaving
            || self.model.reading_script
            || self.model.setup != Setup::Done
            || self.model.permits().is_some()
            || self.code.is_some()
    }

    fn monitors(&self, event_loop: &ActiveEventLoop) -> Vec<Monitor> {
        event_loop
            .available_monitors()
            .filter(|monitor| monitor.size().width > 0 && monitor.size().height > 0)
            .map(|monitor| {
                let scale = monitor.scale_factor();
                let at = monitor.position().to_logical::<f32>(scale);
                let size = monitor.size();
                let free = monitor.name().and_then(|n| {
                    self.desktop.free_area(&n).or_else(|| {
                        let whole = (
                            size.width as f32 / scale as f32,
                            size.height as f32 / scale as f32,
                        );
                        hyprland::free_area(&n, (at.x, at.y), whole)
                    })
                });
                Monitor::new(
                    (at.x, at.y),
                    (size.width as f32, size.height as f32),
                    scale as f32,
                    free.map(|area| area.map(|v| v as f32)),
                )
            })
            .collect()
    }

    /// Takes the panel out, beside `icon` if that is where it was asked from.
    fn open(
        &mut self,
        event_loop: &ActiveEventLoop,
        icon: Option<(f32, f32)>,
        token: Option<String>,
    ) {
        self.left = None;
        if let Some(window) = &self.window {
            // It is here, or on its way in: back from wherever it is.
            self.stage.show();
            window.focus_window();
            window.request_redraw();
            return;
        }
        let monitors = self.monitors(event_loop);
        // Opened from a launcher nobody says where the icon is: where it was last pressed is the
        // best guess, as long as a bar is still there.
        let icon = icon.or_else(|| place::recall(&self.paths.state.join("icon-spot")));
        let icon = icon.filter(|&icon| place::on_bar(&monitors, icon));
        let monitor = match icon {
            Some(icon) => monitors.iter().find(|m| place::holds(m.whole, icon)),
            None => monitors.iter().find(|m| m.has_bar()).or(monitors.first()),
        };
        // Twice at most: whether it can be see-through is only known with a window in hand.
        for _ in 0..2 {
            match self.create(event_loop, monitor, icon, token.clone()) {
                Ok(true) => break,
                Ok(false) => self.plain = true,
                Err(error) => {
                    no_window(&error);
                    if self.tray.is_none() {
                        self.send(Command::Detach);
                        event_loop.exit();
                    }
                    return;
                }
            }
        }
        if self.model.setup == Setup::Done {
            self.send(Command::RefreshPaired);
        }
    }

    /// Makes the window of the panel. `Ok(false)`: it has to be another kind of window.
    fn create(
        &mut self,
        event_loop: &ActiveEventLoop,
        monitor: Option<&Monitor>,
        icon: Option<(f32, f32)>,
        token: Option<String>,
    ) -> Result<bool, String> {
        let spot = monitor
            .filter(|_| self.tray.is_some() || hyprland::active())
            .map(|monitor| place::spot(monitor, icon, self.plain));
        let size = spot.map_or_else(
            || {
                let most = monitor.map_or(MOST, |m| m.free[3] - 20.0);
                View::wanted(self.plain, most)
            },
            |spot| spot.size,
        );
        let mut attributes = Window::default_attributes()
            .with_title(name())
            .with_inner_size(LogicalSize::new(size.0, size.1))
            .with_decorations(false)
            .with_transparent(!self.plain)
            .with_resizable(false);
        {
            use winit::platform::startup_notify::WindowAttributesExtStartupNotify;
            use winit::platform::wayland::WindowAttributesExtWayland;
            use winit::platform::x11::{WindowAttributesExtX11, WindowType};
            attributes = WindowAttributesExtWayland::with_name(attributes, APP_ID, "snailxr-hub");
            attributes = WindowAttributesExtX11::with_name(attributes, APP_ID, "snailxr-hub");
            if let Some(token) = token.filter(|token| !token.is_empty()) {
                attributes = attributes.with_activation_token(ActivationToken::from_raw(token));
            }
            if let Some(spot) = &spot {
                attributes = attributes
                    .with_position(LogicalPosition::new(spot.at.0, spot.at.1))
                    .with_x11_window_type(vec![WindowType::Utility]);
            }
        }
        let window = event_loop
            .create_window(attributes)
            .map_err(|error| format!("cannot open a window: {error}"))?;
        let window = Rc::new(window);
        let native = Native::new(&window);
        if let (Some(native), Some(spot)) = (&native, &spot) {
            native.place(spot.at.0 as i32, spot.at.1 as i32);
        }
        if let (true, Some(spot)) = (hyprland::active(), &spot) {
            hyprland::place(spot.at.0 as i32, spot.at.1 as i32);
        }
        let screen = Screen::new(&window)
            .map_err(|error| format!("cannot draw into the window: {error}"))?;
        let soft = matches!(screen, Screen::Soft { .. });
        if soft && !self.plain {
            drop((screen, native));
            return Ok(false);
        }
        // The CPU draws a few frames per second: short moves, no slides.
        self.stage.calm |= soft;
        self.stage.forget();
        self.stage.anchor = spot.map_or(
            Anchor {
                x: if self.plain { 0.0 } else { SIDE } + WIDTH * 0.5,
                under: false,
            },
            |spot| spot.anchor,
        );
        self.stage.show();
        self.input = Input::default();
        self.focused = false;
        self.covered = false;
        self.hand = false;
        self.shown = None;
        self.last = Instant::now();
        window.request_redraw();
        self.screen = Some(screen);
        self.native = native;
        self.window = Some(window);
        Ok(true)
    }

    /// The panel is back in its icon: nothing of it is left on screen.
    fn gone(&mut self) {
        self.screen = None;
        self.native = None;
        self.window = None;
        self.shown = None;
        self.next = None;
        self.model.page = Page::Home;
        self.model.reading_script = false;
        self.model.forget = None;
    }

    fn view(&self) -> View {
        let (size, factor) = self.window.as_ref().map_or_else(
            || (winit::dpi::PhysicalSize::new(1, 1), 1.0),
            |w| (w.inner_size(), w.scale_factor()),
        );
        View {
            width: size.width,
            height: size.height,
            factor: factor as f32,
            plain: self.plain,
        }
    }

    /// Time between frames while something moves: the monitor's.
    fn beat(&self) -> Duration {
        let hz = self
            .window
            .as_ref()
            .and_then(|w| w.current_monitor())
            .and_then(|m| m.refresh_rate_millihertz())
            .map_or(60.0, |mhz| f64::from(mhz) / 1000.0)
            .clamp(30.0, 144.0);
        Duration::from_secs_f64(1.0 / hz)
    }

    fn redraw(&mut self, event_loop: &ActiveEventLoop) {
        let Some(window) = self.window.clone() else {
            return;
        };
        let view = self.view();
        if view.width == 0 || view.height == 0 {
            self.next = None;
            return;
        }
        let now = Instant::now();
        let beat = self.beat();
        if self.screen.as_mut().is_some_and(Screen::busy) {
            self.next = Some(now + beat);
            return;
        }
        let dt = now.duration_since(self.last).as_secs_f32();
        self.last = now;
        let out = self
            .stage
            .frame(&mut self.model, &self.input, view, dt, now);
        // The edges were seen; what is held stays.
        self.input.pressed = false;
        self.input.released = false;
        self.input.scroll = 0.0;
        self.input.wheel = 0.0;
        self.input.keys.clear();
        if out.hand != self.hand {
            self.hand = out.hand;
            window.set_cursor(if out.hand {
                CursorIcon::Pointer
            } else {
                CursorIcon::Default
            });
        }
        if out.gone {
            self.gone();
            return;
        }
        if let Some(native) = &mut self.native {
            // The shadow lets the clicks through.
            let k = view.scale() / view.factor;
            let [x, y, w, h] = [
                out.scene.panel.x,
                out.scene.panel.y,
                out.scene.panel.w,
                out.scene.panel.h,
            ]
            .map(|v| (v * k).round() as i32);
            native.touchable([x, y, w, h]);
        }
        let same = self.shown.as_ref() == Some(&out.scene);
        if !same && !self.covered {
            window.pre_present_notify();
            let result = match &mut self.screen {
                Some(screen) => {
                    let glyphs = &mut self.stage.glyphs;
                    screen.show(&out.scene, glyphs, view.width, view.height)
                }
                None => Ok(()),
            };
            match result {
                Ok(()) => self.shown = Some(out.scene),
                Err(error) => eprintln!("snailxr-hub: {error}"),
            }
        }
        self.next = (out.moving && !self.covered).then_some(now + beat);
        if !out.actions.is_empty() {
            self.run(out.actions);
            self.tell_tray();
            // What an action changed (a notice, a setting) shows on the next frame.
            self.next = Some(now);
        }
        if out.hide {
            self.put_away(event_loop);
        } else if out.grabbed && self.tray.is_none() {
            // A window without a title bar is moved by anywhere that is not a control.
            let _ = window.drag_window();
            self.input.held = false;
        }
    }

    fn key(&mut self, key: &WinKey) -> bool {
        let shift = self.modifiers.shift_key();
        let key = match key {
            WinKey::Named(NamedKey::Tab) if shift => Key::BackTab,
            WinKey::Named(NamedKey::Tab) => Key::Tab,
            WinKey::Named(NamedKey::Enter) => Key::Enter,
            WinKey::Named(NamedKey::Space) => Key::Space,
            WinKey::Named(NamedKey::Escape) => Key::Escape,
            WinKey::Named(NamedKey::ArrowLeft) => Key::Left,
            WinKey::Named(NamedKey::ArrowRight) => Key::Right,
            WinKey::Named(NamedKey::ArrowUp) => Key::Up,
            WinKey::Named(NamedKey::ArrowDown) => Key::Down,
            WinKey::Named(NamedKey::PageUp) => Key::PageUp,
            WinKey::Named(NamedKey::PageDown) => Key::PageDown,
            WinKey::Named(NamedKey::Home) => Key::Home,
            WinKey::Named(NamedKey::End) => Key::End,
            _ => return false,
        };
        self.input.keys.push(key);
        true
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_none() {
            let token = ["XDG_ACTIVATION_TOKEN", "DESKTOP_STARTUP_ID"]
                .into_iter()
                .find_map(|name| std::env::var(name).ok());
            self.open(event_loop, None, token);
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Updates => self.drain(event_loop),
            UserEvent::Press(press) => self.pressed(event_loop, press),
            UserEvent::Opened(token) => self.open(event_loop, None, Some(token)),
            UserEvent::Dark(dark) => {
                self.model.desktop_dark = dark;
                self.tell_tray();
                self.redraw_soon();
            }
        }
    }

    fn new_events(&mut self, _event_loop: &ActiveEventLoop, cause: StartCause) {
        if matches!(cause, StartCause::ResumeTimeReached { .. }) {
            self.next = None;
            self.redraw_soon();
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        let seen = self.window.is_some() && !self.covered;
        let tick = (seen && self.model.needs_ticks(now)).then(|| now + TICK);
        let next = match (self.next, tick) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        event_loop.set_control_flow(next.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        // Of a window that has just gone.
        if self.window.as_ref().is_none_or(|window| window.id() != id) {
            return;
        }
        match event {
            WindowEvent::CloseRequested => self.put_away(event_loop),
            WindowEvent::CursorMoved { position, .. } => {
                self.input.pointer = Some(self.view().to_design(position.x, position.y));
            }
            WindowEvent::CursorLeft { .. } => self.input.pointer = None,
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => {
                let down = state == ElementState::Pressed;
                self.input.held = down;
                self.input.pressed |= down;
                self.input.released |= !down;
            }
            WindowEvent::MouseWheel { delta, .. } => match delta {
                MouseScrollDelta::LineDelta(_, y) => self.input.wheel -= y * 64.0,
                MouseScrollDelta::PixelDelta(p) => {
                    self.input.scroll -= (p.y / f64::from(self.view().scale())) as f32;
                }
            },
            WindowEvent::ModifiersChanged(modifiers) => {
                self.modifiers = modifiers.state();
                return;
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if event.state != ElementState::Pressed || !self.key(&event.logical_key) {
                    return;
                }
            }
            WindowEvent::Focused(true) => self.focused = true,
            WindowEvent::Focused(false) => {
                self.input.held = false;
                // Like any other panel of the bar, it closes when one goes on with something else.
                // Not on Hyprland: with focus following the mouse the panel loses the focus as
                // soon as the pointer leaves it, which closed it while it was being used. There
                // it closes with its button, Escape or the icon.
                if self.focused
                    && self.tray.is_some()
                    && !hyprland::active()
                    && !self.stays()
                    && self.stage.is_open()
                {
                    self.left = Some(Instant::now());
                    self.stage.hide();
                }
                self.focused = false;
            }
            WindowEvent::Occluded(covered) => {
                self.covered = covered;
                self.shown = None;
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                self.shown = None;
            }
            WindowEvent::RedrawRequested => {
                self.redraw(event_loop);
                return;
            }
            _ => return,
        }
        self.redraw_soon();
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        // Let the worker end (it also ends when the sender drops) and wait for it, so a
        // QuitDaemon in flight finishes before the process goes.
        let _ = self.commands.send(Command::Detach);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        // While the display connection is still open.
        self.gone();
        self.tray = None;
        instance::release(&self.paths.hub_dir(), APP_ID);
    }
}

/// What the icon in the tray shows.
fn tray_look(model: &Model) -> tray::Look {
    let l = model.language;
    let face = says::face(model, Instant::now());
    let connected = model.daemon().is_some_and(|s| s.headset.is_some());
    let dot = match &face.pose {
        Pose::Fallen => Dot::Failed,
        Pose::Code(_) => Dot::Wanted,
        _ if face.fix || matches!(face.main, Main::Install | Main::Retry) => Dot::Wanted,
        Pose::Asleep => Dot::None,
        _ if connected => Dot::Connected,
        _ => Dot::Waiting,
    };
    let power = match face.main {
        Main::Start => t(l, "Start", "Iniciar"),
        Main::Stop => t(l, "Stop", "Detener"),
        _ => "",
    };
    tray::Look {
        name: name(),
        state: face.title,
        dot,
        dark: model.desktop_dark,
        open: t(l, "Open", "Abrir").to_owned(),
        power: power.to_owned(),
        quit: t(l, "Quit", "Salir").to_owned(),
    }
}

/// The name of the app, which is that of its window.
fn name() -> String {
    Window::default_attributes()
        .with_title("SnailXR Server")
        .title
}

fn run_window() -> i32 {
    let fail = |error: &dyn std::fmt::Display| {
        no_window(&error.to_string());
        1
    };
    let paths = match Paths::from_env() {
        Ok(paths) => paths,
        Err(error) => return fail(&error),
    };
    let (config, problems) = HubConfig::load(&paths.hub_conf());
    for problem in problems {
        eprintln!("snailxr-hub: settings: {problem}");
    }
    let desktop_language = Language::from_environment(|name| std::env::var(name).ok());
    let (language, language_auto) = first_language(&config, desktop_language);
    // Only now that there is nothing else it could be: the one there is comes out instead.
    let token = ["XDG_ACTIVATION_TOKEN", "DESKTOP_STARTUP_ID"]
        .into_iter()
        .find_map(|name| std::env::var(name).ok())
        .unwrap_or_default();
    let others = match instance::claim(&paths.hub_dir(), APP_ID, &token) {
        instance::Claim::First(listener) => listener,
        instance::Claim::Second => return 0,
    };
    let theme = Theme::from_key(config.appearance.as_deref().unwrap_or_default());
    let mut model = Model::new(language, theme, config.background_on_close);
    model.language_auto = language_auto;
    model.desktop_language = desktop_language.unwrap_or_default();
    model.permits_done = config.wizard_done;
    let desktop = Desktop::connect();
    let taste = desktop.taste();
    // Where nobody says, bars are dark more often than not.
    model.desktop_dark = taste.dark.unwrap_or(true);
    let mut stage = match Stage::new() {
        Ok(stage) => stage,
        Err(error) => return fail(&error),
    };
    stage.calm = taste.calm;
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        usual(info);
        no_window(&info.to_string());
    }));
    let event_loop = match EventLoop::<UserEvent>::with_user_event().build() {
        Ok(event_loop) => event_loop,
        Err(error) => return fail(&format!("no display: {error}")),
    };
    event_loop.set_control_flow(ControlFlow::Wait);
    let (command_tx, command_rx) = mpsc::channel();
    let (update_tx, update_rx) = mpsc::channel();
    let worker = worker::spawn(
        paths.clone(),
        std::env::current_exe().unwrap_or_else(|_| PathBuf::from("snailxr-hub")),
        command_rx,
        update_tx,
        Waker(event_loop.create_proxy()),
    );
    let proxy = event_loop.create_proxy();
    desktop.watch(move |dark| {
        let _ = proxy.send_event(UserEvent::Dark(dark));
    });
    if let Some(others) = others {
        let proxy = event_loop.create_proxy();
        instance::listen(others, move |token| {
            let _ = proxy.send_event(UserEvent::Opened(token));
        });
    }
    let proxy = event_loop.create_proxy();
    let tray = Tray::new(APP_ID, tray_look(&model), move |press| {
        let _ = proxy.send_event(UserEvent::Press(press));
    });
    stage.windowed = tray.is_none().then(name);
    let mut app = App {
        paths,
        config,
        model,
        stage,
        commands: command_tx,
        updates: update_rx,
        worker: Some(worker),
        desktop,
        tray,
        screen: None,
        native: None,
        window: None,
        plain: std::env::var("SNAILXR_HUB_RENDERER").is_ok_and(|v| v == "cpu")
            || hyprland::active(),
        clipboard: arboard::Clipboard::new().ok(),
        input: Input::default(),
        modifiers: ModifiersState::empty(),
        shown: None,
        last: Instant::now(),
        next: None,
        focused: false,
        left: None,
        covered: false,
        hand: false,
        code: None,
        closing: false,
    };
    match event_loop.run_app(&mut app) {
        Ok(()) => 0,
        Err(error) => fail(&error),
    }
}

/// The commands of `snailxr-hub-cli`.
fn run_cli(args: Vec<String>) -> i32 {
    cli::main_with(args, &mut std::io::stdout(), &mut std::io::stderr())
}

const HELP: &str = "\
snailxr-hub: SnailXR Server for the desktop

  snailxr-hub                              open the panel
  snailxr-hub --daemon [flags]             run the background manager
  snailxr-hub doctor | script | ctl | autostart | obs ...
                                           the same without a window (see snailxr-hub ctl --help)
  snailxr-hub --selftest [--dir D] [--gpu] render every page without a display

SNAILXR_HUB_RENDERER=cpu draws the window without OpenGL.";

fn main() {
    signal::keep_descriptors_from_children();
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("--daemon") => {
            args[0] = "daemon".to_owned();
            run_cli(args)
        }
        Some("doctor" | "script" | "ctl" | "autostart" | "obs") => run_cli(args),
        Some("--selftest") => {
            args.remove(0);
            selftest::run(&args)
        }
        Some("-h" | "--help") => {
            println!("{HELP}");
            0
        }
        Some(other) => {
            eprintln!("snailxr-hub: unknown argument {other} (try --help)");
            2
        }
        None => run_window(),
    };
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_choice_stays_and_what_an_older_version_fell_back_to_does_not() {
        use Language::{English, French, German, Spanish};
        let first = |text: &str, desktop| first_language(&HubConfig::parse(text).0, desktop);
        assert_eq!(first("", Some(German)), (German, true));
        assert_eq!(first("", None), (English, true));
        assert_eq!(first("ui_language = auto", Some(German)), (German, true));
        assert_eq!(first("ui_language = fr", Some(German)), (French, false));
        assert_eq!(first("ui_language = xx", Some(German)), (German, true));
        // Of an older version.
        assert_eq!(first("language = en", Some(German)), (German, true));
        assert_eq!(first("language = en", Some(Spanish)), (English, false));
        assert_eq!(first("language = es", Some(English)), (Spanish, false));
        assert_eq!(first("language = es", Some(Spanish)), (Spanish, true));
    }

    #[test]
    fn the_first_language_is_that_of_the_desktop() {
        let with = |pairs: &[(&str, &str)]| {
            Language::from_environment(|name| {
                let found = pairs.iter().find(|(key, _)| *key == name);
                found.map(|(_, value)| (*value).to_owned())
            })
            .unwrap_or_default()
        };
        assert_eq!(with(&[("LANG", "es_MX.UTF-8")]), Language::Spanish);
        assert_eq!(
            with(&[("LANG", "es_ES"), ("LC_ALL", "C")]),
            Language::English
        );
        assert_eq!(with(&[("LC_ALL", ""), ("LANG", "es")]), Language::Spanish);
        assert_eq!(with(&[("LANG", "de_DE.UTF-8")]), Language::German);
        assert_eq!(with(&[]), Language::English);
    }
}

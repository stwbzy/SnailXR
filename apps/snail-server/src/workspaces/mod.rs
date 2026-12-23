//! Workspaces of the PC desktop, for the headset's workspace dock.
//!
//! The headset asks for a switch with a reserved `KeyEvent` code
//! ([`snail_protocol::workspace_from_select_code`]) and the PC reports which
//! workspaces exist and which one is active.
//!
//! Supported desktop backends (auto-detected in order):
//! - Hyprland (native Unix socket IPC + `hyprctl`)
//! - Sway / i3 (native Unix socket `i3-ipc`)
//! - Niri (native Unix socket JSON IPC)
//! - KDE Plasma 5 & 6 (KWin `VirtualDesktopManager` D-Bus + `dbus-monitor`)
//! - COSMIC, Labwc, River, and other Wayland compositors advertising
//!   `ext_workspace_manager_v1` (native zero-dependency Wayland wire client)
//! - X11 EWMH fallback via `wmctrl` / `xdotool` (XFCE, Cinnamon, MATE, etc.)

mod ext_wayland;
mod hyprland;
mod kde;
mod niri;
mod sway;
mod x11;

use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

/// Most workspaces the dock lists.
pub(crate) const MAX_LISTED: usize = snail_protocol::MAX_WORKSPACE_SELECT as usize;

/// One workspace of the desktop.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Workspace {
    pub id: u16,
    pub windows: u32,
    /// Active on some monitor.
    pub active: bool,
    /// Active on the focused monitor.
    pub focused: bool,
}

impl Workspace {
    /// Wire form for a `WorkspaceList`.
    pub(crate) fn wire(&self) -> snail_protocol::WorkspaceEntry {
        let mut flags = 0;
        if self.active {
            flags |= snail_protocol::WORKSPACE_FLAG_VISIBLE;
        }
        if self.focused {
            flags |= snail_protocol::WORKSPACE_FLAG_FOCUSED;
        }
        snail_protocol::WorkspaceEntry {
            id: u8::try_from(self.id).unwrap_or(u8::MAX),
            windows: u8::try_from(self.windows).unwrap_or(u8::MAX),
            flags,
        }
    }
}

/// Ensures every backend obeys `WorkspaceList` wire invariants:
/// ids in `1..=MAX_WORKSPACE_SELECT`, strictly ascending, unique,
/// `focused => active`, at most one focused entry, capped at [`MAX_LISTED`].
pub(crate) fn normalize(raw: Vec<Workspace>) -> Vec<Workspace> {
    let mut list: Vec<Workspace> = raw
        .into_iter()
        .filter(|w| w.id >= 1 && w.id <= snail_protocol::MAX_WORKSPACE_SELECT)
        .map(|mut w| {
            if w.focused {
                w.active = true;
            }
            w
        })
        .collect();
    list.sort_by_key(|w| w.id);
    let mut deduped: Vec<Workspace> = Vec::with_capacity(list.len());
    for ws in list {
        if let Some(last) = deduped.last_mut().filter(|last| last.id == ws.id) {
            last.windows = last.windows.max(ws.windows);
            last.active |= ws.active;
            last.focused |= ws.focused;
        } else {
            deduped.push(ws);
        }
    }
    let mut saw_focused = false;
    for ws in &mut deduped {
        if ws.focused {
            if saw_focused {
                ws.focused = false;
            } else {
                saw_focused = true;
            }
        }
    }
    deduped.truncate(MAX_LISTED);
    deduped
}

/// `WorkspaceList` for `list`.
pub(crate) fn wire_list(
    sequence: snail_protocol::Sequence,
    list: &[Workspace],
) -> snail_protocol::WorkspaceList {
    let normalized = normalize(list.to_vec());
    let mut entries = [snail_protocol::WorkspaceEntry::default(); snail_protocol::MAX_WORKSPACES];
    let count = normalized.len().min(entries.len());
    for (slot, workspace) in entries.iter_mut().zip(&normalized) {
        *slot = workspace.wire();
    }
    snail_protocol::WorkspaceList {
        sequence,
        count: count as u8,
        entries,
    }
}

/// Active desktop backend selected for this session.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Backend {
    Hyprland,
    Sway,
    Niri,
    Kde,
    ExtWayland,
    X11,
}

fn detect_backend() -> Option<Backend> {
    if hyprland::available() {
        return Some(Backend::Hyprland);
    }
    if sway::available() {
        return Some(Backend::Sway);
    }
    if niri::available() {
        return Some(Backend::Niri);
    }
    if kde::available() {
        return Some(Backend::Kde);
    }
    if ext_wayland::available() {
        return Some(Backend::ExtWayland);
    }
    if x11::available() {
        return Some(Backend::X11);
    }
    None
}

/// Whether this PC can list and switch workspaces.
pub(crate) fn available() -> bool {
    detect_backend().is_some()
}

/// Shared, always-current workspace list.
#[derive(Default)]
pub(crate) struct Watch {
    state: Mutex<(u64, Vec<Workspace>)>,
}

impl Watch {
    /// Revision and list; the revision grows whenever the list changes.
    pub(crate) fn snapshot(&self) -> (u64, Vec<Workspace>) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(crate) fn update(&self, list: Vec<Workspace>) {
        let list = normalize(list);
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.1 != list {
            state.0 += 1;
            state.1 = list;
        }
    }
}

/// The watcher, started on first use. Its list stays empty when no backend matches.
pub(crate) fn watch() -> &'static Arc<Watch> {
    static WATCH: OnceLock<Arc<Watch>> = OnceLock::new();
    WATCH.get_or_init(|| {
        let shared = Arc::new(Watch::default());
        let worker = Arc::clone(&shared);
        if let Err(error) = thread::Builder::new()
            .name("snailxr-workspaces".into())
            .spawn(move || watch_loop(&worker))
        {
            eprintln!("snail-server: workspace watcher failed: {error}");
        }
        shared
    })
}

fn watch_loop(shared: &Watch) {
    loop {
        match detect_backend() {
            Some(Backend::Hyprland) => hyprland::watch_once(shared),
            Some(Backend::Sway) => sway::watch_once(shared),
            Some(Backend::Niri) => niri::watch_once(shared),
            Some(Backend::Kde) => kde::watch_once(shared),
            Some(Backend::ExtWayland) => ext_wayland::watch_once(shared),
            Some(Backend::X11) => x11::watch_once(shared),
            None => {
                shared.update(Vec::new());
                thread::sleep(Duration::from_secs(5));
            }
        }
    }
}

struct SwitchWorker {
    pending: Mutex<Option<u16>>,
    wake: Condvar,
}

/// Switches to workspace `id` on a serialized helper thread, so desktop IPC
/// never stalls the session and a sweep over several chips ends on the last.
pub(crate) fn switch_to(id: u16) {
    static WORKER: OnceLock<Arc<SwitchWorker>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let worker = Arc::new(SwitchWorker {
            pending: Mutex::new(None),
            wake: Condvar::new(),
        });
        let shared = Arc::clone(&worker);
        if let Err(error) = thread::Builder::new()
            .name("snailxr-ws-switch".into())
            .spawn(move || switch_loop(&shared))
        {
            eprintln!("snail-server: workspace switch thread failed: {error}");
        }
        worker
    });
    *worker.pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(id);
    worker.wake.notify_one();
}

fn switch_loop(worker: &SwitchWorker) {
    loop {
        let id = {
            let mut guard = worker.pending.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(id) = guard.take() {
                    break id;
                }
                guard = worker.wake.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
        };
        let result = match detect_backend() {
            Some(Backend::Hyprland) => hyprland::switch_to(id),
            Some(Backend::Sway) => sway::switch_to(id),
            Some(Backend::Niri) => niri::switch_to(id),
            Some(Backend::Kde) => kde::switch_to(id),
            Some(Backend::ExtWayland) => ext_wayland::switch_to(id),
            Some(Backend::X11) => x11::switch_to(id),
            None => Err("no supported workspace backend".to_owned()),
        };
        if let Err(error) = result {
            eprintln!("snail-server: workspace {id} not selected: {error}");
        }
    }
}

/// Returns whether an executable name exists in `PATH`.
pub(crate) fn command_exists(program: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| {
        let candidate = dir.join(program);
        candidate.is_file()
    })
}

/// Parses `"key": true` inside a flat JSON object slice.
pub(crate) fn json_true_field(obj: &str, key: &str) -> bool {
    let needle = format!("\"{key}\"");
    obj.find(&needle).is_some_and(|at| {
        obj[at + needle.len()..]
            .trim_start()
            .strip_prefix(':')
            .is_some_and(|value| value.trim_start().starts_with("true"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_deduplicates_sorts_and_caps_focused() {
        let normalized = normalize(vec![
            Workspace {
                id: 0,
                windows: 2,
                active: true,
                focused: false,
            },
            Workspace {
                id: 3,
                windows: 1,
                active: false,
                focused: true,
            },
            Workspace {
                id: 2,
                windows: 4,
                active: true,
                focused: true,
            },
            Workspace {
                id: 2,
                windows: 1,
                active: false,
                focused: false,
            },
            Workspace {
                id: 99,
                windows: 1,
                active: false,
                focused: false,
            },
        ]);
        assert_eq!(
            normalized,
            vec![
                Workspace {
                    id: 2,
                    windows: 4,
                    active: true,
                    focused: true,
                },
                Workspace {
                    id: 3,
                    windows: 1,
                    active: true,
                    focused: false,
                },
            ]
        );
    }

    #[test]
    fn watch_only_bumps_the_revision_on_a_real_change() {
        let watch = Watch::default();
        let list = vec![Workspace {
            id: 1,
            windows: 2,
            active: true,
            focused: true,
        }];
        watch.update(list.clone());
        watch.update(list);
        assert_eq!(watch.snapshot().0, 1);
        watch.update(Vec::new());
        assert_eq!(watch.snapshot().0, 2);
    }
}

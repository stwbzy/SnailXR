//! Workspaces of the PC desktop, for the headset's workspace dock.
//!
//! The headset asks for a switch with a reserved `KeyEvent` code
//! ([`snail_protocol::workspace_from_select_code`]) and the PC reports which
//! workspaces exist and which one is active. Only Hyprland is supported;
//! elsewhere no list is ever produced and the dock never appears.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::process::Command;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use crate::monitor_layout::{
    hyprland_socket_path, json_i64_field, json_string_field, split_top_level_json_objects,
};

/// Most workspaces the dock lists.
#[allow(dead_code)]
pub(crate) const MAX_LISTED: usize = snail_protocol::MAX_WORKSPACE_SELECT as usize;

/// One workspace of the desktop.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Workspace {
    pub id: u16,
    pub name: String,
    pub windows: u32,
    /// Active on some monitor.
    pub active: bool,
}

/// Workspaces worth showing, ordered by id: those with windows plus the
/// active ones. Special workspaces (negative ids) and ids the headset cannot
/// request are left out.
pub(crate) fn parse_workspaces(workspaces_json: &str, monitors_json: &str) -> Vec<Workspace> {
    let active_ids = parse_active_ids(monitors_json);
    let mut list = Vec::new();
    for obj in split_top_level_json_objects(workspaces_json.trim()) {
        let Some(id) = json_i64_field(obj, "id").and_then(|v| u16::try_from(v).ok()) else {
            continue;
        };
        if id == 0 || id > snail_protocol::MAX_WORKSPACE_SELECT {
            continue;
        }
        let windows = json_i64_field(obj, "windows")
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        let active = active_ids.contains(&id);
        if windows == 0 && !active {
            continue;
        }
        list.push(Workspace {
            id,
            name: json_string_field(obj, "name").unwrap_or_else(|| id.to_string()),
            windows,
            active,
        });
    }
    // An active workspace without windows is missing from `workspaces` on
    // some builds; keep it listed anyway.
    for id in &active_ids {
        if !list.iter().any(|w| w.id == *id) {
            list.push(Workspace {
                id: *id,
                name: id.to_string(),
                windows: 0,
                active: true,
            });
        }
    }
    list.sort_by_key(|w| w.id);
    list.truncate(MAX_LISTED);
    list
}

fn parse_active_ids(monitors_json: &str) -> Vec<u16> {
    split_top_level_json_objects(monitors_json.trim())
        .into_iter()
        .filter_map(|obj| {
            let rest = &obj[obj.find("\"activeWorkspace\"")?..];
            json_i64_field(rest, "id").and_then(|v| u16::try_from(v).ok())
        })
        .collect()
}

/// Whether a socket2 event line can change the list.
fn event_changes_list(line: &str) -> bool {
    let name = line.split(">>").next().unwrap_or("");
    matches!(
        name,
        "workspacev2"
            | "createworkspacev2"
            | "destroyworkspacev2"
            | "moveworkspacev2"
            | "focusedmonv2"
            | "openwindow"
            | "closewindow"
            | "movewindowv2"
            | "monitoraddedv2"
            | "monitorremoved"
    )
}

/// Current workspaces; `None` when Hyprland is not reachable.
fn query() -> Option<Vec<Workspace>> {
    let workspaces = hyprctl_json("workspaces")?;
    let monitors = hyprctl_json("monitors")?;
    Some(parse_workspaces(&workspaces, &monitors))
}

fn hyprctl_json(what: &str) -> Option<String> {
    let mut stream = UnixStream::connect(hyprland_socket_path()?).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(300)));
    stream.write_all(format!("j/{what}").as_bytes()).ok()?;
    let mut raw = Vec::new();
    stream.take(262_144).read_to_end(&mut raw).ok()?;
    String::from_utf8(raw).ok()
}

/// Shared, always-current workspace list.
// Read by the headset link in the next step (WS-0b).
#[allow(dead_code)]
#[derive(Default)]
pub(crate) struct Watch {
    state: Mutex<(u64, Vec<Workspace>)>,
}

#[allow(dead_code)]
impl Watch {
    /// Revision and list; the revision grows whenever the list changes.
    pub(crate) fn snapshot(&self) -> (u64, Vec<Workspace>) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn update(&self, list: Vec<Workspace>) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.1 != list {
            state.0 += 1;
            state.1 = list;
        }
    }
}

/// The watcher, started on first use. Its list stays empty off Hyprland.
#[allow(dead_code)]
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
        match event_stream() {
            Some(stream) => {
                if let Some(list) = query() {
                    shared.update(list);
                }
                for line in BufReader::new(stream).lines().map_while(Result::ok) {
                    if event_changes_list(&line) {
                        if let Some(list) = query() {
                            shared.update(list);
                        }
                    }
                }
                // Hyprland went away: no workspaces until it is back.
                shared.update(Vec::new());
            }
            None => thread::sleep(Duration::from_secs(5)),
        }
    }
}

fn event_stream() -> Option<UnixStream> {
    let socket = hyprland_socket_path()?.with_file_name(".socket2.sock");
    UnixStream::connect(socket).ok()
}

struct SwitchWorker {
    pending: Mutex<Option<u16>>,
    wake: Condvar,
}

/// Switches to workspace `id` on a serialized helper thread, so `hyprctl`
/// never stalls the session and a sweep over several cards ends on the last.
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
        if let Err(error) = dispatch_focus(id) {
            eprintln!("snail-server: workspace {id} not selected: {error}");
        }
    }
}

/// Lua configs (Hyprland ≥ 0.55) take `hl.dsp.focus`; older ones `workspace`.
fn dispatch_focus(id: u16) -> Result<(), String> {
    let lua = format!("hl.dsp.focus({{ workspace = {id} }})");
    let Err(lua_error) = hyprctl(&["dispatch", &lua]) else {
        return Ok(());
    };
    hyprctl(&["dispatch", "workspace", &id.to_string()])
        .map_err(|legacy_error| format!("lua: {lua_error}; legacy: {legacy_error}"))
}

fn hyprctl(args: &[&str]) -> Result<(), String> {
    let mut command = Command::new("hyprctl");
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none() {
        command.args(["--instance", "0"]);
    }
    let output = command.args(args).output().map_err(|e| e.to_string())?;
    let reply = String::from_utf8_lossy(&output.stdout);
    if output.status.success() && reply.trim() == "ok" {
        Ok(())
    } else {
        Err(reply.trim().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORKSPACES: &str = r#"[{"id": 1, "name": "1", "monitor": "DP-1", "windows": 1},
        {"id": 3, "name": "3", "monitor": "DP-1", "windows": 0},
        {"id": -98, "name": "special:magic", "monitor": "DP-1", "windows": 2},
        {"id": 5, "name": "5", "monitor": "DP-1", "windows": 4},
        {"id": 40, "name": "40", "monitor": "DP-1", "windows": 1}]"#;
    const MONITORS: &str = r#"[{"id": 0, "name": "DP-1",
        "activeWorkspace": {"id": 5, "name": "5"}, "specialWorkspace": {"id": 0, "name": ""}}]"#;

    #[test]
    fn lists_busy_and_active_workspaces_only_in_order() {
        let list = parse_workspaces(WORKSPACES, MONITORS);
        let ids: Vec<_> = list.iter().map(|w| (w.id, w.active)).collect();
        assert_eq!(ids, [(1, false), (5, true)]);
    }

    #[test]
    fn keeps_an_empty_active_workspace_missing_from_the_list() {
        let monitors = MONITORS.replace("\"id\": 5", "\"id\": 7");
        let list = parse_workspaces(WORKSPACES, &monitors);
        let ids: Vec<_> = list.iter().map(|w| (w.id, w.active)).collect();
        assert_eq!(ids, [(1, false), (5, false), (7, true)]);
    }

    #[test]
    fn garbage_gives_an_empty_list() {
        assert!(parse_workspaces("Unknown request", "").is_empty());
    }

    #[test]
    fn only_list_changing_events_trigger_a_query() {
        assert!(event_changes_list("workspacev2>>3,3"));
        assert!(event_changes_list("openwindow>>a,1,b,c"));
        assert!(!event_changes_list("activewindow>>x,y"));
        assert!(!event_changes_list(""));
    }

    #[test]
    fn watch_only_bumps_the_revision_on_a_real_change() {
        let watch = Watch::default();
        let list = parse_workspaces(WORKSPACES, MONITORS);
        watch.update(list.clone());
        watch.update(list.clone());
        assert_eq!(watch.snapshot().0, 1);
        watch.update(Vec::new());
        assert_eq!(watch.snapshot().0, 2);
    }
}

//! Hyprland workspace backend (Unix socket IPC + `hyprctl`).

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::process::Command;
use std::thread;
use std::time::Duration;

use super::{json_true_field, Watch, Workspace, MAX_LISTED};
use crate::monitor_layout::{hyprland_socket_path, json_i64_field, split_top_level_json_objects};

pub(super) fn available() -> bool {
    hyprland_socket_path().is_some()
}

/// Workspaces worth showing, ordered by id: those with windows plus the
/// active ones. Special workspaces (negative ids) and ids the headset cannot
/// request are left out.
pub(crate) fn parse_workspaces(workspaces_json: &str, monitors_json: &str) -> Vec<Workspace> {
    let shown = parse_shown(monitors_json);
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
        let monitor = shown.iter().find(|(shown_id, _)| *shown_id == id);
        if windows == 0 && monitor.is_none() {
            continue;
        }
        list.push(Workspace {
            id,
            windows,
            active: monitor.is_some(),
            focused: monitor.is_some_and(|(_, focused)| *focused),
        });
    }
    // An active workspace without windows is missing from `workspaces` on
    // some builds; keep it listed anyway.
    for &(id, focused) in &shown {
        if (1..=snail_protocol::MAX_WORKSPACE_SELECT).contains(&id)
            && !list.iter().any(|w| w.id == id)
        {
            list.push(Workspace {
                id,
                windows: 0,
                active: true,
                focused,
            });
        }
    }
    list.sort_by_key(|w| w.id);
    list.truncate(MAX_LISTED);
    list
}

fn parse_shown(monitors_json: &str) -> Vec<(u16, bool)> {
    split_top_level_json_objects(monitors_json.trim())
        .into_iter()
        .filter_map(|obj| {
            let rest = &obj[obj.find("\"activeWorkspace\"")?..];
            let id = json_i64_field(rest, "id").and_then(|v| u16::try_from(v).ok())?;
            Some((id, json_true_field(obj, "focused")))
        })
        .collect()
}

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

fn event_stream() -> Option<UnixStream> {
    let socket = hyprland_socket_path()?.with_file_name(".socket2.sock");
    UnixStream::connect(socket).ok()
}

pub(super) fn watch_once(shared: &Watch) {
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
            shared.update(Vec::new());
        }
        None => thread::sleep(Duration::from_secs(5)),
    }
}

/// Lua configs (Hyprland >= 0.55) take `hl.dsp.focus`; older ones `workspace`.
pub(super) fn switch_to(id: u16) -> Result<(), String> {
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
    use crate::workspaces::wire_list;

    const WORKSPACES: &str = r#"[{"id": 1, "name": "1", "monitor": "DP-1", "windows": 1},
        {"id": 3, "name": "3", "monitor": "DP-1", "windows": 0},
        {"id": -98, "name": "special:magic", "monitor": "DP-1", "windows": 2},
        {"id": 5, "name": "5", "monitor": "DP-1", "windows": 4},
        {"id": 40, "name": "40", "monitor": "DP-1", "windows": 1}]"#;
    const MONITORS: &str = r#"[{"id": 0, "name": "DP-1",
        "activeWorkspace": {"id": 5, "name": "5"}, "specialWorkspace": {"id": 0, "name": ""},
        "focused": true}]"#;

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
    fn marks_the_focused_monitor_and_encodes_flags() {
        let monitors = format!(
            "[{},{{\"id\": 1, \"activeWorkspace\": {{\"id\": 1}}, \"focused\" : false}}]",
            &MONITORS.trim()[1..MONITORS.trim().len() - 1]
        );
        let list = parse_workspaces(WORKSPACES, &monitors);
        let flags: Vec<_> = list.iter().map(|w| (w.id, w.active, w.focused)).collect();
        assert_eq!(flags, [(1, true, false), (5, true, true)]);
        let wire = wire_list(snail_protocol::Sequence::new(9), &list);
        assert_eq!(wire.count, 2);
        assert_eq!(
            wire.workspaces()[0].flags,
            snail_protocol::WORKSPACE_FLAG_VISIBLE
        );
        assert_eq!(
            wire.workspaces()[1],
            snail_protocol::WorkspaceEntry {
                id: 5,
                windows: 4,
                flags: snail_protocol::WORKSPACE_FLAG_VISIBLE
                    | snail_protocol::WORKSPACE_FLAG_FOCUSED,
            }
        );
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
}

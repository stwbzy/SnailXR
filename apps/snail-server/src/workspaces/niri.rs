//! Niri workspace backend using native newline-delimited JSON IPC (`NIRI_SOCKET`).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use super::{json_true_field, Watch, Workspace};
use crate::monitor_layout::{json_i64_field, split_top_level_json_objects};

fn socket_path() -> Option<PathBuf> {
    std::env::var_os("NIRI_SOCKET")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.exists())
}

pub(super) fn available() -> bool {
    socket_path().is_some()
}

pub(crate) fn parse_workspaces(line: &str) -> Vec<Workspace> {
    let Some(start) = line.find("\"Workspaces\"") else {
        return Vec::new();
    };
    let rest = &line[start..];
    let Some(arr_start) = rest.find('[') else {
        return Vec::new();
    };
    split_top_level_json_objects(&rest[arr_start..])
        .into_iter()
        .filter_map(|obj| {
            let idx = json_i64_field(obj, "idx").and_then(|v| u16::try_from(v).ok())?;
            if idx == 0 || idx > snail_protocol::MAX_WORKSPACE_SELECT {
                return None;
            }
            let active = json_true_field(obj, "is_active");
            let focused = json_true_field(obj, "is_focused");
            Some(Workspace {
                id: idx,
                windows: 0,
                active: active || focused,
                focused,
            })
        })
        .collect()
}

fn event_changes_list(line: &str) -> bool {
    line.contains("\"WorkspacesChanged\"")
        || line.contains("\"WorkspaceActivated\"")
        || line.contains("\"WorkspaceActiveWindowChanged\"")
}

fn query() -> Option<Vec<Workspace>> {
    let mut stream = UnixStream::connect(socket_path()?).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    stream.write_all(b"\"Workspaces\"\n").ok()?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).ok()?;
    Some(parse_workspaces(&line))
}

pub(super) fn watch_once(shared: &Watch) {
    let Some(path) = socket_path() else {
        thread::sleep(Duration::from_secs(5));
        return;
    };
    if let Some(list) = query() {
        shared.update(list);
    }
    let Ok(mut stream) = UnixStream::connect(path) else {
        thread::sleep(Duration::from_secs(3));
        return;
    };
    if stream.write_all(b"\"EventStream\"\n").is_err() {
        thread::sleep(Duration::from_secs(3));
        return;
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

pub(super) fn switch_to(id: u16) -> Result<(), String> {
    let path = socket_path().ok_or_else(|| "NIRI_SOCKET unavailable".to_owned())?;
    let mut stream = UnixStream::connect(path).map_err(|e| e.to_string())?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    let req =
        format!("{{\"Action\":{{\"FocusWorkspace\":{{\"reference\":{{\"Index\":{id}}}}}}}}}\n");
    stream
        .write_all(req.as_bytes())
        .map_err(|e| e.to_string())?;
    let mut reply = String::new();
    let _ = BufReader::new(stream).read_line(&mut reply);
    if reply.contains("\"Ok\"") {
        Ok(())
    } else {
        Err(reply.trim().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_niri_workspaces_reply() {
        let reply = r#"{"Ok":{"Workspaces":[{"id":10,"idx":1,"name":null,"output":"DP-1","is_active":false,"is_focused":false},{"id":11,"idx":2,"name":"code","output":"DP-1","is_active":true,"is_focused":true}]}}"#;
        let list = parse_workspaces(reply);
        assert_eq!(
            list,
            vec![
                Workspace {
                    id: 1,
                    windows: 0,
                    active: false,
                    focused: false,
                },
                Workspace {
                    id: 2,
                    windows: 0,
                    active: true,
                    focused: true,
                },
            ]
        );
    }
}

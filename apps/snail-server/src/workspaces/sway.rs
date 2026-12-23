//! Sway / i3 workspace backend using native `i3-ipc` Unix socket framing.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use super::{json_true_field, Watch, Workspace};
use crate::monitor_layout::{json_i64_field, split_top_level_json_objects};

const MAGIC: &[u8; 6] = b"i3-ipc";
const MSG_RUN_COMMAND: u32 = 0;
const MSG_GET_WORKSPACES: u32 = 1;
const MSG_SUBSCRIBE: u32 = 2;

fn socket_path() -> Option<PathBuf> {
    std::env::var_os("SWAYSOCK")
        .or_else(|| std::env::var_os("I3SOCK"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.exists())
}

pub(super) fn available() -> bool {
    socket_path().is_some()
}

fn send_ipc(stream: &mut UnixStream, msg_type: u32, payload: &[u8]) -> std::io::Result<()> {
    let mut header = [0_u8; 14];
    header[..6].copy_from_slice(MAGIC);
    header[6..10].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    header[10..14].copy_from_slice(&msg_type.to_le_bytes());
    stream.write_all(&header)?;
    stream.write_all(payload)
}

fn recv_ipc(stream: &mut UnixStream) -> std::io::Result<(u32, String)> {
    let mut header = [0_u8; 14];
    stream.read_exact(&mut header)?;
    if &header[..6] != MAGIC {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "bad i3-ipc magic",
        ));
    }
    let len = u32::from_le_bytes([header[6], header[7], header[8], header[9]]) as usize;
    let msg_type = u32::from_le_bytes([header[10], header[11], header[12], header[13]]);
    if len > 2 * 1024 * 1024 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "i3-ipc payload too large",
        ));
    }
    let mut buf = vec![0_u8; len];
    stream.read_exact(&mut buf)?;
    let text = String::from_utf8(buf)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    Ok((msg_type, text))
}

pub(crate) fn parse_workspaces(json: &str) -> Vec<Workspace> {
    split_top_level_json_objects(json.trim())
        .into_iter()
        .filter_map(|obj| {
            let num = json_i64_field(obj, "num").and_then(|v| u16::try_from(v).ok())?;
            if num == 0 || num > snail_protocol::MAX_WORKSPACE_SELECT {
                return None;
            }
            let active = json_true_field(obj, "visible");
            let focused = json_true_field(obj, "focused");
            Some(Workspace {
                id: num,
                windows: 0,
                active: active || focused,
                focused,
            })
        })
        .collect()
}

fn query() -> Option<Vec<Workspace>> {
    let mut stream = UnixStream::connect(socket_path()?).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    send_ipc(&mut stream, MSG_GET_WORKSPACES, b"").ok()?;
    let (_, json) = recv_ipc(&mut stream).ok()?;
    Some(parse_workspaces(&json))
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
    if send_ipc(&mut stream, MSG_SUBSCRIBE, br#"["workspace"]"#).is_err() {
        thread::sleep(Duration::from_secs(3));
        return;
    }
    // Initial subscribe acknowledgement.
    if recv_ipc(&mut stream).is_err() {
        return;
    }
    while recv_ipc(&mut stream).is_ok() {
        if let Some(list) = query() {
            shared.update(list);
        }
    }
    shared.update(Vec::new());
}

pub(super) fn switch_to(id: u16) -> Result<(), String> {
    let path = socket_path().ok_or_else(|| "SWAYSOCK/I3SOCK unavailable".to_owned())?;
    let mut stream = UnixStream::connect(path).map_err(|e| e.to_string())?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    let cmd = format!("workspace number {id}");
    send_ipc(&mut stream, MSG_RUN_COMMAND, cmd.as_bytes()).map_err(|e| e.to_string())?;
    let (_, reply) = recv_ipc(&mut stream).map_err(|e| e.to_string())?;
    if json_true_field(&reply, "success") {
        Ok(())
    } else {
        Err(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sway_workspaces_json() {
        let json = r#"[
            {"num": 1, "name": "1", "visible": true, "focused": false},
            {"num": 3, "name": "3:web", "visible": true, "focused": true},
            {"num": -1, "name": "scratch", "visible": false, "focused": false}
        ]"#;
        let list = parse_workspaces(json);
        assert_eq!(
            list,
            vec![
                Workspace {
                    id: 1,
                    windows: 0,
                    active: true,
                    focused: false,
                },
                Workspace {
                    id: 3,
                    windows: 0,
                    active: true,
                    focused: true,
                },
            ]
        );
    }
}

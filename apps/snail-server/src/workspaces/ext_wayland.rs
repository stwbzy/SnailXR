//! Standard Wayland `ext-workspace-v1` (`ext_workspace_manager_v1`) backend.
//!
//! Covers COSMIC (`cosmic-comp`), Labwc, River, and any other Wayland
//! compositor advertising `ext_workspace_manager_v1` with zero external crates.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use super::{Watch, Workspace, MAX_LISTED};

const WL_DISPLAY_ID: u32 = 1;
const WL_REGISTRY_ID: u32 = 2;
const WL_CALLBACK_ID: u32 = 3;
const EXT_MANAGER_ID: u32 = 4;

const WL_DISPLAY_SYNC: u16 = 0;
const WL_DISPLAY_GET_REGISTRY: u16 = 1;
const WL_DISPLAY_EV_ERROR: u16 = 0;
const WL_DISPLAY_EV_DELETE_ID: u16 = 1;

const WL_REGISTRY_BIND: u16 = 0;
const WL_REGISTRY_EV_GLOBAL: u16 = 0;

const EXT_MANAGER_IFACE: &str = "ext_workspace_manager_v1";
const EXT_MANAGER_COMMIT: u16 = 0;
const EXT_MANAGER_EV_WORKSPACE: u16 = 1;
const EXT_MANAGER_EV_DONE: u16 = 2;
const EXT_MANAGER_EV_FINISHED: u16 = 3;

const EXT_WS_ACTIVATE: u16 = 1;
const EXT_WS_EV_NAME: u16 = 1;
const EXT_WS_EV_COORDS: u16 = 2;
const EXT_WS_EV_STATE: u16 = 3;
const EXT_WS_EV_REMOVED: u16 = 5;

const STATE_ACTIVE: u32 = 1;
const STATE_HIDDEN: u32 = 4;

#[derive(Clone, Debug, Default)]
struct WsObject {
    seq: u64,
    name: String,
    coords: Vec<u32>,
    state: u32,
}

struct LiveHandle {
    stream: UnixStream,
    /// Mapping from headset workspace id (1..=16) to Wayland object id.
    objects: BTreeMap<u16, u32>,
}

fn live_handle() -> &'static Mutex<Option<LiveHandle>> {
    static HANDLE: OnceLock<Mutex<Option<LiveHandle>>> = OnceLock::new();
    HANDLE.get_or_init(|| Mutex::new(None))
}

fn wayland_socket_path() -> Option<PathBuf> {
    let display = std::env::var_os("WAYLAND_DISPLAY").filter(|v| !v.is_empty())?;
    let path = PathBuf::from(&display);
    if path.is_absolute() {
        return path.exists().then_some(path);
    }
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    let full = runtime.join(path);
    full.exists().then_some(full)
}

fn write_msg(
    stream: &mut UnixStream,
    obj_id: u32,
    opcode: u16,
    payload: &[u8],
) -> std::io::Result<()> {
    let size = (8 + payload.len()) as u32;
    let mut header = [0_u8; 8];
    header[0..4].copy_from_slice(&obj_id.to_le_bytes());
    header[4..8].copy_from_slice(&((size << 16) | u32::from(opcode)).to_le_bytes());
    stream.write_all(&header)?;
    if !payload.is_empty() {
        stream.write_all(payload)?;
    }
    Ok(())
}

fn push_wl_string(buf: &mut Vec<u8>, s: &str) {
    let bytes = s.as_bytes();
    let len_with_nul = bytes.len() + 1;
    buf.extend_from_slice(&(len_with_nul as u32).to_le_bytes());
    buf.extend_from_slice(bytes);
    buf.push(0);
    while !buf.len().is_multiple_of(4) {
        buf.push(0);
    }
}

fn read_u32(payload: &[u8], offset: &mut usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let slice = payload.get(*offset..end)?;
    *offset = end;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_wl_string(payload: &[u8], offset: &mut usize) -> Option<String> {
    let len = read_u32(payload, offset)? as usize;
    if len == 0 {
        return Some(String::new());
    }
    let padded = (len + 3) & !3;
    let end = offset.checked_add(padded)?;
    let slice = payload.get(*offset..end)?;
    *offset = end;
    let raw = &slice[..len.saturating_sub(1)];
    Some(String::from_utf8_lossy(raw).into_owned())
}

fn read_wl_u32_array(payload: &[u8], offset: &mut usize) -> Option<Vec<u32>> {
    let byte_len = read_u32(payload, offset)? as usize;
    let padded = (byte_len + 3) & !3;
    let end = offset.checked_add(padded)?;
    let slice = payload.get(*offset..end)?;
    *offset = end;
    let data = &slice[..byte_len];
    Some(
        data.as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
            .collect(),
    )
}

fn read_event(stream: &mut UnixStream) -> std::io::Result<(u32, u16, Vec<u8>)> {
    let mut header = [0_u8; 8];
    stream.read_exact(&mut header)?;
    let obj_id = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    let word = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
    let size = (word >> 16) as usize;
    let opcode = (word & 0xffff) as u16;
    if !(8..=65536).contains(&size) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid Wayland message size",
        ));
    }
    let mut payload = vec![0_u8; size - 8];
    if !payload.is_empty() {
        stream.read_exact(&mut payload)?;
    }
    Ok((obj_id, opcode, payload))
}

fn bind_ext_manager(
    stream: &mut UnixStream,
    global_name: u32,
    global_version: u32,
) -> std::io::Result<()> {
    let mut payload = Vec::with_capacity(40);
    payload.extend_from_slice(&global_name.to_le_bytes());
    push_wl_string(&mut payload, EXT_MANAGER_IFACE);
    payload.extend_from_slice(&global_version.min(1).to_le_bytes());
    payload.extend_from_slice(&EXT_MANAGER_ID.to_le_bytes());
    write_msg(stream, WL_REGISTRY_ID, WL_REGISTRY_BIND, &payload)
}

fn probe_ext_workspace_global() -> bool {
    let Some(path) = wayland_socket_path() else {
        return false;
    };
    let Ok(mut stream) = UnixStream::connect(path) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(400)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(400)));
    if write_msg(
        &mut stream,
        WL_DISPLAY_ID,
        WL_DISPLAY_GET_REGISTRY,
        &WL_REGISTRY_ID.to_le_bytes(),
    )
    .is_err()
        || write_msg(
            &mut stream,
            WL_DISPLAY_ID,
            WL_DISPLAY_SYNC,
            &WL_CALLBACK_ID.to_le_bytes(),
        )
        .is_err()
    {
        return false;
    }
    while let Ok((obj_id, opcode, payload)) = read_event(&mut stream) {
        if obj_id == WL_CALLBACK_ID && opcode == 0 {
            break;
        }
        if obj_id == WL_REGISTRY_ID && opcode == WL_REGISTRY_EV_GLOBAL {
            let mut off = 0;
            let _name = read_u32(&payload, &mut off);
            if let Some(iface) = read_wl_string(&payload, &mut off) {
                if iface == EXT_MANAGER_IFACE {
                    return true;
                }
            }
        }
    }
    false
}

/// Checks whether the active Wayland compositor advertises `ext_workspace_manager_v1`.
pub(super) fn available() -> bool {
    static CACHED: OnceLock<bool> = OnceLock::new();
    if wayland_socket_path().is_none() {
        return false;
    }
    *CACHED.get_or_init(probe_ext_workspace_global)
}

/// Builds the headset workspace list and `id -> wl_object_id` map from live objects.
fn build_snapshot(objects: &BTreeMap<u32, WsObject>) -> (Vec<Workspace>, BTreeMap<u16, u32>) {
    let mut visible: Vec<(u32, &WsObject)> = objects
        .iter()
        .filter(|(_, ws)| (ws.state & STATE_HIDDEN) == 0 || (ws.state & STATE_ACTIVE) != 0)
        .map(|(&wl_id, ws)| (wl_id, ws))
        .collect();
    visible.sort_by(|a, b| a.1.coords.cmp(&b.1.coords).then(a.1.seq.cmp(&b.1.seq)));

    let mut used = [false; MAX_LISTED + 1];
    let mut assigned: Vec<(u16, u32, bool)> = Vec::with_capacity(visible.len().min(MAX_LISTED));
    let mut next_free = 1_u16;

    // Prefer explicit numeric names when valid and unique (e.g. "1", "2", "3").
    let mut deferred = Vec::new();
    for (wl_id, ws) in visible {
        let active = (ws.state & STATE_ACTIVE) != 0;
        if let Ok(parsed) = ws.name.trim().parse::<u16>() {
            if (1..=snail_protocol::MAX_WORKSPACE_SELECT).contains(&parsed)
                && !used[usize::from(parsed)]
            {
                used[usize::from(parsed)] = true;
                assigned.push((parsed, wl_id, active));
                continue;
            }
        }
        deferred.push((wl_id, active));
    }
    for (wl_id, active) in deferred {
        while usize::from(next_free) <= MAX_LISTED && used[usize::from(next_free)] {
            next_free += 1;
        }
        if usize::from(next_free) > MAX_LISTED {
            break;
        }
        used[usize::from(next_free)] = true;
        assigned.push((next_free, wl_id, active));
        next_free += 1;
    }

    assigned.sort_by_key(|(id, _, _)| *id);
    assigned.truncate(MAX_LISTED);

    let mut focused_taken = false;
    let mut list = Vec::with_capacity(assigned.len());
    let mut map = BTreeMap::new();
    for (id, wl_id, active) in assigned {
        let focused = active && !focused_taken;
        if focused {
            focused_taken = true;
        }
        list.push(Workspace {
            id,
            windows: 0,
            active,
            focused,
        });
        map.insert(id, wl_id);
    }
    (list, map)
}

fn watch_stream(mut reader: UnixStream, writer: UnixStream, shared: &Watch) {
    if write_msg(
        &mut reader,
        WL_DISPLAY_ID,
        WL_DISPLAY_GET_REGISTRY,
        &WL_REGISTRY_ID.to_le_bytes(),
    )
    .is_err()
    {
        return;
    }

    *live_handle().lock().unwrap_or_else(|e| e.into_inner()) = Some(LiveHandle {
        stream: writer,
        objects: BTreeMap::new(),
    });

    let mut bound = false;
    let mut seq = 0_u64;
    let mut objects: BTreeMap<u32, WsObject> = BTreeMap::new();

    while let Ok((obj_id, opcode, payload)) = read_event(&mut reader) {
        if obj_id == WL_DISPLAY_ID {
            if opcode == WL_DISPLAY_EV_ERROR {
                break;
            }
            if opcode == WL_DISPLAY_EV_DELETE_ID {
                continue;
            }
        } else if obj_id == WL_REGISTRY_ID && opcode == WL_REGISTRY_EV_GLOBAL {
            if bound {
                continue;
            }
            let mut off = 0;
            let Some(global_name) = read_u32(&payload, &mut off) else {
                continue;
            };
            let Some(iface) = read_wl_string(&payload, &mut off) else {
                continue;
            };
            let version = read_u32(&payload, &mut off).unwrap_or(1);
            if iface == EXT_MANAGER_IFACE {
                if bind_ext_manager(&mut reader, global_name, version).is_err() {
                    break;
                }
                bound = true;
            }
        } else if obj_id == EXT_MANAGER_ID {
            match opcode {
                EXT_MANAGER_EV_WORKSPACE => {
                    let mut off = 0;
                    if let Some(ws_id) = read_u32(&payload, &mut off) {
                        seq += 1;
                        objects.insert(
                            ws_id,
                            WsObject {
                                seq,
                                ..WsObject::default()
                            },
                        );
                    }
                }
                EXT_MANAGER_EV_DONE => {
                    let (list, map) = build_snapshot(&objects);
                    if let Some(live) = live_handle()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .as_mut()
                    {
                        live.objects = map;
                    }
                    shared.update(list);
                }
                EXT_MANAGER_EV_FINISHED => break,
                _ => {}
            }
        } else if let Some(ws) = objects.get_mut(&obj_id) {
            let mut off = 0;
            match opcode {
                EXT_WS_EV_NAME => {
                    if let Some(name) = read_wl_string(&payload, &mut off) {
                        ws.name = name;
                    }
                }
                EXT_WS_EV_COORDS => {
                    if let Some(coords) = read_wl_u32_array(&payload, &mut off) {
                        ws.coords = coords;
                    }
                }
                EXT_WS_EV_STATE => {
                    if let Some(state) = read_u32(&payload, &mut off) {
                        ws.state = state;
                    }
                }
                EXT_WS_EV_REMOVED => {
                    objects.remove(&obj_id);
                }
                _ => {}
            }
        }
    }

    *live_handle().lock().unwrap_or_else(|e| e.into_inner()) = None;
    shared.update(Vec::new());
}

pub(super) fn watch_once(shared: &Watch) {
    let Some(path) = wayland_socket_path() else {
        thread::sleep(Duration::from_secs(5));
        return;
    };
    let Ok(reader) = UnixStream::connect(path) else {
        thread::sleep(Duration::from_secs(3));
        return;
    };
    let Ok(writer) = reader.try_clone() else {
        thread::sleep(Duration::from_secs(3));
        return;
    };
    watch_stream(reader, writer, shared);
    thread::sleep(Duration::from_secs(1));
}

pub(super) fn switch_to(id: u16) -> Result<(), String> {
    let mut guard = live_handle().lock().unwrap_or_else(|e| e.into_inner());
    let live = guard
        .as_mut()
        .ok_or_else(|| "ext-workspace-v1 connection not ready".to_owned())?;
    let wl_id = *live
        .objects
        .get(&id)
        .ok_or_else(|| format!("workspace {id} not found"))?;
    write_msg(&mut live.stream, wl_id, EXT_WS_ACTIVATE, &[]).map_err(|e| e.to_string())?;
    write_msg(&mut live.stream, EXT_MANAGER_ID, EXT_MANAGER_COMMIT, &[]).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_snapshot_from_named_and_coordinate_workspaces() {
        let mut objects = BTreeMap::new();
        objects.insert(
            0xff00_0001,
            WsObject {
                seq: 1,
                name: "Work".to_owned(),
                coords: vec![1],
                state: STATE_ACTIVE,
            },
        );
        objects.insert(
            0xff00_0002,
            WsObject {
                seq: 2,
                name: "Home".to_owned(),
                coords: vec![0],
                state: 0,
            },
        );
        let (list, map) = build_snapshot(&objects);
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
        assert_eq!(map.get(&1), Some(&0xff00_0002));
        assert_eq!(map.get(&2), Some(&0xff00_0001));
    }

    #[test]
    fn prefers_numeric_names_and_handles_wire_framing() {
        let (mut client, mut server) = UnixStream::pair().unwrap();
        let mut payload = Vec::new();
        payload.extend_from_slice(&0xff00_0005_u32.to_le_bytes());
        write_msg(
            &mut server,
            EXT_MANAGER_ID,
            EXT_MANAGER_EV_WORKSPACE,
            &payload,
        )
        .unwrap();
        let mut name_payload = Vec::new();
        push_wl_string(&mut name_payload, "3");
        write_msg(&mut server, 0xff00_0005, EXT_WS_EV_NAME, &name_payload).unwrap();
        write_msg(
            &mut server,
            0xff00_0005,
            EXT_WS_EV_STATE,
            &STATE_ACTIVE.to_le_bytes(),
        )
        .unwrap();
        write_msg(&mut server, EXT_MANAGER_ID, EXT_MANAGER_EV_DONE, &[]).unwrap();

        let (o1, op1, p1) = read_event(&mut client).unwrap();
        assert_eq!((o1, op1), (EXT_MANAGER_ID, EXT_MANAGER_EV_WORKSPACE));
        let mut off = 0;
        let ws_id = read_u32(&p1, &mut off).unwrap();
        assert_eq!(ws_id, 0xff00_0005);

        let (o2, op2, p2) = read_event(&mut client).unwrap();
        assert_eq!((o2, op2), (ws_id, EXT_WS_EV_NAME));
        off = 0;
        assert_eq!(read_wl_string(&p2, &mut off).as_deref(), Some("3"));

        let (o3, op3, p3) = read_event(&mut client).unwrap();
        assert_eq!((o3, op3), (ws_id, EXT_WS_EV_STATE));
        off = 0;
        assert_eq!(read_u32(&p3, &mut off), Some(STATE_ACTIVE));

        let (o4, op4, _) = read_event(&mut client).unwrap();
        assert_eq!((o4, op4), (EXT_MANAGER_ID, EXT_MANAGER_EV_DONE));
    }
}

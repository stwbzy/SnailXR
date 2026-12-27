//! KDE Plasma 5 & 6 virtual desktop backend via KWin `VirtualDesktopManager` D-Bus.
//!
//! Uses `gdbus` (preferred) or `qdbus6`/`qdbus` for queries and switching, and
//! `dbus-monitor --session` for immediate event-driven updates whenever the user
//! switches, adds, removes, or renames a virtual desktop.

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use super::{command_exists, Watch, Workspace, MAX_LISTED};

const DEST: &str = "org.kde.KWin";
const PATH: &str = "/VirtualDesktopManager";
const IFACE: &str = "org.kde.KWin.VirtualDesktopManager";
const PROPS: &str = "org.freedesktop.DBus.Properties";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DbusTool {
    Gdbus,
    Qdbus(&'static str),
}

fn dbus_tool() -> Option<DbusTool> {
    if command_exists("gdbus") {
        Some(DbusTool::Gdbus)
    } else if command_exists("qdbus6") {
        Some(DbusTool::Qdbus("qdbus6"))
    } else if command_exists("qdbus-qt6") {
        Some(DbusTool::Qdbus("qdbus-qt6"))
    } else if command_exists("qdbus") {
        Some(DbusTool::Qdbus("qdbus"))
    } else if command_exists("qdbus-qt5") {
        Some(DbusTool::Qdbus("qdbus-qt5"))
    } else {
        None
    }
}

fn is_kde_session() -> bool {
    if std::env::var_os("KDE_FULL_SESSION").is_some() {
        return true;
    }
    std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|value| {
        value
            .split(':')
            .any(|part| part.trim().eq_ignore_ascii_case("kde"))
    })
}

pub(super) fn available() -> bool {
    is_kde_session() && dbus_tool().is_some()
}

type DesktopMap = Vec<(u16, String)>;

fn desktop_uuids() -> &'static Mutex<DesktopMap> {
    static CACHE: OnceLock<Mutex<DesktopMap>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

fn cache_uuids(entries: &[(u16, String)]) {
    *desktop_uuids().lock().unwrap_or_else(|e| e.into_inner()) = entries.to_vec();
}

/// Parses KDE virtual desktops from `gdbus` GVariant output, e.g.:
/// `(<[(uint32 0, 'uuid-1', 'Escritorio 1'), (1, 'uuid-2', 'Escritorio 2')]>,)`
/// or `qdbus6 --literal` output, e.g.:
/// `[Variant: [Argument: a(uss) {[Argument: (uss) 0, "uuid-1", "Escritorio 1"], ...}]]`.
pub(crate) fn parse_desktops(raw: &str) -> Vec<(u32, String)> {
    let mut out = Vec::new();
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'(' {
            if let Some((pos, uuid)) = parse_desktop_tuple(raw, i + 1) {
                out.push((pos, uuid));
            }
        }
        i += 1;
    }
    out.sort_by_key(|(pos, _)| *pos);
    out.dedup_by(|a, b| a.1 == b.1);
    out
}

fn parse_desktop_tuple(raw: &str, after_paren: usize) -> Option<(u32, String)> {
    let s = raw[after_paren..].trim_start();
    // Optional qdbus type signature prefix `uss) ` / `iss) `.
    let s = s
        .strip_prefix("uss)")
        .or_else(|| s.strip_prefix("iss)"))
        .map_or(s, str::trim_start);
    // Optional GVariant integer prefix `uint32 ` / `int32 `.
    let s = s
        .strip_prefix("uint32")
        .or_else(|| s.strip_prefix("int32"))
        .map_or(s, str::trim_start);
    let comma = s.find(',')?;
    let pos: u32 = s[..comma].trim().parse().ok()?;
    let after_comma = s[comma + 1..].trim_start();
    let quote = after_comma.as_bytes().first().copied()?;
    if quote != b'\'' && quote != b'"' {
        return None;
    }
    let rest = &after_comma[1..];
    let end_quote = rest.find(quote as char)?;
    let uuid = rest[..end_quote].trim();
    if uuid.is_empty() {
        return None;
    }
    Some((pos, uuid.to_owned()))
}

/// Parses the `current` UUID from `gdbus` (`(<'uuid'>,)`) or `qdbus6` (`[Variant(QString): "uuid"]`).
pub(crate) fn parse_current(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if let Some(start) = trimmed.find('\'') {
        let rest = &trimmed[start + 1..];
        let end = rest.find('\'')?;
        let uuid = rest[..end].trim();
        if !uuid.is_empty() {
            return Some(uuid.to_owned());
        }
    }
    if let Some(start) = trimmed.find('"') {
        let rest = &trimmed[start + 1..];
        let end = rest.find('"')?;
        let uuid = rest[..end].trim();
        if !uuid.is_empty() {
            return Some(uuid.to_owned());
        }
    }
    None
}

fn build_workspaces(
    desktops: &[(u32, String)],
    current: Option<&str>,
) -> (Vec<Workspace>, DesktopMap) {
    let mut list = Vec::with_capacity(desktops.len().min(MAX_LISTED));
    let mut map = Vec::with_capacity(desktops.len().min(MAX_LISTED));
    for (idx, (_, uuid)) in desktops.iter().take(MAX_LISTED).enumerate() {
        let id = (idx + 1) as u16;
        let active = current == Some(uuid.as_str());
        list.push(Workspace {
            id,
            windows: 0,
            active,
            focused: active,
        });
        map.push((id, uuid.clone()));
    }
    (list, map)
}

fn get_property(tool: DbusTool, name: &str) -> Option<String> {
    let output = match tool {
        DbusTool::Gdbus => Command::new("gdbus")
            .args([
                "call",
                "--session",
                "--dest",
                DEST,
                "--object-path",
                PATH,
                "--method",
                "org.freedesktop.DBus.Properties.Get",
                IFACE,
                name,
            ])
            .output()
            .ok()?,
        DbusTool::Qdbus(bin) => Command::new(bin)
            .args([
                "--literal",
                DEST,
                PATH,
                "org.freedesktop.DBus.Properties.Get",
                IFACE,
                name,
            ])
            .output()
            .ok()?,
    };
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

fn query() -> Option<(Vec<Workspace>, DesktopMap)> {
    let tool = dbus_tool()?;
    let desktops_raw = get_property(tool, "desktops")?;
    let desktops = parse_desktops(&desktops_raw);
    if desktops.is_empty() {
        return None;
    }
    let current_raw = get_property(tool, "current").unwrap_or_default();
    let current = parse_current(&current_raw);
    Some(build_workspaces(&desktops, current.as_deref()))
}

fn refresh(shared: &Watch) -> bool {
    if let Some((list, map)) = query() {
        cache_uuids(&map);
        shared.update(list);
        true
    } else {
        cache_uuids(&[]);
        shared.update(Vec::new());
        false
    }
}

pub(super) fn watch_once(shared: &Watch) {
    if !refresh(shared) {
        thread::sleep(Duration::from_secs(3));
        return;
    }

    let Ok(mut child) = Command::new("dbus-monitor")
        .args([
            "--session",
            &format!("type='signal',path='{PATH}',interface='{IFACE}'"),
            &format!("type='signal',path='{PATH}',interface='{PROPS}'"),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        // Fallback when `dbus-monitor` is not installed: lightweight polling.
        loop {
            thread::sleep(Duration::from_millis(1500));
            if !refresh(shared) {
                break;
            }
        }
        return;
    };

    if let Some(stdout) = child.stdout.take() {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if line.contains("path=/VirtualDesktopManager") && line.contains("signal ") {
                refresh(shared);
            }
        }
    }
    let _ = child.wait();
    thread::sleep(Duration::from_millis(500));
}

pub(super) fn switch_to(id: u16) -> Result<(), String> {
    let uuid = {
        let cached = desktop_uuids()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|(entry_id, _)| *entry_id == id)
            .map(|(_, uuid)| uuid.clone());
        match cached {
            Some(uuid) => uuid,
            None => {
                let (_, map) =
                    query().ok_or_else(|| "KWin VirtualDesktopManager unavailable".to_owned())?;
                cache_uuids(&map);
                map.into_iter()
                    .find(|(entry_id, _)| *entry_id == id)
                    .map(|(_, uuid)| uuid)
                    .ok_or_else(|| format!("virtual desktop {id} does not exist"))?
            }
        }
    };
    let tool = dbus_tool().ok_or_else(|| "no gdbus/qdbus6/qdbus tool found".to_owned())?;
    let output = match tool {
        DbusTool::Gdbus => {
            let value = format!("<'{uuid}'>");
            Command::new("gdbus")
                .args([
                    "call",
                    "--session",
                    "--dest",
                    DEST,
                    "--object-path",
                    PATH,
                    "--method",
                    "org.freedesktop.DBus.Properties.Set",
                    IFACE,
                    "current",
                    &value,
                ])
                .output()
                .map_err(|e| e.to_string())?
        }
        DbusTool::Qdbus(bin) => Command::new(bin)
            .args([
                DEST,
                PATH,
                "org.freedesktop.DBus.Properties.Set",
                IFACE,
                "current",
                &uuid,
            ])
            .output()
            .map_err(|e| e.to_string())?,
    };
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gdbus_desktops_and_current() {
        let raw = "(<[(uint32 0, '5daf7919-88fe-4870-9b4c-013555a877db', 'Escritorio 1'), (1, '1ccea073-d866-432f-a1c7-6eb53f835df2', 'Escritorio 2')]>,)";
        let parsed = parse_desktops(raw);
        assert_eq!(
            parsed,
            vec![
                (0, "5daf7919-88fe-4870-9b4c-013555a877db".to_owned()),
                (1, "1ccea073-d866-432f-a1c7-6eb53f835df2".to_owned()),
            ]
        );
        let cur = parse_current("(<'1ccea073-d866-432f-a1c7-6eb53f835df2'>,)").unwrap();
        let (list, map) = build_workspaces(&parsed, Some(&cur));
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
        assert_eq!(map.len(), 2);
    }

    #[test]
    fn parses_qdbus6_desktops_and_current() {
        let raw = r#"[Variant: [Argument: a(uss) {[Argument: (uss) 1, "uuid-b", "Escritorio 2"], [Argument: (uss) 0, "uuid-a", "Escritorio 1"]}]]"#;
        let parsed = parse_desktops(raw);
        assert_eq!(
            parsed,
            vec![(0, "uuid-a".to_owned()), (1, "uuid-b".to_owned()),]
        );
        assert_eq!(
            parse_current(r#"[Variant(QString): "uuid-a"]"#),
            Some("uuid-a".to_owned())
        );
    }
}

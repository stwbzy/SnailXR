//! X11 EWMH workspace fallback (`wmctrl` or `xdotool`).
//!
//! Covers XFCE, Cinnamon, MATE, GNOME on X11, Openbox, and other EWMH window
//! managers when no Wayland or compositor-native backend is active.

use std::process::Command;
use std::thread;
use std::time::Duration;

use super::{command_exists, Watch, Workspace, MAX_LISTED};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum X11Tool {
    Wmctrl,
    Xdotool,
}

fn x11_tool() -> Option<X11Tool> {
    if command_exists("wmctrl") {
        Some(X11Tool::Wmctrl)
    } else if command_exists("xdotool") {
        Some(X11Tool::Xdotool)
    } else {
        None
    }
}

pub(super) fn available() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_none()
        && std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
        && x11_tool().is_some()
}

pub(crate) fn parse_wmctrl(output: &str) -> Vec<Workspace> {
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let idx: u16 = parts.next()?.parse().ok()?;
            let marker = parts.next()?;
            let id = idx.checked_add(1)?;
            if id > snail_protocol::MAX_WORKSPACE_SELECT {
                return None;
            }
            let active = marker == "*";
            Some(Workspace {
                id,
                windows: 0,
                active,
                focused: active,
            })
        })
        .take(MAX_LISTED)
        .collect()
}

fn query() -> Option<Vec<Workspace>> {
    match x11_tool()? {
        X11Tool::Wmctrl => {
            let out = Command::new("wmctrl").arg("-d").output().ok()?;
            if !out.status.success() {
                return None;
            }
            let text = String::from_utf8(out.stdout).ok()?;
            let list = parse_wmctrl(&text);
            (!list.is_empty()).then_some(list)
        }
        X11Tool::Xdotool => {
            let count_out = Command::new("xdotool")
                .arg("get_num_desktops")
                .output()
                .ok()?;
            let cur_out = Command::new("xdotool").arg("get_desktop").output().ok()?;
            if !count_out.status.success() || !cur_out.status.success() {
                return None;
            }
            let count: u16 = String::from_utf8(count_out.stdout)
                .ok()?
                .trim()
                .parse()
                .ok()?;
            let cur: u16 = String::from_utf8(cur_out.stdout)
                .ok()?
                .trim()
                .parse()
                .ok()?;
            let count = count.min(snail_protocol::MAX_WORKSPACE_SELECT);
            Some(
                (0..count)
                    .map(|idx| {
                        let active = idx == cur;
                        Workspace {
                            id: idx + 1,
                            windows: 0,
                            active,
                            focused: active,
                        }
                    })
                    .collect(),
            )
        }
    }
}

pub(super) fn watch_once(shared: &Watch) {
    if let Some(list) = query() {
        shared.update(list);
        thread::sleep(Duration::from_millis(1000));
    } else {
        shared.update(Vec::new());
        thread::sleep(Duration::from_secs(3));
    }
}

pub(super) fn switch_to(id: u16) -> Result<(), String> {
    let idx = id
        .checked_sub(1)
        .ok_or_else(|| "invalid workspace id 0".to_owned())?
        .to_string();
    let tool = x11_tool().ok_or_else(|| "no wmctrl/xdotool tool found".to_owned())?;
    let output = match tool {
        X11Tool::Wmctrl => Command::new("wmctrl")
            .args(["-s", &idx])
            .output()
            .map_err(|e| e.to_string())?,
        X11Tool::Xdotool => Command::new("xdotool")
            .args(["set_desktop", &idx])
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
    fn parses_wmctrl_output() {
        let sample = "0  - DG: 1920x1080  VP: N/A  WA: 0,0 1920x1080  Desktop 1\n\
                      1  * DG: 1920x1080  VP: 0,0  WA: 0,0 1920x1080  Desktop 2\n";
        assert_eq!(
            parse_wmctrl(sample),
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

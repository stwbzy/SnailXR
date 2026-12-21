//! Multi-monitor desktop coordinate mapping for virtual `uinput` pointer events.
//!
//! Linux `/dev/uinput` `EV_ABS` (`ABS_X`/`ABS_Y` in `0..=65535`) spans the entire
//! compositor virtual desktop bounding box, not an individual monitor. When two
//! or more monitors are active side-by-side or stacked, raw `(u, v)` in
//! `0.0..=1.0` from a single captured CRTC would sweep across all monitors.
//!
//! [`MonitorLayout`] queries the active compositor's logical monitor rectangles
//! (`Hyprland`, `kscreen-doctor` on KDE Plasma Wayland, or `xrandr` on X11) and
//! maps monitor-local `(u, v)` coordinates into the exact sub-rectangle of the
//! global virtual desktop.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

/// Logical position and size of one enabled monitor in compositor coordinates.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MonitorRect {
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Combined virtual desktop bounds and per-monitor rectangles.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MonitorLayout {
    monitors: Vec<MonitorRect>,
    min_x: i32,
    min_y: i32,
    total_w: u32,
    total_h: u32,
}

impl MonitorLayout {
    /// Builds a [`MonitorLayout`] from logical monitor rectangles, ignoring empty entries.
    pub fn from_rects(monitors: Vec<MonitorRect>) -> Self {
        let monitors: Vec<MonitorRect> = monitors
            .into_iter()
            .filter(|m| m.width > 0 && m.height > 0)
            .collect();
        if monitors.is_empty() {
            return Self::default();
        }
        let mut min_x = i32::MAX;
        let mut min_y = i32::MAX;
        let mut max_x = i64::MIN;
        let mut max_y = i64::MIN;
        for mon in &monitors {
            min_x = min_x.min(mon.x);
            min_y = min_y.min(mon.y);
            max_x = max_x.max(i64::from(mon.x) + i64::from(mon.width));
            max_y = max_y.max(i64::from(mon.y) + i64::from(mon.height));
        }
        let total_w = u32::try_from((max_x - i64::from(min_x)).max(0)).unwrap_or(0);
        let total_h = u32::try_from((max_y - i64::from(min_y)).max(0)).unwrap_or(0);
        Self {
            monitors,
            min_x,
            min_y,
            total_w,
            total_h,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.monitors.is_empty()
    }

    pub fn monitors(&self) -> &[MonitorRect] {
        &self.monitors
    }

    /// Detects active monitor rectangles from the current graphical session.
    ///
    /// Order: Hyprland IPC -> KDE Plasma `kscreen-doctor -o` -> `xrandr --listmonitors`.
    /// Never panics; returns an empty layout on headless systems so callers fall
    /// back to 1:1 passthrough.
    pub fn detect() -> Self {
        if let Some(layout) = detect_hyprland() {
            if !layout.is_empty() {
                return layout;
            }
        }
        if let Some(layout) = detect_kscreen() {
            if !layout.is_empty() {
                return layout;
            }
        }
        if let Some(layout) = detect_xrandr() {
            if !layout.is_empty() {
                return layout;
            }
        }
        Self::default()
    }

    /// Maps monitor-local normalized coordinates `(u, v)` (`0.0..=1.0`) on
    /// `connector_name` to global normalized desktop coordinates (`0.0..=1.0`).
    pub fn map_uv(&self, connector_name: &str, u: f32, v: f32) -> (f32, f32) {
        let cu = if u.is_finite() {
            u.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let cv = if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if self.monitors.len() <= 1 || self.total_w == 0 || self.total_h == 0 {
            return (cu, cv);
        }
        let Some(mon) = self.find_monitor(connector_name) else {
            return (cu, cv);
        };
        let gx = ((mon.x - self.min_x) as f64 + f64::from(cu) * f64::from(mon.width))
            / f64::from(self.total_w);
        let gy = ((mon.y - self.min_y) as f64 + f64::from(cv) * f64::from(mon.height))
            / f64::from(self.total_h);
        ((gx as f32).clamp(0.0, 1.0), (gy as f32).clamp(0.0, 1.0))
    }

    fn find_monitor(&self, connector_name: &str) -> Option<&MonitorRect> {
        self.monitors
            .iter()
            .find(|m| m.name == connector_name)
            .or_else(|| {
                self.monitors
                    .iter()
                    .find(|m| m.name.eq_ignore_ascii_case(connector_name))
            })
    }
}

fn detect_hyprland() -> Option<MonitorLayout> {
    let sock_path = hyprland_socket_path()?;
    let mut stream = UnixStream::connect(&sock_path).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(150)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(150)));
    stream.write_all(b"j/monitors").ok()?;
    let mut raw = Vec::with_capacity(4096);
    let mut buf = [0_u8; 2048];
    while let Ok(n) = stream.read(&mut buf) {
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
        if raw.len() >= 65_536 {
            break;
        }
    }
    let text = std::str::from_utf8(&raw).ok()?;
    Some(parse_hyprland_monitors_json(text))
}

pub(crate) fn hyprland_socket_path() -> Option<PathBuf> {
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)?;
    let hypr_dir = runtime_dir.join("hypr");
    if let Some(sig) = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE") {
        let candidate = hypr_dir.join(sig).join(".socket.sock");
        if candidate.exists() {
            return Some(candidate);
        }
    }
    let entries = std::fs::read_dir(&hypr_dir).ok()?;
    for entry in entries.flatten() {
        let candidate = entry.path().join(".socket.sock");
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

fn detect_kscreen() -> Option<MonitorLayout> {
    let out = Command::new("kscreen-doctor").arg("-o").output().ok()?;
    if !out.status.success() && out.stdout.is_empty() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    Some(parse_kscreen_output(&text))
}

fn detect_xrandr() -> Option<MonitorLayout> {
    let out = Command::new("xrandr").arg("--listmonitors").output().ok()?;
    if !out.status.success() && out.stdout.is_empty() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    Some(parse_xrandr_listmonitors(&text))
}

/// Parses `hyprctl monitors -j` output into logical monitor rectangles.
pub fn parse_hyprland_monitors_json(input: &str) -> MonitorLayout {
    let trimmed = input.trim();
    if !trimmed.starts_with('[') {
        return MonitorLayout::default();
    }
    let mut rects = Vec::new();
    for obj in split_top_level_json_objects(trimmed) {
        let disabled = json_bool_field(obj, "disabled").unwrap_or(false);
        if disabled {
            continue;
        }
        let Some(name) = json_string_field(obj, "name") else {
            continue;
        };
        let Some(x) = json_i64_field(obj, "x").and_then(|v| i32::try_from(v).ok()) else {
            continue;
        };
        let Some(y) = json_i64_field(obj, "y").and_then(|v| i32::try_from(v).ok()) else {
            continue;
        };
        let Some(raw_w) = json_f64_field(obj, "width") else {
            continue;
        };
        let Some(raw_h) = json_f64_field(obj, "height") else {
            continue;
        };
        let scale = json_f64_field(obj, "scale")
            .filter(|s| s.is_finite() && *s > 0.05)
            .unwrap_or(1.0);
        let transform = json_i64_field(obj, "transform").unwrap_or(0);
        let mut width = (raw_w / scale).round().max(0.0) as u32;
        let mut height = (raw_h / scale).round().max(0.0) as u32;
        if transform.rem_euclid(2) == 1 {
            std::mem::swap(&mut width, &mut height);
        }
        if width > 0 && height > 0 {
            rects.push(MonitorRect {
                name,
                x,
                y,
                width,
                height,
            });
        }
    }
    MonitorLayout::from_rects(rects)
}

/// Parses `kscreen-doctor -o` stdout (stripping ANSI escape sequences).
pub fn parse_kscreen_output(input: &str) -> MonitorLayout {
    let clean = strip_ansi_escapes(input);
    let mut rects = Vec::new();
    let mut cur_name: Option<String> = None;
    let mut cur_enabled = false;
    let mut cur_geom: Option<(i32, i32, u32, u32)> = None;

    let flush = |name: &mut Option<String>,
                 enabled: &mut bool,
                 geom: &mut Option<(i32, i32, u32, u32)>,
                 out: &mut Vec<MonitorRect>| {
        if *enabled {
            if let (Some(n), Some((x, y, w, h))) = (name.take(), *geom) {
                if w > 0 && h > 0 {
                    out.push(MonitorRect {
                        name: n,
                        x,
                        y,
                        width: w,
                        height: h,
                    });
                }
            }
        }
        *name = None;
        *enabled = false;
        *geom = None;
    };

    for raw_line in clean.lines() {
        let line = raw_line.trim();
        if let Some(rest) = line.strip_prefix("Output:") {
            flush(&mut cur_name, &mut cur_enabled, &mut cur_geom, &mut rects);
            // Format: `Output: 1 DP-1 <uuid>`
            let mut parts = rest.split_whitespace();
            let _id = parts.next();
            if let Some(name) = parts.next() {
                cur_name = Some(name.to_owned());
            }
            continue;
        }
        if cur_name.is_none() {
            continue;
        }
        if line == "enabled" {
            cur_enabled = true;
        } else if line == "disabled" {
            cur_enabled = false;
        } else if let Some(rest) = line.strip_prefix("Geometry:") {
            cur_geom = parse_kscreen_geometry(rest.trim());
        }
    }
    flush(&mut cur_name, &mut cur_enabled, &mut cur_geom, &mut rects);
    MonitorLayout::from_rects(rects)
}

fn parse_kscreen_geometry(spec: &str) -> Option<(i32, i32, u32, u32)> {
    // Format: `<x>,<y> <w>x<h>`
    let (pos, size) = spec.split_once(' ')?;
    let (xs, ys) = pos.split_once(',')?;
    let (ws, hs) = size.split_once('x')?;
    let x = xs.trim().parse::<i32>().ok()?;
    let y = ys.trim().parse::<i32>().ok()?;
    let w = ws.trim().parse::<u32>().ok()?;
    let h = hs.trim().parse::<u32>().ok()?;
    Some((x, y, w, h))
}

/// Parses `xrandr --listmonitors` stdout into logical monitor rectangles.
pub fn parse_xrandr_listmonitors(input: &str) -> MonitorLayout {
    let mut rects = Vec::new();
    for line in input.lines() {
        let trimmed = line.trim();
        let Some((head, _rest)) = trimmed.split_once(':') else {
            continue;
        };
        if !head.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        // `0: +*HDMI-A-1 1920/477x1080/268+0+0  HDMI-A-1`
        if tokens.len() < 4 {
            continue;
        }
        let geom = tokens[2];
        let name = tokens[tokens.len() - 1];
        if let Some((w, h, x, y)) = parse_xrandr_geometry(geom) {
            rects.push(MonitorRect {
                name: name.to_owned(),
                x,
                y,
                width: w,
                height: h,
            });
        }
    }
    MonitorLayout::from_rects(rects)
}

fn parse_xrandr_geometry(geom: &str) -> Option<(u32, u32, i32, i32)> {
    // Example: `1920/477x1080/268+1920+0` or `1920x1080+0+0` or `-1920` via `+-1920+0`
    let (w_part, after_x) = geom.split_once('x')?;
    let w_str = w_part.split('/').next()?;
    let w = w_str.parse::<u32>().ok()?;

    // Locate the first `+` or `-` starting the X offset after height (skip `/mm`).
    let mut offset_idx = None;
    for (idx, ch) in after_x.char_indices() {
        if idx > 0 && (ch == '+' || ch == '-') {
            offset_idx = Some(idx);
            break;
        }
    }
    let idx = offset_idx?;
    let h_str = after_x[..idx].split('/').next()?;
    let h = h_str.parse::<u32>().ok()?;

    let mut coords = &after_x[idx..];
    if let Some(stripped) = coords.strip_prefix('+') {
        coords = stripped;
    }
    let mut y_split = None;
    for (i, ch) in coords.char_indices() {
        if i > 0 && (ch == '+' || ch == '-') {
            y_split = Some(i);
            break;
        }
    }
    let yi = y_split?;
    let x = coords[..yi].parse::<i32>().ok()?;
    let y_str = coords[yi..].strip_prefix('+').unwrap_or(&coords[yi..]);
    let y = y_str.parse::<i32>().ok()?;
    Some((w, h, x, y))
}

fn strip_ansi_escapes(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for nc in chars.by_ref() {
                    if ('@'..='~').contains(&nc) {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

pub(crate) fn split_top_level_json_objects(array_str: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut start = None;

    for (idx, ch) in array_str.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => {
                if depth == 0 {
                    start = Some(idx);
                }
                depth += 1;
            }
            '}' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    if let Some(s) = start.take() {
                        out.push(&array_str[s..=idx]);
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn find_json_field_value<'a>(obj: &'a str, key: &str) -> Option<&'a str> {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let bytes = obj.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let ch = bytes[i] as char;
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        match ch {
            '{' | '[' => depth += 1,
            '}' | ']' => depth = depth.saturating_sub(1),
            '"' if depth == 1 => {
                let start = i + 1;
                i += 1;
                let mut key_esc = false;
                while i < bytes.len() {
                    let b = bytes[i] as char;
                    if key_esc {
                        key_esc = false;
                    } else if b == '\\' {
                        key_esc = true;
                    } else if b == '"' {
                        break;
                    }
                    i += 1;
                }
                if i >= bytes.len() {
                    return None;
                }
                let end = i;
                i += 1;
                if &obj[start..end] == key {
                    let rest = obj[i..].trim_start();
                    if let Some(val_start) = rest.strip_prefix(':') {
                        return Some(val_start.trim_start());
                    }
                }
                continue;
            }
            '"' => in_string = true,
            _ => {}
        }
        i += 1;
    }
    None
}

pub(crate) fn json_string_field(obj: &str, key: &str) -> Option<String> {
    let val = find_json_field_value(obj, key)?;
    let rest = val.strip_prefix('"')?;
    let mut out = String::new();
    let mut escaped = false;
    for ch in rest.chars() {
        if escaped {
            out.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

fn json_number_token<'a>(obj: &'a str, key: &str) -> Option<&'a str> {
    let val = find_json_field_value(obj, key)?;
    let end = val
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | 'e' | 'E')))
        .unwrap_or(val.len());
    (end > 0).then_some(&val[..end])
}

pub(crate) fn json_i64_field(obj: &str, key: &str) -> Option<i64> {
    json_number_token(obj, key)?.parse::<i64>().ok()
}

fn json_f64_field(obj: &str, key: &str) -> Option<f64> {
    json_number_token(obj, key)?.parse::<f64>().ok()
}

fn json_bool_field(obj: &str, key: &str) -> Option<bool> {
    let val = find_json_field_value(obj, key)?;
    if val.starts_with("true") {
        Some(true)
    } else if val.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: (f32, f32), b: (f32, f32)) {
        assert!(
            (a.0 - b.0).abs() < 1e-4 && (a.1 - b.1).abs() < 1e-4,
            "expected {b:?}, got {a:?}"
        );
    }

    #[test]
    fn maps_dual_side_by_side_monitors_accurately() {
        let layout = MonitorLayout::from_rects(vec![
            MonitorRect {
                name: "HDMI-A-1".into(),
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            MonitorRect {
                name: "DP-1".into(),
                x: 1920,
                y: 0,
                width: 1920,
                height: 1080,
            },
        ]);
        approx(layout.map_uv("HDMI-A-1", 0.0, 0.0), (0.0, 0.0));
        approx(layout.map_uv("HDMI-A-1", 0.5, 0.5), (0.25, 0.5));
        approx(layout.map_uv("HDMI-A-1", 1.0, 1.0), (0.5, 1.0));
        approx(layout.map_uv("DP-1", 0.0, 0.0), (0.5, 0.0));
        approx(layout.map_uv("DP-1", 0.5, 0.5), (0.75, 0.5));
        approx(layout.map_uv("DP-1", 1.0, 1.0), (1.0, 1.0));
    }

    #[test]
    fn maps_negative_and_stacked_monitors_and_falls_back_cleanly() {
        let layout = MonitorLayout::from_rects(vec![
            MonitorRect {
                name: "DP-1".into(),
                x: -1920,
                y: 0,
                width: 1920,
                height: 1080,
            },
            MonitorRect {
                name: "HDMI-A-1".into(),
                x: 0,
                y: 540,
                width: 2560,
                height: 1440,
            },
        ]);
        // Total extent: x=[-1920..2560] => 4480, y=[0..1980] => 1980
        approx(
            layout.map_uv("DP-1", 0.5, 0.5),
            (960.0 / 4480.0, 540.0 / 1980.0),
        );
        approx(
            layout.map_uv("HDMI-A-1", 0.5, 0.5),
            ((1920.0 + 1280.0) / 4480.0, (540.0 + 720.0) / 1980.0),
        );
        // Unknown monitor falls back to raw clamped coordinates.
        approx(layout.map_uv("UNKNOWN-1", 0.3, 0.7), (0.3, 0.7));
    }

    #[test]
    fn parses_kscreen_doctor_output_with_ansi_codes() {
        let sample = "\
\x1b[0;32mOutput: 1 DP-1 0a7c8ee8\x1b[0m
\t\x1b[0;32menabled\x1b[0m
\tconnected
\tGeometry: 1920,0 1920x1080
\tScale: 1
Output: 2 HDMI-A-1 c4277e8a
\tenabled
\tconnected
\tGeometry: 0,0 1920x1080
Output: 3 DP-2 deadbeef
\tdisabled
\tGeometry: 0,0 800x600
";
        let layout = parse_kscreen_output(sample);
        assert_eq!(layout.monitors().len(), 2);
        assert_eq!(
            layout.monitors()[0],
            MonitorRect {
                name: "DP-1".into(),
                x: 1920,
                y: 0,
                width: 1920,
                height: 1080,
            }
        );
        assert_eq!(
            layout.monitors()[1],
            MonitorRect {
                name: "HDMI-A-1".into(),
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            }
        );
    }

    #[test]
    fn parses_xrandr_listmonitors_output() {
        let sample = "\
Monitors: 2
 0: +*HDMI-A-1 1920/477x1080/268+0+0  HDMI-A-1
 1: +DP-1 1920/527x1080/296+1920+0  DP-1
";
        let layout = parse_xrandr_listmonitors(sample);
        assert_eq!(layout.monitors().len(), 2);
        assert_eq!(layout.monitors()[0].name, "HDMI-A-1");
        assert_eq!(layout.monitors()[1].x, 1920);
    }

    #[test]
    fn parses_hyprland_monitors_json_with_scale_and_rotation() {
        let sample = r#"[
            {"id":0,"name":"HDMI-A-1","x":0,"y":0,"width":1920,"height":1080,"scale":1.0,"transform":0,"disabled":false,"focused":true},
            {"id":1,"name":"DP-1","x":1920,"y":0,"width":2560,"height":1440,"scale":1.333333,"transform":1,"disabled":false},
            {"id":2,"name":"DP-2","x":0,"y":0,"width":800,"height":600,"scale":1.0,"transform":0,"disabled":true}
        ]"#;
        let layout = parse_hyprland_monitors_json(sample);
        assert_eq!(layout.monitors().len(), 2);
        assert_eq!(layout.monitors()[0].width, 1920);
        // Rotated 90 deg (`transform: 1`) swaps logical width and height:
        assert_eq!(layout.monitors()[1].width, 1080);
        assert_eq!(layout.monitors()[1].height, 1920);
    }

    #[test]
    fn find_json_field_value_handles_truncated_key_without_panic() {
        assert_eq!(find_json_field_value(r#"{"name"#, "name"), None);
        assert_eq!(find_json_field_value(r#"{"name\"#, "name"), None);
        assert_eq!(find_json_field_value(r#"{"id":0,"name"#, "name"), None);
    }
}

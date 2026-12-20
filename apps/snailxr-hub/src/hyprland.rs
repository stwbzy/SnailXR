//! Hyprland: it has no protocol to say where a window goes, and it blurs the whole rectangle of
//! a see-through one, so the empty border of the panel shows as a frosted block. Here the panel
//! is a plain window (no border, no shadow of its own) and `hyprctl` puts it under the bar.

use std::process::{Command, Stdio};
use std::time::Duration;

/// Whether this session is Hyprland.
pub fn active() -> bool {
    std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some()
}

fn hyprctl(args: &[&str]) -> Option<String> {
    let out = Command::new("hyprctl")
        .args(args)
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// What the bars reserve of the monitor `name`, as the free part of it: x, y, width, height in
/// logical pixels. `at` and `size` are the monitor's, logical.
pub fn free_area(name: &str, at: (f32, f32), size: (f32, f32)) -> Option<[i32; 4]> {
    let text = hyprctl(&["monitors", "-j"])?;
    let from = text.find(&format!("\"name\": \"{name}\""))?;
    let rest = &text[from..];
    let reserved = rest.find("\"reserved\": [")? + "\"reserved\": [".len();
    let end = rest[reserved..].find(']')?;
    let [left, top, right, bottom]: [f32; 4] = rest[reserved..reserved + end]
        .split(',')
        .map(|v| v.trim().parse().ok())
        .collect::<Option<Vec<f32>>>()?
        .try_into()
        .ok()?;
    let area = [
        at.0 + left,
        at.1 + top,
        size.0 - left - right,
        size.1 - top - bottom,
    ];
    (area[2] > 0.0 && area[3] > 0.0).then(|| area.map(|v| v.round() as i32))
}

/// Moves this app's window to `(x, y)` as soon as Hyprland has it.
pub fn place(x: i32, y: i32) {
    let pid = std::process::id();
    std::thread::spawn(move || {
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(50));
            let Some(clients) = hyprctl(&["clients", "-j"]) else {
                return;
            };
            if clients.contains(&format!("\"pid\": {pid},")) {
                let _ = hyprctl(&[
                    "dispatch",
                    &format!("hl.dsp.window.move({{ x = {x}, y = {y}, window = \"pid:{pid}\" }})"),
                ]);
                return;
            }
        }
    });
}

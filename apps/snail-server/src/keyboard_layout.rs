//! Applies the headset's keyboard layout to the virtual keyboard (RFC-0009
//! §2.1).
//!
//! The headset only sends key positions; the desktop decides which character
//! each one types. So when the keycaps show another layout, the desktop has to
//! use it too — for the SnailXR device only, never the physical keyboards.
//! Only Hyprland is supported; elsewhere the desktop's own layout stays.

use std::process::Command;
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread;

use snail_protocol::HostKeyboardLayout;

/// Hyprland's name for the `SnailXR Virtual Keyboard` uinput device.
const DEVICE: &str = "snailxr-virtual-keyboard";

struct LayoutWorker {
    pending: Mutex<Option<HostKeyboardLayout>>,
    wake: Condvar,
}

fn worker() -> &'static LayoutWorker {
    static WORKER: OnceLock<LayoutWorker> = OnceLock::new();
    WORKER.get_or_init(|| {
        let state = LayoutWorker {
            pending: Mutex::new(None),
            wake: Condvar::new(),
        };
        // Spawn a single serialized worker so rapid layout toggles never race
        // or apply out of order.
        if let Err(error) = thread::Builder::new()
            .name("snailxr-kb-layout".into())
            .spawn(worker_loop)
        {
            eprintln!("snail-server: keyboard layout thread failed: {error}");
        }
        state
    })
}

fn worker_loop() {
    let w = worker();
    loop {
        let layout = {
            let mut guard = w.pending.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(layout) = guard.take() {
                    break layout;
                }
                guard = w.wake.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
        };
        let name = layout.xkb_name();
        match apply_hyprland(name) {
            Ok(()) => eprintln!("snail-server: virtual keyboard layout {name}"),
            Err(error) => {
                eprintln!("snail-server: virtual keyboard layout {name} not applied: {error}")
            }
        }
    }
}

/// Applies `layout` on a serialized helper thread so `hyprctl` never stalls the
/// session and rapid toggles always converge to the latest layout.
pub(crate) fn apply(layout: HostKeyboardLayout) {
    let w = worker();
    *w.pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(layout);
    w.wake.notify_one();
}

/// Lua configs (Hyprland ≥ 0.55) take `eval`; hyprlang configs take `keyword`.
fn apply_hyprland(layout: &str) -> Result<(), String> {
    let lua =
        format!(r#"hl.device({{ name = "{DEVICE}", kb_layout = "{layout}", kb_variant = "" }})"#);
    let Err(eval_error) = hyprctl(&["eval", &lua]) else {
        return Ok(());
    };
    let key = format!("device[{DEVICE}]:kb_layout");
    hyprctl(&["keyword", &key, layout])
        .map_err(|keyword_error| format!("eval: {eval_error}; keyword: {keyword_error}"))
}

fn hyprctl(args: &[&str]) -> Result<(), String> {
    let mut command = Command::new("hyprctl");
    // A server started outside the session's environment still finds it.
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none() {
        command.args(["--instance", "0"]);
    }
    let output = command.args(args).output().map_err(|e| e.to_string())?;
    let reply = String::from_utf8_lossy(&output.stdout);
    // hyprctl can exit 0 and still report an error in its reply.
    if output.status.success() && reply.trim() == "ok" {
        Ok(())
    } else {
        Err(reply.trim().to_owned())
    }
}

//! Host VR notification aggregator (`OVERLAY_EX_V1`).
//!
//! Listens on two standard Linux VR notification sources without blocking:
//! 1. XSOverlay-compatible UDP JSON datagrams on `127.0.0.1:42069` (also used by
//!    SlimeVR, VRCX, and third-party VR notification bridges).
//! 2. `dbus-monitor --session` on `org.freedesktop.Notifications.Notify` for
//!    desktop toast notifications (Discord, Telegram, system alerts).

use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::net::UdpSocket;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use snail_protocol::{MAX_NOTIFY_APP_BYTES, MAX_NOTIFY_BODY_BYTES, MAX_NOTIFY_TITLE_BYTES};

use crate::host_telemetry::truncate_utf8;

pub const XSOVERLAY_NOTIFY_ADDR: &str = "127.0.0.1:42069";
const MAX_QUEUED_NOTIFICATIONS: usize = 16;
const DEFAULT_TIMEOUT_MS: u16 = 4500;

/// One owned notification ready to transmit to the Quest overlay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuedNotification {
    pub id: u32,
    pub timeout_ms: u16,
    pub urgency: u8,
    pub app_name: String,
    pub title: String,
    pub body: String,
}

fn clamp_notification(
    id: u32,
    timeout_ms: u16,
    urgency: u8,
    app_name: &str,
    title: &str,
    body: &str,
) -> QueuedNotification {
    QueuedNotification {
        id,
        timeout_ms: timeout_ms.clamp(1000, 30_000),
        urgency: urgency.min(2),
        app_name: truncate_utf8(app_name.trim(), MAX_NOTIFY_APP_BYTES),
        title: truncate_utf8(title.trim(), MAX_NOTIFY_TITLE_BYTES),
        body: truncate_utf8(body.trim(), MAX_NOTIFY_BODY_BYTES),
    }
}

/// Extracts a quoted JSON string value for `"key": "..."`, handling basic escapes.
fn extract_json_string(raw: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let idx = raw.find(&needle)?;
    let rest = raw[idx + needle.len()..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let mut chars = rest.chars();
    if chars.next()? != '"' {
        return None;
    }
    let mut out = String::new();
    let mut escaped = false;
    for ch in chars {
        if escaped {
            match ch {
                'n' => out.push('\n'),
                'r' => out.push(' '),
                't' => out.push(' '),
                '"' | '\\' | '/' => out.push(ch),
                other => out.push(other),
            }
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

/// Extracts a JSON numeric value for `"key": 123.4`.
fn extract_json_number(raw: &str, key: &str) -> Option<f32> {
    let needle = format!("\"{key}\"");
    let idx = raw.find(&needle)?;
    let rest = raw[idx + needle.len()..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let num_end = rest
        .find(|c: char| !c.is_ascii_digit() && c != '.' && c != '-')
        .unwrap_or(rest.len());
    rest[..num_end].parse::<f32>().ok()
}

/// Parses XSOverlay / VRCX / SlimeVR UDP JSON notification payloads.
pub(crate) fn parse_xsoverlay_json(raw: &str) -> Option<(String, String, String, u16)> {
    let title = extract_json_string(raw, "title").unwrap_or_default();
    let body = extract_json_string(raw, "content")
        .or_else(|| extract_json_string(raw, "body"))
        .unwrap_or_default();
    if title.trim().is_empty() && body.trim().is_empty() {
        return None;
    }
    let app = extract_json_string(raw, "sourceApp").unwrap_or_else(|| "XSOverlay".to_owned());
    let timeout_ms = extract_json_number(raw, "timeout").map_or(DEFAULT_TIMEOUT_MS, |val| {
        if val <= 60.0 {
            (val * 1000.0).round().clamp(1000.0, 30_000.0) as u16
        } else {
            val.round().clamp(1000.0, 30_000.0) as u16
        }
    });
    Some((app, title, body, timeout_ms))
}

/// Stateful parser for `dbus-monitor --session "interface='org.freedesktop.Notifications',member='Notify'"`.
#[derive(Default)]
pub(crate) struct DbusNotifyParser {
    in_notify: bool,
    strings: Vec<String>,
    open_string: Option<String>,
    container_depth: usize,
    expect_urgency_byte: bool,
    urgency: u8,
    timeout_ms: i32,
}

impl DbusNotifyParser {
    fn push_string(&mut self, val: String) {
        if val == "urgency" && self.container_depth > 0 {
            self.expect_urgency_byte = true;
        } else {
            self.expect_urgency_byte = false;
            // Collect top-level string args in Notify order:
            // [0]=app_name, [1]=app_icon, [2]=summary, [3]=body
            if self.container_depth == 0 && self.strings.len() < 4 {
                self.strings.push(val);
            }
        }
    }

    /// Feeds one line of `dbus-monitor` stdout; returns `Some(...)` once a `Notify` call finishes.
    pub(crate) fn feed_line(&mut self, line: &str) -> Option<(String, String, String, u16, u8)> {
        let raw_line = line.trim_end_matches(['\r', '\n']);
        let trimmed = raw_line.trim();
        if trimmed.starts_with("method call ") && trimmed.contains("member=Notify") {
            let done = self.finish();
            self.in_notify = true;
            self.strings.clear();
            self.open_string = None;
            self.container_depth = 0;
            self.expect_urgency_byte = false;
            self.urgency = 1;
            self.timeout_ms = i32::from(DEFAULT_TIMEOUT_MS);
            return done;
        }
        if !self.in_notify {
            return None;
        }
        if let Some(mut buf) = self.open_string.take() {
            buf.push('\n');
            if let Some(tail) = raw_line.strip_suffix('"') {
                buf.push_str(tail);
                self.push_string(buf);
            } else {
                buf.push_str(raw_line);
                self.open_string = Some(buf);
            }
            return None;
        }
        if trimmed.starts_with("method return ")
            || trimmed.starts_with("signal ")
            || trimmed.starts_with("error ")
        {
            return self.finish();
        }
        if (trimmed.starts_with("array [") || trimmed.contains(" array ["))
            && !trimmed.ends_with(']')
        {
            self.container_depth += 1;
            return None;
        }
        if trimmed == "]" {
            self.container_depth = self.container_depth.saturating_sub(1);
            return None;
        }
        if trimmed.starts_with("dict entry(") && !trimmed.ends_with(')') {
            self.container_depth += 1;
            return None;
        }
        if trimmed == ")" {
            self.container_depth = self.container_depth.saturating_sub(1);
            return None;
        }
        if (trimmed.starts_with("struct {") || trimmed.contains(" struct {"))
            && !trimmed.ends_with('}')
        {
            self.container_depth += 1;
            return None;
        }
        if trimmed == "}" {
            self.container_depth = self.container_depth.saturating_sub(1);
            return None;
        }
        if let Some(rest) = raw_line.trim_start().strip_prefix("string \"") {
            if let Some(val) = rest.strip_suffix('"') {
                self.push_string(val.to_owned());
            } else {
                self.open_string = Some(rest.to_owned());
            }
            return None;
        }
        if self.expect_urgency_byte {
            if let Some(pos) = trimmed.find("byte ") {
                if let Ok(u) = trimmed[pos + 5..].trim().parse::<u8>() {
                    self.urgency = u.min(2);
                }
                self.expect_urgency_byte = false;
                return None;
            }
        }
        if self.container_depth == 0 {
            if let Some(t_str) = trimmed.strip_prefix("int32 ") {
                if let Ok(ms) = t_str.trim().parse::<i32>() {
                    self.timeout_ms = ms;
                }
                return self.finish();
            }
        }
        None
    }

    pub(crate) fn finish(&mut self) -> Option<(String, String, String, u16, u8)> {
        if !self.in_notify {
            return None;
        }
        self.in_notify = false;
        if let Some(buf) = self.open_string.take() {
            self.push_string(buf);
        }
        self.container_depth = 0;
        let app = self.strings.first().cloned().unwrap_or_default();
        let title = self.strings.get(2).cloned().unwrap_or_default();
        let body = self.strings.get(3).cloned().unwrap_or_default();
        if title.trim().is_empty() && body.trim().is_empty() {
            return None;
        }
        let timeout_ms = if self.timeout_ms <= 0 {
            DEFAULT_TIMEOUT_MS
        } else {
            self.timeout_ms.clamp(1000, 30_000) as u16
        };
        Some((app, title, body, timeout_ms, self.urgency))
    }
}

/// Nonblocking background notification listener for VR sessions.
pub struct NotificationService {
    stop: Arc<AtomicBool>,
    next_id: Arc<AtomicU32>,
    queue: Arc<Mutex<VecDeque<QueuedNotification>>>,
    dbus_child: Arc<Mutex<Option<Child>>>,
    udp_thread: Option<JoinHandle<()>>,
    dbus_thread: Option<JoinHandle<()>>,
}

impl NotificationService {
    /// Starts UDP (`127.0.0.1:42069`) and `dbus-monitor` listeners (best-effort if unavailable).
    pub fn start() -> Arc<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let next_id = Arc::new(AtomicU32::new(1));
        let queue = Arc::new(Mutex::new(VecDeque::with_capacity(
            MAX_QUEUED_NOTIFICATIONS,
        )));
        let dbus_child = Arc::new(Mutex::new(None));

        let udp_stop = Arc::clone(&stop);
        let udp_id = Arc::clone(&next_id);
        let udp_q = Arc::clone(&queue);
        let udp_thread = thread::Builder::new()
            .name("snailxr-notify-udp".into())
            .spawn(move || run_udp_listener(udp_stop, udp_id, udp_q))
            .ok();

        let dbus_stop = Arc::clone(&stop);
        let dbus_id = Arc::clone(&next_id);
        let dbus_q = Arc::clone(&queue);
        let dbus_holder = Arc::clone(&dbus_child);
        let dbus_thread = thread::Builder::new()
            .name("snailxr-notify-dbus".into())
            .spawn(move || run_dbus_listener(dbus_stop, dbus_id, dbus_q, dbus_holder))
            .ok();

        Arc::new(Self {
            stop,
            next_id,
            queue,
            dbus_child,
            udp_thread,
            dbus_thread,
        })
    }

    /// Pops the oldest queued notification, if any.
    pub fn pop_pending(&self) -> Option<QueuedNotification> {
        self.queue.lock().ok()?.pop_front()
    }

    /// Enqueues a synthetic notification (used by tests).
    pub fn push_notification(
        &self,
        timeout_ms: u16,
        urgency: u8,
        app: &str,
        title: &str,
        body: &str,
    ) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        push_to_queue(
            &self.queue,
            clamp_notification(id, timeout_ms, urgency, app, title, body),
        );
    }
}

impl Drop for NotificationService {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Ok(mut guard) = self.dbus_child.lock() {
            if let Some(ref mut child) = *guard {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        if let Some(h) = self.udp_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.dbus_thread.take() {
            let _ = h.join();
        }
    }
}

fn push_to_queue(queue: &Mutex<VecDeque<QueuedNotification>>, item: QueuedNotification) {
    if let Ok(mut q) = queue.lock() {
        while q.len() >= MAX_QUEUED_NOTIFICATIONS {
            q.pop_front();
        }
        q.push_back(item);
    }
}

fn run_udp_listener(
    stop: Arc<AtomicBool>,
    next_id: Arc<AtomicU32>,
    queue: Arc<Mutex<VecDeque<QueuedNotification>>>,
) {
    let Ok(socket) = UdpSocket::bind(XSOVERLAY_NOTIFY_ADDR) else {
        return;
    };
    let _ = socket.set_read_timeout(Some(Duration::from_millis(200)));
    let mut buf = [0_u8; 4096];
    while !stop.load(Ordering::Acquire) {
        if let Ok((n, _)) = socket.recv_from(&mut buf) {
            if let Ok(raw) = std::str::from_utf8(&buf[..n]) {
                if let Some((app, title, body, timeout_ms)) = parse_xsoverlay_json(raw) {
                    let id = next_id.fetch_add(1, Ordering::Relaxed);
                    push_to_queue(
                        &queue,
                        clamp_notification(id, timeout_ms, 1, &app, &title, &body),
                    );
                }
            }
        }
    }
}

fn run_dbus_listener(
    stop: Arc<AtomicBool>,
    next_id: Arc<AtomicU32>,
    queue: Arc<Mutex<VecDeque<QueuedNotification>>>,
    child_holder: Arc<Mutex<Option<Child>>>,
) {
    let Ok(mut child) = Command::new("dbus-monitor")
        .args([
            "--session",
            "interface='org.freedesktop.Notifications',member='Notify'",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        return;
    };
    if let Ok(mut guard) = child_holder.lock() {
        *guard = Some(child);
        if stop.load(Ordering::Acquire) {
            if let Some(mut c) = guard.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
            return;
        }
    } else {
        let _ = child.kill();
        let _ = child.wait();
        return;
    }
    let mut reader = BufReader::new(stdout);
    let mut parser = DbusNotifyParser::default();
    let mut line = String::new();
    while !stop.load(Ordering::Acquire) {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                if let Some((app, title, body, timeout_ms, urgency)) = parser.feed_line(&line) {
                    let id = next_id.fetch_add(1, Ordering::Relaxed);
                    push_to_queue(
                        &queue,
                        clamp_notification(id, timeout_ms, urgency, &app, &title, &body),
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_xsoverlay_json_payload() {
        let json = r#"{"messageType":1,"title":"Discord","content":"Nuevo mensaje \"hola\"","sourceApp":"Discord","timeout":4.5}"#;
        let parsed = parse_xsoverlay_json(json).unwrap();
        assert_eq!(parsed.0, "Discord");
        assert_eq!(parsed.1, "Discord");
        assert_eq!(parsed.2, "Nuevo mensaje \"hola\"");
        assert_eq!(parsed.3, 4500);
    }

    #[test]
    fn parses_dbus_notify_block() {
        let lines = [
            "method call time=1.0 sender=:1.42 -> destination=:1.5 serial=7 path=/org/freedesktop/Notifications; interface=org.freedesktop.Notifications; member=Notify",
            "   string \"Discord\"",
            "   uint32 0",
            "   string \"discord-icon\"",
            "   string \"Alex\"",
            "   string \"Entras a VRC?\"",
            "   array [",
            "   ]",
            "   array [",
            "      dict entry(",
            "         string \"urgency\"",
            "         variant             byte 2",
            "      )",
            "   ]",
            "   int32 5000",
            "method return time=1.1 sender=:1.5 -> destination=:1.42",
        ];
        let mut parser = DbusNotifyParser::default();
        let mut emitted = None;
        for line in lines {
            if let Some(ev) = parser.feed_line(line) {
                emitted = Some(ev);
            }
        }
        assert_eq!(
            emitted.unwrap(),
            (
                "Discord".to_owned(),
                "Alex".to_owned(),
                "Entras a VRC?".to_owned(),
                5000,
                2
            )
        );
    }

    #[test]
    fn emits_single_dbus_notify_immediately_on_final_int32() {
        let lines = [
            "method call time=1.0 sender=:1.42 -> destination=:1.5 serial=7 path=/org/freedesktop/Notifications; interface=org.freedesktop.Notifications; member=Notify",
            "   string \"Telegram\"",
            "   uint32 0",
            "   string \"telegram\"",
            "   string \"Sam\"",
            "   string \"Listo para jugar?\"",
            "   array [",
            "   ]",
            "   array [",
            "      dict entry(",
            "         string \"value\"",
            "         variant             int32 42",
            "      )",
            "      dict entry(",
            "         string \"urgency\"",
            "         variant             byte 1",
            "      )",
            "   ]",
            "   int32 -1",
        ];
        let mut parser = DbusNotifyParser::default();
        let mut emitted = None;
        for (idx, line) in lines.iter().enumerate() {
            let ev = parser.feed_line(line);
            if idx + 1 < lines.len() {
                assert!(ev.is_none(), "unexpected early emission at line {idx}");
            } else {
                emitted = ev;
            }
        }
        assert_eq!(
            emitted.unwrap(),
            (
                "Telegram".to_owned(),
                "Sam".to_owned(),
                "Listo para jugar?".to_owned(),
                DEFAULT_TIMEOUT_MS,
                1
            )
        );
    }

    #[test]
    fn parses_dbus_notify_with_multiline_body() {
        let lines = [
            "method call time=2.0 sender=:1.42 -> destination=:1.5 serial=8 path=/org/freedesktop/Notifications; interface=org.freedesktop.Notifications; member=Notify\n",
            "   string \"Discord\"\n",
            "   uint32 0\n",
            "   string \"discord-icon\"\n",
            "   string \"Alex\"\n",
            "   string \"Linea 1\n",
            "Linea 2\n",
            "Linea 3\"\n",
            "   array [\n",
            "   ]\n",
            "   array [\n",
            "      dict entry(\n",
            "         string \"urgency\"\n",
            "         variant             byte 2\n",
            "      )\n",
            "   ]\n",
            "   int32 6000\n",
        ];
        let mut parser = DbusNotifyParser::default();
        let mut emitted = None;
        for line in lines {
            if let Some(ev) = parser.feed_line(line) {
                emitted = Some(ev);
            }
        }
        assert_eq!(
            emitted.unwrap(),
            (
                "Discord".to_owned(),
                "Alex".to_owned(),
                "Linea 1\nLinea 2\nLinea 3".to_owned(),
                6000,
                2
            )
        );
    }

    #[test]
    fn queue_bounds_and_truncation_hold() {
        let clamped = clamp_notification(
            9,
            500,
            9,
            &"A".repeat(100),
            &"T".repeat(120),
            &"B".repeat(250),
        );
        assert_eq!(clamped.timeout_ms, 1000);
        assert_eq!(clamped.urgency, 2);
        assert_eq!(clamped.app_name.len(), MAX_NOTIFY_APP_BYTES);
        assert_eq!(clamped.title.len(), MAX_NOTIFY_TITLE_BYTES);
        assert_eq!(clamped.body.len(), MAX_NOTIFY_BODY_BYTES);
    }
}

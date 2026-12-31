//! Host VR notification aggregator (`OVERLAY_EX_V1`).
//!
//! Listens on two standard Linux VR notification sources without blocking:
//! 1. XSOverlay-compatible UDP JSON datagrams on `127.0.0.1:42069` (also used by
//!    SlimeVR, VRCX, and third-party VR notification bridges).
//! 2. `dbus-monitor --session` on `org.freedesktop.Notifications.Notify` for
//!    desktop toast notifications (Discord, Telegram, system alerts).
//!
//! While no headset is connected they are only counted, with the last few kept:
//! coming back shows a summary and those, not everything that happened.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::net::UdpSocket;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use snail_protocol::{MAX_NOTIFY_APP_BYTES, MAX_NOTIFY_BODY_BYTES, MAX_NOTIFY_TITLE_BYTES};

use crate::host_telemetry::truncate_utf8;

pub const XSOVERLAY_NOTIFY_ADDR: &str = "127.0.0.1:42069";
const MAX_QUEUED_NOTIFICATIONS: usize = 16;
/// The most that are shown one by one when a headset comes back.
const MAX_MISSED_SHOWN: usize = 5;
/// Apps counted apart while away; the rest only add to the total.
const MAX_MISSED_APPS: usize = 32;
/// Apps named in the summary.
const SUMMARY_APPS: usize = 3;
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

/// A notification as an app sent it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ParsedNotification {
    app: String,
    title: String,
    body: String,
    timeout_ms: u16,
    urgency: u8,
    /// It rewrites one already on screen (a download's progress, a song).
    update: bool,
}

/// What arrived while no headset was connected.
#[derive(Default)]
struct Missed {
    total: usize,
    by_app: Vec<(String, usize)>,
    /// The newest ones, oldest first.
    recent: VecDeque<QueuedNotification>,
}

impl Missed {
    fn add(&mut self, item: QueuedNotification, update: bool) {
        if update {
            let same_app = |old: &&mut QueuedNotification| old.app_name == item.app_name;
            if let Some(old) = self.recent.iter_mut().rev().find(same_app) {
                *old = item;
                return;
            }
        }
        self.total = self.total.saturating_add(1);
        if let Some((_, count)) = self
            .by_app
            .iter_mut()
            .find(|(app, _)| *app == item.app_name)
        {
            *count = count.saturating_add(1);
        } else if self.by_app.len() < MAX_MISSED_APPS && !item.app_name.is_empty() {
            self.by_app.push((item.app_name.clone(), 1));
        }
        while self.recent.len() >= MAX_MISSED_SHOWN {
            self.recent.pop_front();
        }
        self.recent.push_back(item);
    }

    /// The notification that stands for all of them, when there are too many
    /// to show one by one.
    fn summary(&mut self, id: u32, unread: &str) -> Option<QueuedNotification> {
        if self.total <= MAX_MISSED_SHOWN {
            return None;
        }
        let title = unread.replace("{}", &self.total.to_string());
        // Stable: apps with as many keep the order they came in.
        self.by_app
            .sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        let apps: Vec<String> = self
            .by_app
            .iter()
            .take(SUMMARY_APPS)
            .map(|(app, count)| format!("{app}: {count}"))
            .collect();
        Some(clamp_notification(
            id,
            DEFAULT_TIMEOUT_MS,
            1,
            "SnailXR",
            &title,
            &apps.join(" · "),
        ))
    }
}

/// Where notifications wait: to be sent, or for a headset to come back.
#[derive(Default)]
struct Inbox {
    connected: bool,
    pending: VecDeque<QueuedNotification>,
    missed: Missed,
    last_id: u32,
}

impl Inbox {
    fn next_id(&mut self) -> u32 {
        self.last_id = self.last_id.wrapping_add(1).max(1);
        self.last_id
    }

    fn add(&mut self, new: &ParsedNotification) {
        let id = self.next_id();
        let item = clamp_notification(
            id,
            new.timeout_ms,
            new.urgency,
            &new.app,
            &new.title,
            &new.body,
        );
        if !self.connected {
            self.missed.add(item, new.update);
            return;
        }
        while self.pending.len() >= MAX_QUEUED_NOTIFICATIONS {
            self.pending.pop_front();
        }
        self.pending.push_back(item);
    }

    fn connect(&mut self, unread: &str) {
        self.connected = true;
        let mut missed = std::mem::take(&mut self.missed);
        let id = self.next_id();
        self.pending.extend(missed.summary(id, unread));
        self.pending.extend(missed.recent);
    }

    fn disconnect(&mut self) {
        self.connected = false;
        for item in std::mem::take(&mut self.pending) {
            self.missed.add(item, false);
        }
    }
}

/// How many notifications were missed, by the language of the locale; the first is for the others.
/// Those of the headset menu, whose texts this program does not carry.
const UNREAD: &[(&str, &str)] = &[
    ("en", "You have {} unread notifications."),
    ("es", "Tienes {} notificaciones sin leer."),
    ("af", "Jy het {} ongeleesde kennisgewings."),
    ("bg", "Имаш {} непрочетени известия."),
    ("ca", "Tens {} notificacions sense llegir."),
    ("cs", "Nepřečtená oznámení: {}."),
    ("da", "Du har {} ulæste notifikationer."),
    ("de", "Du hast {} ungelesene Benachrichtigungen."),
    ("el", "Έχεις {} μη αναγνωσμένες ειδοποιήσεις."),
    ("et", "Sul on {} lugemata teavitust."),
    ("fi", "Sinulla on {} lukematonta ilmoitusta."),
    ("fil", "May {} kang hindi nababasang notification."),
    ("fr", "Vous avez {} notifications non lues."),
    ("hr", "Nepročitane obavijesti: {}."),
    ("hu", "{} olvasatlan értesítésed van."),
    ("id", "Ada {} notifikasi yang belum dibaca."),
    ("it", "Hai {} notifiche non lette."),
    ("ja", "未読の通知が{}件あります。"),
    ("ko", "읽지 않은 알림이 {}개 있습니다."),
    ("lt", "Neskaityti pranešimai: {}."),
    ("lv", "Nelasīti paziņojumi: {}."),
    ("ms", "Ada {} pemberitahuan belum dibaca."),
    ("nb", "Du har {} uleste varsler."),
    ("nl", "Je hebt {} ongelezen meldingen."),
    ("pl", "Nieprzeczytane powiadomienia: {}."),
    ("pt", "Você tem {} notificações não lidas."),
    ("pt_PT", "Tem {} notificações por ler."),
    ("ro", "Notificări necitite: {}."),
    ("ru", "Непрочитанные уведомления: {}."),
    ("sk", "Neprečítané oznámenia: {}."),
    ("sv", "Du har {} olästa aviseringar."),
    ("tr", "{} okunmamış bildirimin var."),
    ("uk", "Непрочитані сповіщення: {}."),
    ("vi", "Bạn có {} thông báo chưa đọc."),
    ("zh", "有 {} 条未读通知。"),
    ("zh_TW", "有 {} 則未讀通知。"),
];

/// The summary of what was missed, in the language of this PC by its locale: notifications come in
/// it too.
fn unread_text(var: impl Fn(&str) -> Option<String>) -> &'static str {
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(var)
        .find(|value| !value.is_empty())
        .unwrap_or_default();
    let locale = locale.split(['.', '@']).next().unwrap_or_default();
    let language = match locale.split('_').next().unwrap_or_default() {
        "nn" | "no" => "nb",
        "tl" => "fil",
        "zh" if matches!(locale, "zh_TW" | "zh_HK" | "zh_MO") => "zh_TW",
        "pt" if locale == "pt_PT" => "pt_PT",
        language => language,
    };
    let text = UNREAD.iter().find(|(code, _)| *code == language);
    text.unwrap_or(&UNREAD[0]).1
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
pub(crate) fn parse_xsoverlay_json(raw: &str) -> Option<ParsedNotification> {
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
    Some(ParsedNotification {
        app,
        title,
        body,
        timeout_ms,
        urgency: 1,
        update: false,
    })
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
    update: bool,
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
    pub(crate) fn feed_line(&mut self, line: &str) -> Option<ParsedNotification> {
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
            self.update = false;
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
            // `replaces_id`, the only top-level uint32.
            if let Some(id) = trimmed.strip_prefix("uint32 ") {
                self.update = id.trim() != "0";
                return None;
            }
            if let Some(t_str) = trimmed.strip_prefix("int32 ") {
                if let Ok(ms) = t_str.trim().parse::<i32>() {
                    self.timeout_ms = ms;
                }
                return self.finish();
            }
        }
        None
    }

    pub(crate) fn finish(&mut self) -> Option<ParsedNotification> {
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
        Some(ParsedNotification {
            app,
            title,
            body,
            timeout_ms,
            urgency: self.urgency,
            update: self.update,
        })
    }
}

/// Nonblocking background notification listener for VR sessions.
pub struct NotificationService {
    stop: Arc<AtomicBool>,
    inbox: Arc<Mutex<Inbox>>,
    dbus_child: Arc<Mutex<Option<Child>>>,
    udp_thread: Option<JoinHandle<()>>,
    dbus_thread: Option<JoinHandle<()>>,
}

impl NotificationService {
    /// Starts UDP (`127.0.0.1:42069`) and `dbus-monitor` listeners (best-effort if unavailable).
    pub fn start() -> Arc<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let inbox = Arc::new(Mutex::new(Inbox::default()));
        let dbus_child = Arc::new(Mutex::new(None));

        let udp_stop = Arc::clone(&stop);
        let udp_inbox = Arc::clone(&inbox);
        let udp_thread = thread::Builder::new()
            .name("snailxr-notify-udp".into())
            .spawn(move || run_udp_listener(udp_stop, udp_inbox))
            .ok();

        let dbus_stop = Arc::clone(&stop);
        let dbus_inbox = Arc::clone(&inbox);
        let dbus_holder = Arc::clone(&dbus_child);
        let dbus_thread = thread::Builder::new()
            .name("snailxr-notify-dbus".into())
            .spawn(move || run_dbus_listener(dbus_stop, dbus_inbox, dbus_holder))
            .ok();

        Arc::new(Self {
            stop,
            inbox,
            dbus_child,
            udp_thread,
            dbus_thread,
        })
    }

    /// A headset that shows notifications is connected until the guard drops.
    /// It first gets what it missed: a few, or a summary and the last few.
    #[must_use]
    pub fn headset_connected(&self) -> HeadsetPresence {
        if let Ok(mut inbox) = self.inbox.lock() {
            inbox.connect(unread_text(|name| std::env::var(name).ok()));
        }
        HeadsetPresence(Arc::clone(&self.inbox))
    }

    /// Pops the oldest queued notification, if any.
    pub fn pop_pending(&self) -> Option<QueuedNotification> {
        self.inbox.lock().ok()?.pending.pop_front()
    }
}

/// See [`NotificationService::headset_connected`].
pub struct HeadsetPresence(Arc<Mutex<Inbox>>);

impl Drop for HeadsetPresence {
    fn drop(&mut self) {
        if let Ok(mut inbox) = self.0.lock() {
            inbox.disconnect();
        }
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

fn receive(inbox: &Mutex<Inbox>, new: &ParsedNotification) {
    if let Ok(mut inbox) = inbox.lock() {
        inbox.add(new);
    }
}

fn run_udp_listener(stop: Arc<AtomicBool>, inbox: Arc<Mutex<Inbox>>) {
    let Ok(socket) = UdpSocket::bind(XSOVERLAY_NOTIFY_ADDR) else {
        return;
    };
    let _ = socket.set_read_timeout(Some(Duration::from_millis(200)));
    let mut buf = [0_u8; 4096];
    while !stop.load(Ordering::Acquire) {
        if let Ok((n, _)) = socket.recv_from(&mut buf) {
            if let Ok(raw) = std::str::from_utf8(&buf[..n]) {
                if let Some(new) = parse_xsoverlay_json(raw) {
                    receive(&inbox, &new);
                }
            }
        }
    }
}

fn run_dbus_listener(
    stop: Arc<AtomicBool>,
    inbox: Arc<Mutex<Inbox>>,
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
                if let Some(new) = parser.feed_line(&line) {
                    receive(&inbox, &new);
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
        assert_eq!(parsed.app, "Discord");
        assert_eq!(parsed.title, "Discord");
        assert_eq!(parsed.body, "Nuevo mensaje \"hola\"");
        assert_eq!(parsed.timeout_ms, 4500);
        assert!(!parsed.update);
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
            ParsedNotification {
                app: "Discord".to_owned(),
                title: "Alex".to_owned(),
                body: "Entras a VRC?".to_owned(),
                timeout_ms: 5000,
                urgency: 2,
                update: false,
            }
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
            ParsedNotification {
                app: "Telegram".to_owned(),
                title: "Sam".to_owned(),
                body: "Listo para jugar?".to_owned(),
                timeout_ms: DEFAULT_TIMEOUT_MS,
                urgency: 1,
                update: false,
            }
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
            ParsedNotification {
                app: "Discord".to_owned(),
                title: "Alex".to_owned(),
                body: "Linea 1\nLinea 2\nLinea 3".to_owned(),
                timeout_ms: 6000,
                urgency: 2,
                update: false,
            }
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

    fn from(app: &str, title: &str) -> ParsedNotification {
        ParsedNotification {
            app: app.to_owned(),
            title: title.to_owned(),
            timeout_ms: DEFAULT_TIMEOUT_MS,
            urgency: 1,
            ..ParsedNotification::default()
        }
    }

    fn titles(inbox: &mut Inbox) -> Vec<String> {
        inbox.pending.drain(..).map(|item| item.title).collect()
    }

    #[test]
    fn a_long_absence_comes_back_as_a_summary_and_the_last_five() {
        let mut inbox = Inbox::default();
        for n in 1..=60 {
            inbox.add(&from("Discord", &format!("msg {n}")));
        }
        for n in 61..=67 {
            inbox.add(&from("Telegram", &format!("msg {n}")));
        }
        inbox.connect("Tienes {} notificaciones sin leer.");
        let summary = inbox.pending.front().unwrap().clone();
        assert_eq!(summary.app_name, "SnailXR");
        assert_eq!(summary.body, "Discord: 60 · Telegram: 7");
        assert_eq!(
            titles(&mut inbox),
            [
                "Tienes 67 notificaciones sin leer.",
                "msg 63",
                "msg 64",
                "msg 65",
                "msg 66",
                "msg 67"
            ]
        );
        // From here on, one by one as they come.
        inbox.add(&from("Discord", "live"));
        assert_eq!(titles(&mut inbox), ["live"]);
        // The count starts over at every absence.
        inbox.disconnect();
        inbox.connect("Tienes {} notificaciones sin leer.");
        assert!(titles(&mut inbox).is_empty());
    }

    #[test]
    fn a_few_missed_notifications_need_no_summary() {
        let mut inbox = Inbox::default();
        inbox.connect(UNREAD[0].1);
        inbox.add(&from("Discord", "not sent yet"));
        inbox.disconnect();
        for n in 1..=4 {
            inbox.add(&from("Discord", &format!("msg {n}")));
        }
        inbox.connect(UNREAD[0].1);
        assert_eq!(
            titles(&mut inbox),
            ["not sent yet", "msg 1", "msg 2", "msg 3", "msg 4"]
        );
    }

    #[test]
    fn a_progress_bar_counts_once_while_away() {
        let mut inbox = Inbox::default();
        inbox.add(&from("Discord", "hello"));
        for percent in 0..100 {
            inbox.add(&ParsedNotification {
                update: percent > 0,
                ..from("Firefox", &format!("Downloading {percent} %"))
            });
        }
        inbox.connect(UNREAD[0].1);
        assert_eq!(titles(&mut inbox), ["hello", "Downloading 99 %"]);
    }

    #[test]
    fn replaced_notifications_are_told_apart() {
        for (id, update) in [("0", false), ("42", true)] {
            let mut parser = DbusNotifyParser::default();
            let block = format!(
                "method call time=1.0 sender=:1.42 member=Notify\n   string \"Firefox\"\n   \
                 uint32 {id}\n   string \"icon\"\n   string \"Download\"\n   string \"\"\n   \
                 int32 -1"
            );
            let parsed = block.lines().find_map(|line| parser.feed_line(line));
            assert_eq!(parsed.unwrap().update, update, "replaces_id {id}");
        }
    }

    #[test]
    fn the_summary_speaks_the_language_of_the_pc() {
        let locale = |all: &'static str, lang: &'static str| {
            unread_text(move |name| match name {
                "LC_ALL" => Some(all.to_owned()),
                "LANG" => Some(lang.to_owned()),
                _ => None,
            })
        };
        for (all, lang, start) in [
            ("", "es_MX.UTF-8", "Tienes"),
            ("en_US.UTF-8", "es_MX.UTF-8", "You"),
            ("", "et_EE.UTF-8", "Sul"),
            ("", "nn_NO.UTF-8", "Du har {} uleste"),
            ("", "pt_BR.UTF-8", "Você"),
            ("", "pt_PT@euro", "Tem"),
            ("", "zh_CN.UTF-8", "有 {} 条"),
            ("", "zh_HK.UTF-8", "有 {} 則"),
            ("", "eo", "You"),
            ("", "C", "You"),
        ] {
            assert!(locale(all, lang).starts_with(start), "{all} {lang}");
        }
        for (language, text) in UNREAD {
            assert_eq!(text.matches("{}").count(), 1, "{language}");
        }
    }
}

//! Shared state for `OVERLAY_EX_V1` (v0.15): PC telemetry, MPRIS media state,
//! VR notifications inbox/toasts, and queued outgoing media/chatbox commands.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use snail_protocol::MediaAction;

const MAX_INBOX_ITEMS: usize = 32;
const MAX_TOAST_QUEUE: usize = 8;
const MAX_OUTGOING_COMMANDS: usize = 16;

/// Live PC hardware, FPS, media, and SlimeVR FBT count from `HostTelemetry`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HostTelemetryState {
    pub cpu_percent: u8,
    pub gpu_percent: u8,
    pub vram_used_mb: u16,
    pub vram_total_mb: u16,
    pub host_fps_tenths: u16,
    pub media_flags: u8,
    pub media_volume_pct: u8,
    pub tracker_count: u8,
    pub media_title: String,
    pub media_artist: String,
    pub media_app: String,
    /// PC render + Vulkan compose p50 in 0.1 ms (`v0.24`).
    pub render_ms_tenths: Option<u16>,
    /// PC hardware encode p50 in 0.1 ms (`v0.24`).
    pub encode_ms_tenths: Option<u16>,
    /// Measured effective live video bitrate in kbps (`v0.24`).
    pub effective_bitrate_kbps: Option<u32>,
}

impl Default for HostTelemetryState {
    fn default() -> Self {
        Self {
            cpu_percent: 255,
            gpu_percent: 255,
            vram_used_mb: 0,
            vram_total_mb: 0,
            host_fps_tenths: 0,
            media_flags: 0,
            media_volume_pct: 255,
            tracker_count: 0,
            media_title: String::new(),
            media_artist: String::new(),
            media_app: String::new(),
            render_ms_tenths: None,
            encode_ms_tenths: None,
            effective_bitrate_kbps: None,
        }
    }
}

impl HostTelemetryState {
    pub(crate) fn has_media(&self) -> bool {
        self.media_flags & snail_protocol::MEDIA_FLAG_HAS_MEDIA != 0
    }

    pub(crate) fn is_playing(&self) -> bool {
        self.media_flags & snail_protocol::MEDIA_FLAG_PLAYING != 0
    }

    pub(crate) fn is_muted(&self) -> bool {
        self.media_flags & snail_protocol::MEDIA_FLAG_MUTED != 0
    }

    pub(crate) fn render_ms(&self) -> Option<f32> {
        self.render_ms_tenths.map(|v| f32::from(v) / 10.0)
    }

    pub(crate) fn encode_ms(&self) -> Option<f32> {
        self.encode_ms_tenths.map(|v| f32::from(v) / 10.0)
    }

    pub(crate) fn effective_bitrate_mbps(&self) -> Option<f32> {
        self.effective_bitrate_kbps.map(|v| v as f32 / 1_000.0)
    }
}

/// One notification received from Linux D-Bus or XSOverlay UDP.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VrNotificationItem {
    pub id: u32,
    pub timeout_ms: u16,
    pub urgency: u8,
    pub app_name: String,
    pub title: String,
    pub body: String,
    pub received_at: Instant,
}

/// Queued VRChat OSC chatbox message from Quest to PC.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingChatbox {
    pub flags: u8,
    pub text: String,
}

#[derive(Debug, Default)]
struct State {
    available: bool,
    revision: u64,
    next_local_id: u32,
    telemetry: HostTelemetryState,
    headset_battery: Option<(u8, bool)>,
    inbox: VecDeque<VrNotificationItem>,
    unread: usize,
    toast_queue: VecDeque<VrNotificationItem>,
    media_commands: VecDeque<(MediaAction, u8)>,
    chatbox_queue: VecDeque<PendingChatbox>,
}

/// Lock-free-friendly synchronized bridge between `network.rs` and the overlay UI.
#[derive(Clone, Debug, Default)]
pub(crate) struct OverlayExHandle(Arc<Mutex<State>>);

impl OverlayExHandle {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    pub(crate) fn begin_session(&self, available: bool) {
        let mut s = self.lock();
        s.available = available;
        s.telemetry = HostTelemetryState::default();
        s.media_commands.clear();
        s.chatbox_queue.clear();
        s.revision = s.revision.wrapping_add(1);
    }

    pub(crate) fn set_telemetry(&self, telemetry: HostTelemetryState) {
        let mut s = self.lock();
        if s.telemetry != telemetry {
            s.telemetry = telemetry;
            s.revision = s.revision.wrapping_add(1);
        }
    }

    pub(crate) fn push_notification(&self, mut item: VrNotificationItem) {
        let mut s = self.lock();
        if s.inbox.iter().any(|existing| existing.id == item.id) {
            loop {
                s.next_local_id = s.next_local_id.wrapping_add(1);
                if !s
                    .inbox
                    .iter()
                    .any(|existing| existing.id == s.next_local_id)
                {
                    item.id = s.next_local_id;
                    break;
                }
            }
        } else if item.id > s.next_local_id {
            s.next_local_id = item.id;
        }
        while s.inbox.len() >= MAX_INBOX_ITEMS {
            s.inbox.pop_back();
        }
        s.inbox.push_front(item.clone());
        s.unread = s.unread.saturating_add(1).min(MAX_INBOX_ITEMS);
        while s.toast_queue.len() >= MAX_TOAST_QUEUE {
            s.toast_queue.pop_front();
        }
        s.toast_queue.push_back(item);
        s.revision = s.revision.wrapping_add(1);
    }

    /// Shows a local top-center toast banner without adding an entry to the inbox.
    pub(crate) fn push_toast(&self, item: VrNotificationItem) {
        let mut s = self.lock();
        while s.toast_queue.len() >= MAX_TOAST_QUEUE {
            s.toast_queue.pop_front();
        }
        s.toast_queue.push_back(item);
        s.revision = s.revision.wrapping_add(1);
    }

    pub(crate) fn take_media_command(&self) -> Option<(MediaAction, u8)> {
        self.lock().media_commands.pop_front()
    }

    pub(crate) fn take_chatbox(&self) -> Option<PendingChatbox> {
        self.lock().chatbox_queue.pop_front()
    }

    pub(crate) fn telemetry(&self) -> HostTelemetryState {
        self.lock().telemetry.clone()
    }

    pub(crate) fn set_headset_battery(&self, battery: Option<(u8, bool)>) {
        let clamped = battery.map(|(pct, chg)| (pct.min(100), chg));
        let mut s = self.lock();
        if s.headset_battery != clamped {
            s.headset_battery = clamped;
        }
    }

    pub(crate) fn headset_battery(&self) -> Option<(u8, bool)> {
        self.lock().headset_battery
    }

    pub(crate) fn inbox(&self) -> Vec<VrNotificationItem> {
        self.lock().inbox.iter().cloned().collect()
    }

    pub(crate) fn unread_count(&self) -> usize {
        self.lock().unread
    }

    pub(crate) fn mark_inbox_read(&self) {
        let mut s = self.lock();
        if s.unread != 0 {
            s.unread = 0;
            s.revision = s.revision.wrapping_add(1);
        }
    }

    pub(crate) fn clear_inbox(&self) {
        let mut s = self.lock();
        s.inbox.clear();
        s.unread = 0;
        s.revision = s.revision.wrapping_add(1);
    }

    /// Dismisses a single notification by `id` (used when swiping a row away).
    pub(crate) fn dismiss_notification(&self, id: u32) -> bool {
        let mut s = self.lock();
        let Some(pos) = s.inbox.iter().position(|item| item.id == id) else {
            return false;
        };
        s.inbox.remove(pos);
        s.unread = s.unread.min(s.inbox.len());
        s.revision = s.revision.wrapping_add(1);
        true
    }

    pub(crate) fn take_next_toast(&self) -> Option<VrNotificationItem> {
        self.lock().toast_queue.pop_front()
    }

    pub(crate) fn send_media(&self, action: MediaAction, value: u8) {
        let mut s = self.lock();
        if s.media_commands.len() < MAX_OUTGOING_COMMANDS {
            s.media_commands.push_back((action, value));
        }
    }

    pub(crate) fn send_chatbox(&self, flags: u8, text: String) {
        let mut s = self.lock();
        if s.chatbox_queue.len() >= MAX_OUTGOING_COMMANDS {
            s.chatbox_queue.pop_front();
        }
        s.chatbox_queue.push_back(PendingChatbox { flags, text });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notif(id: u32) -> VrNotificationItem {
        VrNotificationItem {
            id,
            timeout_ms: 4000,
            urgency: 1,
            app_name: "Discord".into(),
            title: format!("Title {id}"),
            body: "Hello VR".into(),
            received_at: Instant::now(),
        }
    }

    #[test]
    fn inbox_caps_at_thirty_two_and_dismisses_single_item() {
        let handle = OverlayExHandle::default();
        for i in 1..=36 {
            handle.push_notification(notif(i));
        }
        let inbox = handle.inbox();
        assert_eq!(inbox.len(), MAX_INBOX_ITEMS);
        assert_eq!(inbox[0].id, 36);
        assert_eq!(handle.unread_count(), MAX_INBOX_ITEMS);
        assert!(handle.dismiss_notification(35));
        assert!(!handle.dismiss_notification(999));
        let after = handle.inbox();
        assert_eq!(after.len(), MAX_INBOX_ITEMS - 1);
        assert_eq!(after[0].id, 36);
        assert_eq!(after[1].id, 34);
        assert_eq!(handle.unread_count(), MAX_INBOX_ITEMS - 1);
        handle.mark_inbox_read();
        assert_eq!(handle.unread_count(), 0);
        handle.clear_inbox();
        assert!(handle.inbox().is_empty());
    }

    #[test]
    fn media_and_chatbox_queues_drain_fifo() {
        let handle = OverlayExHandle::default();
        handle.send_media(MediaAction::PlayPause, 0);
        handle.send_media(MediaAction::SetVolume, 75);
        assert_eq!(
            handle.take_media_command(),
            Some((MediaAction::PlayPause, 0))
        );
        assert_eq!(
            handle.take_media_command(),
            Some((MediaAction::SetVolume, 75))
        );
        assert_eq!(handle.take_media_command(), None);

        handle.send_chatbox(snail_protocol::CHATBOX_FLAG_SEND_IMMEDIATELY, "hola".into());
        let item = handle.take_chatbox().unwrap();
        assert_eq!(item.text, "hola");
        assert_eq!(handle.take_chatbox(), None);
    }

    #[test]
    fn push_toast_queues_banner_without_filling_inbox() {
        let handle = OverlayExHandle::default();
        handle.push_toast(notif(0));
        assert!(handle.inbox().is_empty());
        assert_eq!(handle.unread_count(), 0);
        assert!(handle.take_next_toast().is_some());
        assert!(handle.take_next_toast().is_none());
    }

    #[test]
    fn notification_ids_stay_unique_across_reconnects() {
        let handle = OverlayExHandle::default();
        handle.begin_session(true);
        handle.push_notification(notif(1));
        let first_id = handle.inbox()[0].id;

        // Server restarts and starts emitting wire ID 1 again.
        handle.begin_session(true);
        handle.push_notification(notif(1));
        let inbox = handle.inbox();
        assert_eq!(inbox.len(), 2);
        assert_ne!(inbox[0].id, inbox[1].id);
        assert_eq!(inbox[1].id, first_id);

        // Dismissing the older notification removes only the older one.
        assert!(handle.dismiss_notification(first_id));
        let after = handle.inbox();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].id, inbox[0].id);
    }
}

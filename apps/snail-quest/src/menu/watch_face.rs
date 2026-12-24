//! Pictures of the controller watch (plan `BUBBLE_MENU_ROCIO_PLAN.md`, §5,
//! BUB-7) and the thread that paints them.
//!
//! The atlas of the watch's «Gota» layer holds the face (time and date),
//! the battery drop (level ring and percent) and the Monitor icon. A small
//! thread repaints it when the minute or the battery changes and reads the
//! headset battery every 30 s, so the XR thread never paints, never calls
//! into Java and never waits: it takes the newest atlas with `try_lock`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use snail_openxr_client::OverlayImage;
use snail_ui::{
    battery_color, draw_icon, Align, Appearance, Canvas, Color, Fonts, Icon, Language, Point, Rect,
    TextId, TextStyle, Theme, Weight,
};

use super::battery::{BatteryReader, BatterySource, HeadsetBattery};
use super::clock::LocalTime;
use super::toast::sanitize_latin1;
use super::watch::WatchDrop;
use crate::overlay_ex::{HostTelemetryState, VrNotificationItem};
use crate::settings::{ClockFormat, WatchLayout};

/// Atlas of the watch layer (top row: Watch v2 capsule + mini media pill, Clip cell, Volume B idle;
/// middle: expanded Bento Control Center + Volume B vertical bar + Room bubbles;
/// bottom: legacy Inbox bubble + full visionOS Inbox sheet).
pub(crate) const ATLAS_SIZE: (u32, u32) = (688, 1540);
/// Collapsed Watch B frosted pill + optional Now-Playing micro pill inner plate (`488 × 176 px`).
pub(crate) const FACE_RECT: Rect = Rect::new(2.0, 2.0, 488.0, 176.0);
/// Collapsed Watch B sprite source rectangle with a 2 px transparent margin.
pub(crate) const FACE_SPRITE_RECT: Rect = Rect::new(0.0, 0.0, 492.0, 180.0);
/// Clip drop icon cell (`96 × 96 px`) and content diameter.
pub(super) const CONTENT_DIAMETER: f32 = 84.0;
pub(super) const CLIP_CELL_RECT: Rect = Rect::new(504.0, 2.0, 96.0, 96.0);
/// Collapsed Volume B bubble inner sprite (`64 × 64 px`) and padded source rect.
pub(crate) const VOL_IDLE_RECT: Rect = Rect::new(612.0, 2.0, 64.0, 64.0);
pub(crate) const VOL_IDLE_SPRITE_RECT: Rect = Rect::new(610.0, 0.0, 68.0, 68.0);
/// Expanded Menú B dashboard inner plate (`544 × 536 px`) and padded source rect.
pub(crate) const DASHBOARD_RECT: Rect = Rect::new(8.0, 194.0, 544.0, 536.0);
pub(crate) const DASHBOARD_SPRITE_RECT: Rect = Rect::new(6.0, 192.0, 548.0, 540.0);
/// Expanded Volume B vertical slider inner plate (`60 × 204 px`) and padded source rect.
pub(crate) const VOL_BAR_RECT: Rect = Rect::new(572.0, 194.0, 60.0, 204.0);
pub(crate) const VOL_BAR_SPRITE_RECT: Rect = Rect::new(570.0, 192.0, 64.0, 208.0);
/// Room bubble (passthrough mix), off and on (`64 × 64 px`), and padded sources.
pub(super) const ROOM_OFF_RECT: Rect = Rect::new(574.0, 416.0, 64.0, 64.0);
pub(crate) const ROOM_OFF_SPRITE_RECT: Rect = Rect::new(572.0, 414.0, 68.0, 68.0);
pub(super) const ROOM_ON_RECT: Rect = Rect::new(574.0, 496.0, 64.0, 64.0);
pub(crate) const ROOM_ON_SPRITE_RECT: Rect = Rect::new(572.0, 494.0, 68.0, 68.0);
/// Attached Notifications bubble (`448 × 212 px`) opening above the Notifications button.
pub(crate) const INBOX_BUBBLE_RECT: Rect = Rect::new(8.0, 744.0, 448.0, 212.0);
pub(crate) const INBOX_BUBBLE_SPRITE_RECT: Rect = Rect::new(6.0, 742.0, 452.0, 216.0);
/// Dedicated visionOS Control Center Notifications sheet (`544 × 536 px`) below `INBOX_BUBBLE_SPRITE_RECT`.
pub(crate) const VISION_INBOX_RECT: Rect = Rect::new(8.0, 980.0, 544.0, 536.0);
pub(crate) const VISION_INBOX_SPRITE_RECT: Rect = Rect::new(6.0, 978.0, 548.0, 540.0);
/// Origin `(x, y)` where [`INBOX_BUBBLE_RECT`] overlays local Menú B coordinates (`[0..492, 0..484]`).
pub(crate) const INBOX_BUBBLE_ORIGIN_LOCAL: Point = Point::new(22.0, 54.0);
/// Scrollable notification list viewport in local Menú B coordinates (fits 4 rows × 38 px + 3 × 4 px gaps = 164 px).
pub(crate) const INBOX_LIST_RECT: Rect = Rect::new(32.0, 94.0, 428.0, 164.0);
pub(crate) const INBOX_ROW_H: f32 = 38.0;
pub(crate) const INBOX_ROW_GAP: f32 = 4.0;
pub(crate) const INBOX_ROW_PITCH: f32 = INBOX_ROW_H + INBOX_ROW_GAP;
pub(crate) const INBOX_SWIPE_DISMISS_PX: f32 = 105.0;

/// Local dashboard coordinates of the continuous Brightness slider (`[0..492, 0..484]`).
pub(crate) const BRIGHTNESS_SLIDER_RECT: Rect = Rect::new(24.0, 372.0, 276.0, 76.0);
/// Layer-space vertical active track matching `VOL_BAR_RECT` top..bottom (`58..=262` px) 1:1.
pub(crate) const VOL_BAR_TRACK_TOP_Y: f32 = 58.0;
pub(crate) const VOL_BAR_TRACK_BOTTOM_Y: f32 = 262.0;
/// Bottom speaker mute-tap zone inside the expanded Volume B bar (`layer_y > this` on tap toggles mute).
pub(crate) const VOL_MUTE_TAP_Y: f32 = 224.0;
/// How often the headset battery is read (plan §5.3).
const BATTERY_POLL: Duration = Duration::from_secs(30);

/// Interactive actions on the Watch B and expanded Menú B dashboard.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WatchDashboardAction {
    MediaPrev,
    MediaPlayPause,
    MediaNext,
    VolumeBubble,
    /// Switches the real room over the game on and off.
    RoomBubble,
    ShareToVrc,
    ToggleDesktop,
    ToggleKeyboard,
    ToggleMic,
    ToggleSleep,
    ToggleMenu,
    TogglePerf,
    TogglePerfPin,
    SetBrightness(u8),
    OpenInbox,
    CloseDashboard,
    InboxBack,
    InboxClear,
}

/// What the room bubble shows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct RoomBadge {
    pub on: bool,
    pub mix_percent: u8,
    /// It shows on a window, not as a mix.
    pub window: bool,
}

/// The «Clip» drop of the watch (RFC-0010 R8), shown while clips are on.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ClipBadge {
    /// The PC's replay buffer is recording.
    pub recording: bool,
    /// The PC's replay buffer is paused.
    pub paused: bool,
    /// A clip is being written.
    pub saving: bool,
    /// Seconds held by the replay buffer.
    pub buffered_s: u32,
}

/// Live per-stage latency & stream telemetry for the watch performance card (P1-05).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct WatchPerfSnapshot {
    /// Active stream/display refresh rate in Hz (used for `1000 / Hz` frame budget).
    pub refresh_hz: u16,
    /// Network RTT in 0.1 ms.
    pub wifi_rtt_ms_tenths: Option<u16>,
    /// Headset decode + display conversion p50 in 0.1 ms.
    pub decode_ms_tenths: Option<u16>,
    /// Cumulative dropped/late frames.
    pub dropped_frames: u32,
    /// Active per-eye resolution `(width, height)`.
    pub resolution: Option<(u16, u16)>,
}

/// What the face shows.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FaceContent {
    /// The room bubble; `None` when the headset has no passthrough.
    pub room: Option<RoomBadge>,
    pub time: LocalTime,
    pub clock: ClockFormat,
    pub battery: Option<HeadsetBattery>,
    pub clip: Option<ClipBadge>,
    pub layout: WatchLayout,
    pub language: Language,
    pub telemetry: HostTelemetryState,
    pub unread_notifications: usize,
    pub expanded: bool,
    pub inbox_open: bool,
    pub glass_blur: bool,
    pub desktop_open: bool,
    pub keyboard_open: bool,
    pub settings_open: bool,
    pub perf_open: bool,
    /// Whether the compact performance card stays pinned beneath the collapsed watch pill.
    pub perf_pinned: bool,
    /// Quantized Telemetry drawer unfold progress (`0..=12`), 0 when settled closed.
    pub perf_progress: u8,
    /// Quantized hover-revealed music island progress (`0..=8`), 0 when hidden.
    pub media_island_progress: u8,
    /// Live per-stage performance telemetry for the watch card.
    pub perf: WatchPerfSnapshot,
    pub mic_enabled: Option<bool>,
    pub sleep_active: bool,
    pub host_name: Option<String>,
    pub latency_ms: Option<u16>,
    pub share_vrc_confirmed: bool,
    pub brightness_pct: u8,
    pub volume_override: Option<(u8, bool)>,
    pub hovered_watch_drop: Option<WatchDrop>,
    pub pressed_watch_drop: Option<WatchDrop>,
    pub inbox: Vec<VrNotificationItem>,
    pub inbox_scroll_px: i16,
    pub inbox_swipe: Option<(u32, i16)>,
    pub hovered_action: Option<WatchDashboardAction>,
    pub pressed_action: Option<WatchDashboardAction>,
}

impl FaceContent {
    /// The same picture (minute, hour format, battery percent/charging, layout,
    /// expansion state, or telemetry/inbox snapshot).
    fn looks_like(&self, other: &Self) -> bool {
        let battery = |content: &Self| {
            content
                .battery
                .map(|battery| (battery.percent(), battery.charging))
        };
        let glance_unchanged = if !self.expanded && !other.expanded {
            self.unread_notifications == other.unread_notifications
                && self.desktop_open == other.desktop_open
                && self.glass_blur == other.glass_blur
                && self.mic_enabled == other.mic_enabled
                && self.host_name == other.host_name
                && self.latency_ms == other.latency_ms
                && self.perf_pinned == other.perf_pinned
                && (!self.perf_pinned
                    || (self.perf == other.perf
                        && self.telemetry.render_ms_tenths == other.telemetry.render_ms_tenths
                        && self.telemetry.encode_ms_tenths == other.telemetry.encode_ms_tenths
                        && self.telemetry.effective_bitrate_kbps
                            == other.telemetry.effective_bitrate_kbps))
                && self.hovered_watch_drop == other.hovered_watch_drop
                && self.pressed_watch_drop == other.pressed_watch_drop
                && self.telemetry.has_media() == other.telemetry.has_media()
                && self.telemetry.is_playing() == other.telemetry.is_playing()
                && self.telemetry.media_title == other.telemetry.media_title
                && self.telemetry.media_artist == other.telemetry.media_artist
                && self.telemetry.media_app == other.telemetry.media_app
                && self.telemetry.host_fps_tenths == other.telemetry.host_fps_tenths
        } else {
            self.telemetry == other.telemetry
                && self.inbox_open == other.inbox_open
                && self.glass_blur == other.glass_blur
                && self.desktop_open == other.desktop_open
                && self.keyboard_open == other.keyboard_open
                && self.settings_open == other.settings_open
                && self.perf_open == other.perf_open
                && self.perf_pinned == other.perf_pinned
                && self.perf_progress == other.perf_progress
                && self.perf == other.perf
                && self.mic_enabled == other.mic_enabled
                && self.sleep_active == other.sleep_active
                && self.host_name == other.host_name
                && self.latency_ms == other.latency_ms
                && self.share_vrc_confirmed == other.share_vrc_confirmed
                && self.brightness_pct == other.brightness_pct
                && self.volume_override == other.volume_override
                && self.hovered_watch_drop == other.hovered_watch_drop
                && self.pressed_watch_drop == other.pressed_watch_drop
                && self.inbox == other.inbox
                && self.inbox_scroll_px == other.inbox_scroll_px
                && self.inbox_swipe == other.inbox_swipe
                && self.unread_notifications == other.unread_notifications
                && self.hovered_action == other.hovered_action
                && self.pressed_action == other.pressed_action
        };
        self.time.same_minute(other.time)
            && self.clock == other.clock
            && battery(self) == battery(other)
            && self.clip == other.clip
            && self.media_island_progress == other.media_island_progress
            && self.layout == other.layout
            && self.language == other.language
            && self.expanded == other.expanded
            && self.room == other.room
            && glance_unchanged
    }

    #[cfg(test)]
    pub(crate) fn sample() -> Self {
        Self {
            room: None,
            time: LocalTime::utc(1_795_530_727),
            clock: ClockFormat::H24,
            battery: Some(HeadsetBattery {
                level: 0.82,
                charging: false,
            }),
            clip: None,
            layout: WatchLayout::Standard,
            language: Language::English,
            telemetry: HostTelemetryState::default(),
            unread_notifications: 0,
            expanded: false,
            inbox_open: false,
            glass_blur: false,
            desktop_open: false,
            keyboard_open: false,
            settings_open: false,
            perf_open: false,
            perf_pinned: false,
            perf_progress: 0,
            media_island_progress: 0,
            perf: WatchPerfSnapshot::default(),
            mic_enabled: None,
            sleep_active: false,
            host_name: None,
            latency_ms: None,
            share_vrc_confirmed: false,
            brightness_pct: 100,
            volume_override: None,
            hovered_watch_drop: None,
            pressed_watch_drop: None,
            inbox: Vec::new(),
            inbox_scroll_px: 0,
            inbox_swipe: None,
            hovered_action: None,
            pressed_action: None,
        }
    }
}

/// Where each picture is in the atlas; `clip` and expanded sprites are `None`
/// when not needed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FaceLayout {
    pub face: Rect,
    /// The «Clip» drop, only while clips are on.
    pub clip: Option<Rect>,
    /// Expanded Menú B dashboard sprite source rect (`Some(DASHBOARD_SPRITE_RECT)` when `expanded`).
    pub dashboard: Option<Rect>,
    /// Collapsed Volume B bubble sprite source rect (`Some(VOL_IDLE_SPRITE_RECT)` when `expanded`).
    pub vol_idle: Option<Rect>,
    /// Expanded Volume B vertical slider sprite source rect (`Some(VOL_BAR_SPRITE_RECT)` when `expanded`).
    pub vol_bar: Option<Rect>,
    /// Attached Notifications bubble sprite source rect (`Some(INBOX_BUBBLE_SPRITE_RECT)` when `expanded`).
    pub inbox_bubble: Option<Rect>,
    /// Dedicated visionOS Notifications sheet sprite source rect when `expanded`.
    pub vision_inbox: Option<Rect>,
    /// Room bubble sources, off and on, when `expanded` with passthrough.
    pub room: Option<(Rect, Rect)>,
}

pub(super) fn fill_clipped_progress(
    canvas: &mut Canvas,
    rect: Rect,
    radius: f32,
    fill_w: f32,
    color: Color,
) {
    if fill_w <= 0.5 || rect.is_empty() {
        return;
    }
    let clip_rect = Rect::new(rect.x, rect.y, fill_w.clamp(0.0, rect.w), rect.h);
    let prev = canvas.set_clip(clip_rect.intersect(canvas.clip()));
    canvas.fill_rounded_rect(rect, radius, color);
    canvas.set_clip(prev);
}

/// Maps dashboard-local point (`[0..DASHBOARD_RECT.w, 0..DASHBOARD_RECT.h]`) to clamped brightness `20..=100` in 5 % steps.
pub(crate) fn brightness_from_dashboard_in(local_pt: Point, perf_open: bool) -> u8 {
    if super::vision_watch::ENABLED {
        return super::vision_watch::brightness_from_dashboard_y(local_pt.y, perf_open);
    }
    brightness_from_dashboard_x(local_pt.x)
}

/// Maps dashboard-local point to passthrough mix (`0` = off, `10..=100` in 5 % steps).
pub(crate) fn room_mix_from_dashboard_in(local_pt: Point, perf_open: bool) -> u8 {
    if super::vision_watch::ENABLED {
        return super::vision_watch::room_mix_from_dashboard_x(local_pt.x, perf_open);
    }
    0
}

/// True when clicking the left icon/toggle region of the horizontal passthrough slider.
pub(crate) fn is_room_toggle_zone_in(local_pt: Point, perf_open: bool) -> bool {
    if super::vision_watch::ENABLED {
        return super::vision_watch::is_room_toggle_zone(local_pt.x, perf_open);
    }
    true
}

/// Maps dashboard-local X (`[0..DASHBOARD_RECT.w]`) to clamped brightness `20..=100` in 5 % steps.
pub(crate) fn brightness_from_dashboard_x(local_px_x: f32) -> u8 {
    let t = ((local_px_x - BRIGHTNESS_SLIDER_RECT.x) / BRIGHTNESS_SLIDER_RECT.w.max(1.0))
        .clamp(0.0, 1.0);
    let raw = 20.0 + t * 80.0;
    ((raw / 5.0).round() * 5.0).clamp(20.0, 100.0) as u8
}

/// Maps watch-layer Y (`px`) on the expanded Volume B vertical slider 1:1 to `0..=100`.
pub(crate) fn volume_from_bar_y_in(layer_y: f32, perf_open: bool) -> u8 {
    if super::vision_watch::ENABLED {
        return super::vision_watch::volume_from_layer_y(layer_y, perf_open);
    }
    let span = (VOL_BAR_TRACK_BOTTOM_Y - VOL_BAR_TRACK_TOP_Y).max(1.0);
    let t = (1.0 - (layer_y - VOL_BAR_TRACK_TOP_Y) / span).clamp(0.0, 1.0);
    (t * 100.0).round().clamp(0.0, 100.0) as u8
}

/// Maps watch-layer Y (`px`) on the expanded Volume B vertical slider 1:1 to `0..=100`.
#[cfg(test)]
pub(crate) fn volume_from_bar_y(layer_y: f32) -> u8 {
    volume_from_bar_y_in(layer_y, false)
}

/// Active scrollable inbox viewport in Menú B local coordinates.
pub(crate) fn active_inbox_list_rect() -> Rect {
    if super::vision_watch::ENABLED {
        super::vision_watch::INBOX_LIST_RECT
    } else {
        INBOX_LIST_RECT
    }
}

/// Maximum vertical scroll offset (px) for `count` notifications inside [`INBOX_LIST_RECT`].
pub(crate) fn inbox_max_scroll(count: usize) -> f32 {
    if super::vision_watch::ENABLED {
        return super::vision_watch::inbox_max_scroll(count);
    }
    if count == 0 {
        return 0.0;
    }
    let total_h = count as f32 * INBOX_ROW_PITCH - INBOX_ROW_GAP;
    (total_h - INBOX_LIST_RECT.h).max(0.0)
}

/// Returns the notification `id` under `local_pt` in Menú B local coords, if any.
pub(crate) fn inbox_row_at(
    local_pt: Point,
    scroll_px: f32,
    inbox: &[VrNotificationItem],
) -> Option<u32> {
    if super::vision_watch::ENABLED {
        return super::vision_watch::inbox_row_at(local_pt, scroll_px, inbox);
    }
    if !INBOX_LIST_RECT.contains(local_pt) || inbox.is_empty() {
        return None;
    }
    let y_in_list = (local_pt.y - INBOX_LIST_RECT.y) + scroll_px.max(0.0);
    if y_in_list < 0.0 {
        return None;
    }
    let idx = (y_in_list / INBOX_ROW_PITCH).floor() as usize;
    let within_row = y_in_list - idx as f32 * INBOX_ROW_PITCH;
    (within_row <= INBOX_ROW_H)
        .then(|| inbox.get(idx).map(|item| item.id))
        .flatten()
}

fn draw_badge_pip(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    theme: &Theme,
    plate: Color,
    center: Point,
    count: usize,
) {
    if count == 0 {
        return;
    }
    canvas.fill_circle(center, 12.5, plate);
    canvas.fill_circle(center, 10.5, theme.danger);
    let txt = if count > 99 {
        "99+".to_owned()
    } else {
        count.to_string()
    };
    fonts.draw_in(
        canvas,
        TextStyle::new(11.5, Weight::Bold, theme.on_danger).tabular(),
        Rect::new(center.x - 13.0, center.y - 8.5, 26.0, 17.0),
        Align::Center,
        &txt,
    );
}

/// Paints the watch pictures of `appearance`.
pub(crate) fn paint(
    fonts: &mut Fonts,
    appearance: Appearance,
    content: &FaceContent,
) -> (Canvas, FaceLayout) {
    if super::vision_watch::ENABLED {
        return super::vision_watch::paint(fonts, content);
    }
    let (width, height) = ATLAS_SIZE;
    let mut canvas = Canvas::new(width, height);
    let theme = appearance.theme();
    let plate = appearance.lens_plate();
    let on_liquid = appearance.on_liquid();

    // Watch B: unified frosted capsule (320×92 px inside 324×96 sprite rect).
    let face_plate = FACE_RECT;
    let face_r = face_plate.h * 0.5;
    canvas.fill_rounded_rect(face_plate, face_r, plate);
    canvas.stroke_rounded_rect(face_plate, face_r, 1.5, theme.liquid_rim.with_alpha(95));

    let show_monitor = content.layout != WatchLayout::Compact;
    let time = content.time.time_text(content.clock);
    let suffix = content.time.meridiem(content.clock);
    let gap = 4.0;
    let clock_left = face_plate.x + if show_monitor { 26.0 } else { 24.0 };
    let clock_zone_right = if show_monitor {
        if content.battery.is_some() {
            face_plate.x + 148.0
        } else {
            face_plate.x + 216.0
        }
    } else if content.battery.is_some() {
        face_plate.x + 214.0
    } else {
        face_plate.right() - 24.0
    };
    let max_width = (clock_zone_right - clock_left).max(60.0);

    let base_digits = if suffix.is_some() { 34.0 } else { 40.0 };
    let base_meridiem = 14.0;
    let mut digits = TextStyle::new(base_digits, Weight::Bold, theme.text)
        .display()
        .tabular();
    let mut meridiem = TextStyle::new(base_meridiem, Weight::Bold, theme.text).display();
    let mut time_width = fonts.measure(digits, &time);
    let mut suffix_width = suffix.map_or(0.0, |text| gap + fonts.measure(meridiem, text));
    let total_width = time_width + suffix_width;
    if total_width > max_width && total_width > 0.0 {
        let scale = (max_width / total_width).clamp(0.55, 1.0);
        digits.size = (base_digits * scale).floor().max(22.0);
        meridiem.size = (base_meridiem * scale).floor().max(11.0);
        time_width = fonts.measure(digits, &time);
        suffix_width = suffix.map_or(0.0, |text| gap + fonts.measure(meridiem, text));
    }
    let digits_x = if show_monitor || content.battery.is_some() {
        clock_left
    } else {
        (face_plate.center().x - (time_width + suffix_width) * 0.5).round()
    };
    let digits_box = Rect::new(digits_x, face_plate.y + 12.0, max_width, 44.0);
    let baseline =
        (digits_box.y + (digits_box.h + fonts.line_metrics(digits).cap_height) * 0.5).round();
    let pen = fonts.draw(&mut canvas, digits, digits_x, baseline, &time);
    if let Some(text) = suffix {
        fonts.draw(&mut canvas, meridiem, (pen + gap).round(), baseline, text);
    }

    let sub_rect = Rect::new(
        digits_x,
        face_plate.y + 58.0,
        (clock_zone_right - digits_x).max(40.0),
        20.0,
    );
    let sub_align = if show_monitor || content.battery.is_some() {
        Align::Start
    } else {
        Align::Center
    };
    match content.layout {
        WatchLayout::Standard | WatchLayout::Compact => {
            let date = TextStyle::new(13.5, Weight::Medium, theme.text_dim);
            let fit = fonts.ellipsize(date, &content.time.date_text(), sub_rect.w);
            fonts.draw_in(&mut canvas, date, sub_rect, sub_align, &fit);
        }
        WatchLayout::Music => {
            let text = if content.telemetry.has_media() && !content.telemetry.media_title.is_empty()
            {
                sanitize_latin1(&content.telemetry.media_title)
            } else {
                TextId::NoMediaPlaying.text(content.language).to_owned()
            };
            let style = TextStyle::new(13.0, Weight::Medium, theme.text_dim);
            let fit = fonts.ellipsize(style, &text, sub_rect.w);
            fonts.draw_in(&mut canvas, style, sub_rect, sub_align, &fit);
        }
        WatchLayout::Recording => {
            let line = match content.clip {
                Some(clip) if clip.saving => {
                    TextId::WatchSavingShort.text(content.language).to_owned()
                }
                Some(clip) if clip.recording => format!("REC · {}s", clip.buffered_s),
                Some(clip) if clip.paused => {
                    TextId::WatchPausedShort.text(content.language).to_owned()
                }
                _ => TextId::WatchClipsOffShort.text(content.language).to_owned(),
            };
            let style = TextStyle::new(13.0, Weight::Bold, theme.text_dim);
            let fit = fonts.ellipsize(style, &line, sub_rect.w);
            fonts.draw_in(&mut canvas, style, sub_rect, sub_align, &fit);
        }
    }

    // Integrated battery status pill inside Watch B.
    if let Some(battery) = content.battery {
        let bat_x = if show_monitor {
            face_plate.x + 152.0
        } else {
            face_plate.right() - 94.0
        };
        let pill = Rect::new(bat_x, face_plate.y + 18.0, 68.0, 26.0);
        let bat_col = battery_color(&theme, battery.level);
        canvas.fill_rounded_rect(pill, 13.0, theme.surface_hover);
        let charge_w = (pill.w - 4.0) * battery.level.clamp(0.0, 1.0);
        fill_clipped_progress(
            &mut canvas,
            Rect::new(pill.x + 2.0, pill.y + 2.0, pill.w - 4.0, pill.h - 4.0),
            11.0,
            charge_w.max(10.0),
            bat_col.with_alpha(72),
        );
        canvas.fill_circle(Point::new(pill.x + 12.0, pill.center().y), 4.2, bat_col);
        let pct_str = format!("{}%", battery.percent());
        fonts.draw_in(
            &mut canvas,
            TextStyle::new(13.5, Weight::Bold, theme.text).tabular(),
            Rect::new(pill.x + 18.0, pill.y, pill.w - 22.0, pill.h),
            Align::Center,
            &pct_str,
        );
        let sub_text = if battery.charging {
            TextId::WatchCharging.text(content.language)
        } else {
            TextId::WatchHeadset.text(content.language)
        };
        let status_style = TextStyle::new(11.5, Weight::Medium, theme.text_dim);
        let status_rect = Rect::new(bat_x, face_plate.y + 52.0, 68.0, 20.0);
        let status_fit = fonts.ellipsize(status_style, sub_text, status_rect.w);
        fonts.draw_in(
            &mut canvas,
            status_style,
            status_rect,
            Align::Center,
            &status_fit,
        );
    }

    if show_monitor {
        // Subtle hairline divider + integrated circular Monitor button on the right.
        canvas.fill_rounded_rect(
            Rect::new(face_plate.x + 228.0, face_plate.y + 16.0, 1.5, 60.0),
            0.75,
            theme.border.with_alpha(120),
        );
        let mon_rect = Rect::new(face_plate.x + 236.0, face_plate.y + 8.0, 76.0, 76.0);
        canvas.fill_rounded_rect(mon_rect, 38.0, theme.surface_hover);
        if content.desktop_open || content.hovered_watch_drop == Some(WatchDrop::Monitor) {
            canvas.stroke_rounded_rect(mon_rect, 38.0, 2.4, theme.accent);
        }
        let mon_fg = if content.desktop_open {
            theme.accent_ink
        } else {
            theme.icon_on_lens
        };
        draw_icon(
            &mut canvas,
            Icon::Monitor,
            Point::new(mon_rect.center().x, mon_rect.y + 28.0),
            30.0,
            mon_fg,
        );
        let mon_label = TextId::WatchMonitor.text(content.language);
        let mon_style = TextStyle::new(11.5, Weight::Bold, theme.text);
        let mon_fit = fonts.ellipsize(mon_style, mon_label, mon_rect.w - 10.0);
        fonts.draw_in(
            &mut canvas,
            mon_style,
            Rect::new(mon_rect.x + 4.0, mon_rect.y + 49.0, mon_rect.w - 8.0, 18.0),
            Align::Center,
            &mon_fit,
        );
    }

    if content.unread_notifications > 0 {
        draw_badge_pip(
            &mut canvas,
            fonts,
            &theme,
            plate,
            Point::new(face_plate.x + 24.0, face_plate.y + 16.0),
            content.unread_notifications,
        );
    }

    // Clip drop: the record icon, danger while recording, a ring while saving.
    let clip = content.clip.map(|badge| {
        let cell = CLIP_CELL_RECT;
        let center = cell.center();
        let color = if badge.recording {
            theme.danger
        } else {
            on_liquid
        };
        draw_icon(&mut canvas, Icon::Clip, center, 44.0, color);
        if badge.saving {
            canvas.stroke_arc(
                center,
                CONTENT_DIAMETER * 0.5 - 6.0,
                4.0,
                0.0,
                0.7,
                on_liquid,
            );
        }
        cell
    });

    let (dashboard, vol_idle, vol_bar, inbox_bubble) = if content.expanded {
        paint_dashboard(&mut canvas, fonts, appearance, content);
        paint_volume_sprites(&mut canvas, fonts, appearance, content);
        paint_inbox_bubble(&mut canvas, fonts, appearance, content);
        (
            Some(DASHBOARD_SPRITE_RECT),
            Some(VOL_IDLE_SPRITE_RECT),
            Some(VOL_BAR_SPRITE_RECT),
            Some(INBOX_BUBBLE_SPRITE_RECT),
        )
    } else {
        (None, None, None, None)
    };
    let room = content.room.filter(|_| content.expanded).map(|badge| {
        paint_room_sprites(&mut canvas, fonts, appearance, content.language, badge);
        (ROOM_OFF_SPRITE_RECT, ROOM_ON_SPRITE_RECT)
    });

    (
        canvas,
        FaceLayout {
            face: FACE_SPRITE_RECT,
            clip,
            dashboard,
            vol_idle,
            vol_bar,
            inbox_bubble,
            vision_inbox: None,
            room,
        },
    )
}

/// Interactive button hitboxes in `[0..DASHBOARD_RECT.w, 0..DASHBOARD_RECT.h]` local dashboard pixels.
pub(crate) fn dashboard_buttons_in(
    inbox_open: bool,
    perf_open: bool,
) -> Vec<(Rect, WatchDashboardAction)> {
    if super::vision_watch::ENABLED {
        return super::vision_watch::dashboard_buttons(inbox_open, perf_open);
    }
    dashboard_buttons_legacy(inbox_open)
}

pub(crate) fn dashboard_buttons(inbox_open: bool) -> Vec<(Rect, WatchDashboardAction)> {
    dashboard_buttons_in(inbox_open, false)
}

fn dashboard_buttons_legacy(inbox_open: bool) -> Vec<(Rect, WatchDashboardAction)> {
    let mut out = Vec::with_capacity(14);
    if inbox_open {
        out.push((
            Rect::new(34.0, 62.0, 72.0, 28.0),
            WatchDashboardAction::InboxBack,
        ));
        out.push((
            Rect::new(364.0, 62.0, 94.0, 28.0),
            WatchDashboardAction::InboxClear,
        ));
    } else {
        // Media transport + Share-to-VRC row (zero volume buttons here; Volume B floats to the right).
        out.push((
            Rect::new(38.0, 194.0, 42.0, 42.0),
            WatchDashboardAction::MediaPrev,
        ));
        out.push((
            Rect::new(90.0, 190.0, 50.0, 50.0),
            WatchDashboardAction::MediaPlayPause,
        ));
        out.push((
            Rect::new(150.0, 194.0, 42.0, 42.0),
            WatchDashboardAction::MediaNext,
        ));
        out.push((
            Rect::new(336.0, 194.0, 118.0, 42.0),
            WatchDashboardAction::ShareToVrc,
        ));
    }

    // Row 1: 3 wide liquid cards (Screen, Keys, Notifications) — NO Center button!
    let tile_y = 270.0_f32;
    let tile_w = 140.0_f32;
    let tile_h = 84.0_f32;
    let gap = 12.0_f32;
    for (idx, action) in [
        WatchDashboardAction::ToggleDesktop,
        WatchDashboardAction::ToggleKeyboard,
        WatchDashboardAction::OpenInbox,
    ]
    .into_iter()
    .enumerate()
    {
        out.push((
            Rect::new(24.0 + idx as f32 * (tile_w + gap), tile_y, tile_w, tile_h),
            action,
        ));
    }

    // Row 2: Continuous Brightness slider + Settings + Close
    out.push((
        BRIGHTNESS_SLIDER_RECT,
        WatchDashboardAction::SetBrightness(100),
    ));
    out.push((
        Rect::new(312.0, 372.0, 76.0, 76.0),
        WatchDashboardAction::ToggleMenu,
    ));
    out.push((
        Rect::new(396.0, 372.0, 72.0, 76.0),
        WatchDashboardAction::CloseDashboard,
    ));
    out
}

pub(crate) fn dashboard_hit_test_in(
    local_px_x: f32,
    local_px_y: f32,
    inbox_open: bool,
    perf_open: bool,
) -> Option<WatchDashboardAction> {
    let pt = Point::new(local_px_x, local_px_y);
    let action = dashboard_buttons_in(inbox_open, perf_open)
        .into_iter()
        .find(|(rect, _)| rect.contains(pt))
        .map(|(_, action)| action)?;
    if matches!(action, WatchDashboardAction::SetBrightness(_)) {
        Some(WatchDashboardAction::SetBrightness(
            brightness_from_dashboard_in(pt, perf_open),
        ))
    } else {
        Some(action)
    }
}

pub(crate) fn dashboard_hit_test(
    local_px_x: f32,
    local_px_y: f32,
    inbox_open: bool,
) -> Option<WatchDashboardAction> {
    dashboard_hit_test_in(local_px_x, local_px_y, inbox_open, false)
}

pub(super) fn quick_action_label(action: WatchDashboardAction, lang: Language) -> &'static str {
    match action {
        WatchDashboardAction::ToggleDesktop => TextId::ToolbarScreen.text(lang),
        WatchDashboardAction::ToggleKeyboard => TextId::WatchKeysShort.text(lang),
        WatchDashboardAction::ToggleMenu => TextId::ArpaPageMenu.text(lang),
        WatchDashboardAction::OpenInbox => TextId::NotificationsTitle.text(lang),
        WatchDashboardAction::CloseDashboard => TextId::Close.text(lang),
        _ => "",
    }
}

fn paint_telemetry_bar(canvas: &mut Canvas, theme: &Theme, bar: Rect, pct: Option<u8>) {
    canvas.fill_rounded_rect(bar, bar.h * 0.5, theme.surface_hover);
    let Some(pct) = pct.filter(|&v| v <= 100) else {
        return;
    };
    if pct == 0 {
        return;
    }
    let fill_w = (bar.w * (f32::from(pct) / 100.0)).max(bar.h);
    let color = if pct >= 85 {
        theme.warning
    } else {
        theme.accent
    };
    canvas.fill_rounded_rect(
        Rect::new(bar.x, bar.y, fill_w.min(bar.w), bar.h),
        bar.h * 0.5,
        color,
    );
}

pub(super) fn effective_volume(content: &FaceContent) -> (u8, bool) {
    content.volume_override.unwrap_or((
        content.telemetry.media_volume_pct.min(100),
        content.telemetry.is_muted(),
    ))
}

/// The room bubble twice: clear glass with its name while off, filled with
/// accent liquid and showing how much of the room comes through while on.
fn paint_room_sprites(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    appearance: Appearance,
    language: Language,
    badge: RoomBadge,
) {
    let theme = appearance.theme();
    let mix = if badge.window {
        TextId::ArpaRoomWindow.text(language).to_owned()
    } else {
        format!("{}%", badge.mix_percent)
    };
    let name = TextId::ArpaPagePassthrough.text(language);
    for (rect, fill, icon_color, text_color, label) in [
        (
            ROOM_OFF_RECT,
            appearance.lens_plate(),
            theme.icon_on_lens,
            theme.text,
            name,
        ),
        (
            ROOM_ON_RECT,
            theme.accent,
            theme.on_accent,
            theme.on_accent,
            mix.as_str(),
        ),
    ] {
        let radius = rect.w * 0.5;
        canvas.fill_circle(rect.center(), radius, fill);
        canvas.stroke_rounded_rect(rect, radius, 1.5, theme.liquid_rim.with_alpha(95));
        draw_icon(
            canvas,
            Icon::Eye,
            Point::new(rect.center().x, rect.y + 24.0),
            30.0,
            icon_color,
        );
        fonts.draw_in(
            canvas,
            TextStyle::new(11.5, Weight::Bold, text_color).tabular(),
            Rect::new(rect.x + 4.0, rect.y + 39.0, rect.w - 8.0, 18.0),
            Align::Center,
            label,
        );
    }
}

fn paint_volume_sprites(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    appearance: Appearance,
    content: &FaceContent,
) {
    let theme = appearance.theme();
    let plate = appearance.lens_plate();
    let (vol_pct, muted) = effective_volume(content);
    let vol_text = if muted {
        TextId::WatchMute.text(content.language).to_owned()
    } else {
        format!("{vol_pct}%")
    };

    // 1. Collapsed Volume B bubble sprite (`VOL_IDLE_RECT`: 64×64).
    let idle = VOL_IDLE_RECT;
    let idle_r = idle.w * 0.5;
    canvas.fill_circle(idle.center(), idle_r, plate);
    canvas.stroke_rounded_rect(idle, idle_r, 1.5, theme.liquid_rim.with_alpha(95));
    draw_icon(
        canvas,
        if muted { Icon::VolumeMute } else { Icon::Audio },
        Point::new(idle.center().x, idle.y + 24.0),
        24.0,
        if muted {
            theme.danger
        } else {
            theme.icon_on_lens
        },
    );
    fonts.draw_in(
        canvas,
        TextStyle::new(11.5, Weight::Bold, theme.text).tabular(),
        Rect::new(idle.x + 4.0, idle.y + 39.0, idle.w - 8.0, 18.0),
        Align::Center,
        &vol_text,
    );

    // 2. Expanded Control Center vertical Volume B bar sprite (`VOL_BAR_RECT`: 60×204).
    let bar = VOL_BAR_RECT;
    let bar_r = bar.w * 0.5;
    canvas.fill_rounded_rect(bar, bar_r, plate);
    let fill_frac = if muted {
        0.0
    } else {
        f32::from(vol_pct.min(100)) / 100.0
    };
    if fill_frac > 0.0 {
        let fill_h = (bar.h * fill_frac).clamp(0.0, bar.h);
        let clip_rect = Rect::new(bar.x, bar.bottom() - fill_h, bar.w, fill_h);
        let prev = canvas.set_clip(clip_rect.intersect(canvas.clip()));
        canvas.fill_rounded_rect(bar, bar_r, theme.accent.with_alpha(105));
        canvas.set_clip(prev);
    }
    canvas.stroke_rounded_rect(bar, bar_r, 1.5, theme.liquid_rim.with_alpha(95));
    fonts.draw_in(
        canvas,
        TextStyle::new(13.0, Weight::Bold, theme.text).tabular(),
        Rect::new(bar.x + 4.0, bar.y + 12.0, bar.w - 8.0, 22.0),
        Align::Center,
        &vol_text,
    );
    draw_icon(
        canvas,
        if muted { Icon::VolumeMute } else { Icon::Audio },
        Point::new(bar.center().x, bar.bottom() - 28.0),
        24.0,
        if muted {
            theme.danger
        } else {
            theme.icon_on_lens
        },
    );
}

fn paint_dashboard(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    appearance: Appearance,
    content: &FaceContent,
) {
    let theme = appearance.theme();
    let plate = appearance.lens_plate();
    let ox = DASHBOARD_RECT.x;
    let oy = DASHBOARD_RECT.y;
    let dw = DASHBOARD_RECT.w;
    let shift = |r: Rect| Rect::new(ox + r.x, oy + r.y, r.w, r.h);

    // Inner frosted «Rocío» lens plate framed cleanly inside the outer liquid capsule.
    let inner_plate = DASHBOARD_RECT;
    canvas.fill_rounded_rect(inner_plate, 32.0, plate);
    canvas.stroke_rounded_rect(inner_plate, 32.0, 1.5, theme.liquid_rim.with_alpha(95));

    // Header: crisp clock + date on left, headset battery + FPS + FBT pill on right.
    let time_str = content.time.time_text(content.clock);
    let suffix = content.time.meridiem(content.clock).unwrap_or("");
    let clock_full = if suffix.is_empty() {
        time_str
    } else {
        format!("{time_str} {suffix}")
    };
    let clock_style = TextStyle::new(32.0, Weight::Bold, theme.text)
        .display()
        .tabular();
    let clock_fit = fonts.ellipsize(clock_style, &clock_full, 176.0);
    fonts.draw_in(
        canvas,
        clock_style,
        Rect::new(ox + 26.0, oy + 16.0, 176.0, 34.0),
        Align::Start,
        &clock_fit,
    );
    fonts.draw_in(
        canvas,
        TextStyle::new(13.5, Weight::Medium, theme.text_dim),
        Rect::new(ox + 26.0, oy + 50.0, 176.0, 18.0),
        Align::Start,
        &content.time.date_text(),
    );

    let fps_str = if content.telemetry.host_fps_tenths > 0 {
        format!("{} fps", content.telemetry.host_fps_tenths / 10)
    } else {
        "-- fps".to_owned()
    };
    let mut right_edge = ox + dw - 24.0;
    if content.telemetry.tracker_count > 0 {
        let fbt_text = format!(
            "{} {}",
            content.telemetry.tracker_count,
            TextId::TrackersLabel.text(content.language)
        );
        let fbt_style = TextStyle::new(13.0, Weight::Bold, theme.accent_ink);
        let text_w = fonts.measure(fbt_style, &fbt_text);
        let pill_w = (text_w + 18.0).clamp(52.0, 110.0);
        let pill = Rect::new(right_edge - pill_w, oy + 20.0, pill_w, 26.0);
        canvas.fill_rounded_rect(pill, 13.0, theme.surface);
        let fbt_fit = fonts.ellipsize(fbt_style, &fbt_text, pill.w - 12.0);
        fonts.draw_in(canvas, fbt_style, pill, Align::Center, &fbt_fit);
        right_edge = pill.x - 10.0;
    }
    let bat_text = content
        .battery
        .map_or_else(|| "--%".to_owned(), |b| format!("{}%", b.percent()));
    let right_meta = format!("{bat_text} · {fps_str}");
    let meta_style = TextStyle::new(16.0, Weight::Bold, theme.text).tabular();
    let meta_w = fonts
        .measure(meta_style, &right_meta)
        .min(right_edge - (ox + 206.0));
    let meta_rect = Rect::new(right_edge - meta_w, oy + 19.0, meta_w, 28.0);
    fonts.draw_in(canvas, meta_style, meta_rect, Align::End, &right_meta);
    if let Some(bat) = content.battery {
        canvas.fill_circle(
            Point::new(meta_rect.x - 10.0, meta_rect.center().y),
            4.5,
            battery_color(&theme, bat.level),
        );
    }

    // Telemetry strip: CPU / GPU / VRAM metrics with slim 4 px load bars.
    let divider = Rect::new(ox + 24.0, oy + 72.0, dw - 48.0, 1.0);
    canvas.fill_rounded_rect(divider, 0.5, theme.border.with_alpha(120));

    let cpu_pct = (content.telemetry.cpu_percent <= 100).then_some(content.telemetry.cpu_percent);
    let gpu_pct = (content.telemetry.gpu_percent <= 100).then_some(content.telemetry.gpu_percent);
    let vram_pct = if content.telemetry.vram_total_mb > 0 {
        let ratio = (f32::from(content.telemetry.vram_used_mb)
            / f32::from(content.telemetry.vram_total_mb))
        .clamp(0.0, 1.0);
        Some((ratio * 100.0).round() as u8)
    } else {
        None
    };

    let cpu_s = cpu_pct.map_or_else(|| "--".to_owned(), |v| format!("{v}%"));
    let gpu_s = gpu_pct.map_or_else(|| "--".to_owned(), |v| format!("{v}%"));
    let vram_s = if content.telemetry.vram_total_mb > 0 {
        format!("{:.1}G", f32::from(content.telemetry.vram_used_mb) / 1024.0)
    } else {
        "--".to_owned()
    };

    let stats = [
        (ox + 24.0, 140.0_f32, format!("CPU {cpu_s}"), cpu_pct),
        (ox + 176.0, 140.0_f32, format!("GPU {gpu_s}"), gpu_pct),
        (
            ox + 328.0,
            140.0_f32,
            format!("{} {vram_s}", TextId::VramLabel.text(content.language)),
            vram_pct,
        ),
    ];
    let stat_style = TextStyle::new(14.0, Weight::Bold, theme.text_dim);
    for (sx, sw, label, pct) in stats {
        let fit = fonts.ellipsize(stat_style, &label, sw);
        fonts.draw_in(
            canvas,
            stat_style,
            Rect::new(sx, oy + 76.0, sw, 18.0),
            Align::Start,
            &fit,
        );
        paint_telemetry_bar(canvas, &theme, Rect::new(sx, oy + 98.0, sw, 4.0), pct);
    }

    // Media Card (always kept painted cleanly behind any opening Notifications bubble).
    let media_pool = Rect::new(ox + 24.0, oy + 116.0, dw - 48.0, 136.0);
    canvas.fill_rounded_rect(media_pool, 20.0, theme.surface);
    {
        let has_media = content.telemetry.has_media() && !content.telemetry.media_title.is_empty();
        let title_text = if has_media {
            sanitize_latin1(&content.telemetry.media_title)
        } else {
            TextId::NoMediaPlaying.text(content.language).to_owned()
        };
        let artist_text = if content.telemetry.has_media() {
            let artist = sanitize_latin1(&content.telemetry.media_artist);
            if artist.is_empty() {
                sanitize_latin1(&content.telemetry.media_app)
            } else if !content.telemetry.media_app.is_empty() {
                format!(
                    "{artist} · {}",
                    sanitize_latin1(&content.telemetry.media_app)
                )
            } else {
                artist
            }
        } else {
            String::new()
        };

        let t_style = TextStyle::new(
            18.5,
            Weight::Bold,
            if has_media {
                theme.text
            } else {
                theme.text_dim
            },
        );
        let t_max = media_pool.w - 32.0;
        let t_fit = fonts.ellipsize(t_style, &title_text, t_max);
        fonts.draw_in(
            canvas,
            t_style,
            Rect::new(media_pool.x + 16.0, media_pool.y + 12.0, t_max, 26.0),
            Align::Start,
            &t_fit,
        );
        if !artist_text.is_empty() {
            let a_style = TextStyle::new(14.0, Weight::Medium, theme.text_dim);
            let a_fit = fonts.ellipsize(a_style, &artist_text, media_pool.w - 32.0);
            fonts.draw_in(
                canvas,
                a_style,
                Rect::new(media_pool.x + 16.0, media_pool.y + 40.0, t_max, 22.0),
                Align::Start,
                &a_fit,
            );
        }
    }

    for (local_r, action) in dashboard_buttons(false) {
        let r = shift(local_r);
        let hovered = match (content.hovered_action, action) {
            (
                Some(WatchDashboardAction::SetBrightness(_)),
                WatchDashboardAction::SetBrightness(_),
            ) => true,
            (a, b) => a == Some(b),
        };
        match action {
            WatchDashboardAction::MediaPrev | WatchDashboardAction::MediaNext => {
                canvas.fill_rounded_rect(
                    r,
                    r.h * 0.5,
                    if hovered {
                        theme.surface_active
                    } else {
                        theme.surface_hover
                    },
                );
                if hovered {
                    canvas.stroke_rounded_rect(r, r.h * 0.5, 1.5, theme.accent);
                }
                let ic = if action == WatchDashboardAction::MediaPrev {
                    Icon::SkipPrev
                } else {
                    Icon::SkipNext
                };
                draw_icon(canvas, ic, r.center(), 20.0, theme.icon_on_lens);
            }
            WatchDashboardAction::MediaPlayPause => {
                canvas.fill_rounded_rect(
                    r,
                    r.h * 0.5,
                    if hovered {
                        theme.surface_active
                    } else {
                        theme.surface_hover
                    },
                );
                canvas.stroke_rounded_rect(r, r.h * 0.5, 2.2, theme.accent);
                draw_icon(
                    canvas,
                    if content.telemetry.is_playing() {
                        Icon::Pause
                    } else {
                        Icon::Play
                    },
                    r.center(),
                    22.0,
                    theme.icon_on_lens,
                );
            }
            WatchDashboardAction::ShareToVrc => {
                let radius = r.h * 0.5;
                if content.share_vrc_confirmed {
                    canvas.fill_rounded_rect(r, radius, theme.accent);
                    draw_icon(
                        canvas,
                        Icon::Check,
                        Point::new(r.x + 30.0, r.center().y),
                        19.0,
                        theme.on_accent,
                    );
                    fonts.draw_in(
                        canvas,
                        TextStyle::new(15.5, Weight::Bold, theme.on_accent),
                        Rect::new(r.x + 48.0, r.y, r.w - 56.0, r.h),
                        Align::Start,
                        "VRC",
                    );
                } else {
                    canvas.fill_rounded_rect(
                        r,
                        radius,
                        if hovered {
                            theme.surface_active
                        } else {
                            theme.surface_hover
                        },
                    );
                    if hovered {
                        canvas.stroke_rounded_rect(r, radius, 1.5, theme.accent);
                    }
                    draw_icon(
                        canvas,
                        Icon::Chat,
                        Point::new(r.x + 30.0, r.center().y),
                        19.0,
                        theme.icon_on_lens,
                    );
                    fonts.draw_in(
                        canvas,
                        TextStyle::new(15.5, Weight::Bold, theme.text),
                        Rect::new(r.x + 48.0, r.y, r.w - 56.0, r.h),
                        Align::Start,
                        "VRC",
                    );
                }
            }
            WatchDashboardAction::ToggleDesktop
            | WatchDashboardAction::ToggleKeyboard
            | WatchDashboardAction::OpenInbox => {
                let active = matches!(
                    (
                        action,
                        content.desktop_open,
                        content.keyboard_open,
                        content.inbox_open
                    ),
                    (WatchDashboardAction::ToggleDesktop, true, _, _)
                        | (WatchDashboardAction::ToggleKeyboard, _, true, _)
                        | (WatchDashboardAction::OpenInbox, _, _, true)
                );
                canvas.fill_rounded_rect(
                    r,
                    22.0,
                    if hovered {
                        theme.surface_hover
                    } else {
                        theme.surface
                    },
                );
                if active || hovered {
                    canvas.stroke_rounded_rect(r, 22.0, 2.2, theme.accent);
                }
                let icon_fg = if active {
                    theme.accent_ink
                } else {
                    theme.icon_on_lens
                };
                let ic = match action {
                    WatchDashboardAction::ToggleDesktop => Icon::Monitor,
                    WatchDashboardAction::ToggleKeyboard => Icon::Keyboard,
                    _ => Icon::Bell,
                };
                let ic_center = Point::new(r.center().x, r.y + 30.0);
                draw_icon(canvas, ic, ic_center, 28.0, icon_fg);
                if action == WatchDashboardAction::OpenInbox && content.unread_notifications > 0 {
                    draw_badge_pip(
                        canvas,
                        fonts,
                        &theme,
                        plate,
                        Point::new(r.right() - 18.0, r.y + 18.0),
                        content.unread_notifications,
                    );
                }
                let label = quick_action_label(action, content.language);
                let style = TextStyle::new(13.0, Weight::Bold, theme.text);
                let fit = fonts.ellipsize(style, label, r.w - 8.0);
                fonts.draw_in(
                    canvas,
                    style,
                    Rect::new(r.x + 4.0, r.y + 52.0, r.w - 8.0, 24.0),
                    Align::Center,
                    &fit,
                );
            }
            WatchDashboardAction::SetBrightness(_) => {
                let pct = content.brightness_pct.clamp(20, 100);
                let frac = f32::from(pct - 20) / 80.0;
                let radius = r.h * 0.5;
                canvas.fill_rounded_rect(r, radius, theme.surface);
                fill_clipped_progress(canvas, r, radius, r.w * frac, theme.accent.with_alpha(95));
                if hovered {
                    canvas.stroke_rounded_rect(r, radius, 2.0, theme.accent);
                }
                draw_icon(
                    canvas,
                    Icon::Sun,
                    Point::new(r.x + 38.0, r.center().y),
                    26.0,
                    theme.warning,
                );
                let pct_str = format!("{pct}%");
                fonts.draw_in(
                    canvas,
                    TextStyle::new(18.0, Weight::Bold, theme.text).tabular(),
                    Rect::new(r.x + 64.0, r.y, r.w - 88.0, r.h),
                    Align::End,
                    &pct_str,
                );
            }
            WatchDashboardAction::ToggleMenu => {
                let radius = r.h * 0.5;
                canvas.fill_rounded_rect(
                    r,
                    radius,
                    if hovered {
                        theme.surface_hover
                    } else {
                        theme.surface
                    },
                );
                if content.settings_open || hovered {
                    canvas.stroke_rounded_rect(r, radius, 2.2, theme.accent);
                }
                draw_icon(
                    canvas,
                    Icon::Settings,
                    r.center(),
                    28.0,
                    if content.settings_open {
                        theme.accent_ink
                    } else {
                        theme.icon_on_lens
                    },
                );
            }
            WatchDashboardAction::CloseDashboard => {
                let radius = r.h * 0.5;
                if hovered {
                    canvas.fill_rounded_rect(r, radius, theme.danger);
                    draw_icon(canvas, Icon::Close, r.center(), 26.0, theme.on_danger);
                } else {
                    canvas.fill_rounded_rect(r, radius, theme.surface);
                    draw_icon(canvas, Icon::Close, r.center(), 26.0, theme.danger);
                }
            }
            WatchDashboardAction::InboxBack
            | WatchDashboardAction::InboxClear
            | WatchDashboardAction::VolumeBubble
            | WatchDashboardAction::RoomBubble
            | WatchDashboardAction::ToggleMic
            | WatchDashboardAction::ToggleSleep
            | WatchDashboardAction::TogglePerf
            | WatchDashboardAction::TogglePerfPin => {}
        }
    }
}

/// Paints the floating Notifications speech-bubble overlay attached above the `Notifications` button,
/// hiding the PC telemetry + media card to show 4 scrollable notifications at once with swipe-to-dismiss.
fn paint_inbox_bubble(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    appearance: Appearance,
    content: &FaceContent,
) {
    let theme = appearance.theme();
    let plate = appearance.lens_plate();
    let bx = INBOX_BUBBLE_RECT.x;
    let by = INBOX_BUBBLE_RECT.y;
    let body = Rect::new(bx, by, INBOX_BUBBLE_RECT.w, 210.0);

    // Bubble tail attached cleanly right above the Notifications button center (`x_local = 398 -> bx + 376`).
    let tip_x = bx + 376.0;
    let neck = Rect::new(tip_x - 15.0, body.bottom() - 4.0, 30.0, 12.0);
    canvas.fill_rounded_rect(neck, 6.0, plate);
    canvas.stroke_rounded_rect(neck, 6.0, 1.8, theme.accent.with_alpha(190));
    canvas.fill_circle(Point::new(tip_x, body.bottom() + 8.0), 6.0, theme.accent);

    // Main frosted bubble container (near-opaque plate + backdrop so telemetry never bleeds through).
    canvas.fill_rounded_rect(body, 22.0, plate.with_alpha(248));
    canvas.fill_rounded_rect(body, 22.0, theme.background.with_alpha(165));
    canvas.stroke_rounded_rect(body, 22.0, 2.0, theme.accent.with_alpha(200));

    // Header row inside bubble: Back + "Notifications (N)" + Clear All.
    let to_atlas = |r: Rect| {
        Rect::new(
            bx + (r.x - INBOX_BUBBLE_ORIGIN_LOCAL.x),
            by + (r.y - INBOX_BUBBLE_ORIGIN_LOCAL.y),
            r.w,
            r.h,
        )
    };
    let count = content.inbox.len();
    let title_str = if count > 0 {
        format!(
            "{} ({count})",
            TextId::NotificationsTitle.text(content.language)
        )
    } else {
        TextId::NotificationsTitle.text(content.language).to_owned()
    };
    let title_style = TextStyle::new(15.0, Weight::Bold, theme.text);
    let title_rect = Rect::new(bx + 90.0, by + 8.0, 246.0, 28.0);
    let title_fit = fonts.ellipsize(title_style, &title_str, title_rect.w);
    fonts.draw_in(canvas, title_style, title_rect, Align::Center, &title_fit);

    for (local_r, action) in dashboard_buttons(true) {
        if !matches!(
            action,
            WatchDashboardAction::InboxBack | WatchDashboardAction::InboxClear
        ) {
            continue;
        }
        let r = to_atlas(local_r);
        let hovered = content.hovered_action == Some(action);
        let is_clear = action == WatchDashboardAction::InboxClear;
        let bg = if hovered && is_clear {
            theme.danger
        } else if hovered {
            theme.surface_active
        } else {
            theme.surface_hover
        };
        canvas.fill_rounded_rect(r, r.h * 0.5, bg);
        if hovered && !is_clear {
            canvas.stroke_rounded_rect(r, r.h * 0.5, 1.5, theme.accent);
        }
        let fg = if hovered && is_clear {
            theme.on_danger
        } else if is_clear {
            theme.danger
        } else {
            theme.text
        };
        let label = match action {
            WatchDashboardAction::InboxBack => TextId::Back.text(content.language),
            WatchDashboardAction::InboxClear => TextId::ClearAll.text(content.language),
            _ => "",
        };
        fonts.draw_in(
            canvas,
            TextStyle::new(13.5, Weight::Bold, fg),
            r,
            Align::Center,
            label,
        );
    }

    // Scrollable list clipped strictly inside the 4-row viewport (`164 px` tall).
    let list_clip = to_atlas(INBOX_LIST_RECT);
    let prev_clip = canvas.set_clip(list_clip.intersect(canvas.clip()));
    if content.inbox.is_empty() {
        fonts.draw_in(
            canvas,
            TextStyle::new(14.5, Weight::Medium, theme.text_dim),
            list_clip,
            Align::Center,
            TextId::NotificationsEmpty.text(content.language),
        );
    } else {
        let scroll = f32::from(content.inbox_scroll_px.max(0));
        let scrollbar_pad = if content.inbox.len() > 4 { 8.0 } else { 0.0 };
        let row_w = list_clip.w - scrollbar_pad;
        for (idx, item) in content.inbox.iter().enumerate() {
            let row_y = list_clip.y + idx as f32 * INBOX_ROW_PITCH - scroll;
            if row_y + INBOX_ROW_H < list_clip.y || row_y > list_clip.bottom() {
                continue;
            }
            let base_row = Rect::new(list_clip.x, row_y, row_w, INBOX_ROW_H);
            let swipe_dx = content
                .inbox_swipe
                .filter(|(id, _)| *id == item.id)
                .map_or(0.0, |(_, dx)| f32::from(dx));
            if swipe_dx.abs() > 1.0 {
                let frac = (swipe_dx.abs() / INBOX_SWIPE_DISMISS_PX).clamp(0.25, 1.0);
                let alpha = (frac * 235.0).round() as u8;
                canvas.fill_rounded_rect(base_row, 11.0, theme.danger.with_alpha(alpha));
                let ic_x = if swipe_dx > 0.0 {
                    base_row.x + 18.0
                } else {
                    base_row.right() - 18.0
                };
                draw_icon(
                    canvas,
                    Icon::Close,
                    Point::new(ic_x, base_row.center().y),
                    17.0,
                    theme.on_danger,
                );
            }
            let card = Rect::new(base_row.x + swipe_dx, base_row.y, base_row.w, base_row.h);
            canvas.fill_rounded_rect(card, 11.0, theme.surface);
            canvas.stroke_rounded_rect(card, 11.0, 1.0, theme.border.with_alpha(95));
            let app = sanitize_latin1(&item.app_name);
            let title = sanitize_latin1(&item.title);
            let body_txt = sanitize_latin1(&item.body);
            let app_style = TextStyle::new(12.5, Weight::Bold, theme.accent_ink);
            let app_fit = fonts.ellipsize(app_style, &app, 86.0);
            let app_w = fonts.measure(app_style, &app_fit).min(88.0);
            fonts.draw_in(
                canvas,
                app_style,
                Rect::new(card.x + 10.0, card.y + 3.0, app_w + 4.0, 16.0),
                Align::Start,
                &app_fit,
            );
            let title_x = card.x + 18.0 + app_w;
            let title_w = (card.right() - 10.0 - title_x).max(20.0);
            let title_style = TextStyle::new(12.5, Weight::Bold, theme.text);
            let title_fit = fonts.ellipsize(title_style, &title, title_w);
            fonts.draw_in(
                canvas,
                title_style,
                Rect::new(title_x, card.y + 3.0, title_w, 16.0),
                Align::Start,
                &title_fit,
            );
            let body_style = TextStyle::new(11.5, Weight::Medium, theme.text_dim);
            let body_fit = fonts.ellipsize(body_style, &body_txt, card.w - 20.0);
            fonts.draw_in(
                canvas,
                body_style,
                Rect::new(card.x + 10.0, card.y + 20.0, card.w - 20.0, 15.0),
                Align::Start,
                &body_fit,
            );
        }
        let max_scroll = inbox_max_scroll(content.inbox.len());
        if max_scroll > 0.5 {
            let track = Rect::new(
                list_clip.right() - 4.0,
                list_clip.y + 2.0,
                4.0,
                list_clip.h - 4.0,
            );
            canvas.fill_rounded_rect(track, 2.0, theme.surface_hover);
            let thumb_h =
                ((list_clip.h / (list_clip.h + max_scroll)) * track.h).clamp(24.0, track.h);
            let thumb_y = track.y + (scroll / max_scroll).clamp(0.0, 1.0) * (track.h - thumb_h);
            canvas.fill_rounded_rect(
                Rect::new(track.x, thumb_y, track.w, thumb_h),
                2.0,
                theme.accent.with_alpha(190),
            );
        }
    }
    canvas.set_clip(prev_clip);
}

/// The newest watch atlas.
#[derive(Clone)]
pub(crate) struct WatchAtlas {
    pub image: Arc<OverlayImage>,
    pub layout: FaceLayout,
    /// Appearance it was painted in; the layer switches to it on arrival.
    pub appearance: Appearance,
}

/// Look of the face, changeable from Settings while the thread runs (BUB-8).
#[derive(Clone, Debug, Eq, PartialEq)]
struct Style {
    appearance: Appearance,
    clock: ClockFormat,
    clip: Option<ClipBadge>,
    layout: WatchLayout,
    language: Language,
    expanded: bool,
    inbox_open: bool,
    glass_blur: bool,
    desktop_open: bool,
    keyboard_open: bool,
    settings_open: bool,
    perf_open: bool,
    perf_pinned: bool,
    perf_progress: u8,
    media_island_progress: u8,
    perf: WatchPerfSnapshot,
    mic_enabled: Option<bool>,
    sleep_active: bool,
    host_name: Option<String>,
    latency_ms: Option<u16>,
    share_vrc_confirmed: bool,
    brightness_pct: u8,
    volume_override: Option<(u8, bool)>,
    hovered_watch_drop: Option<WatchDrop>,
    pressed_watch_drop: Option<WatchDrop>,
    telemetry: HostTelemetryState,
    unread_notifications: usize,
    inbox: Vec<VrNotificationItem>,
    inbox_scroll_px: i16,
    inbox_swipe: Option<(u32, i16)>,
    hovered_action: Option<WatchDashboardAction>,
    pressed_action: Option<WatchDashboardAction>,
    room: Option<RoomBadge>,
}

struct State {
    atlas: Option<WatchAtlas>,
    latest_battery: Option<HeadsetBattery>,
    style: Style,
    shutdown: bool,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    revision: AtomicU64,
}

fn lock(shared: &Shared) -> MutexGuard<'_, State> {
    shared
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// XR-thread handle of the watch thread.
pub(crate) struct WatchFaceThread {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl WatchFaceThread {
    pub(crate) fn spawn(
        appearance: Appearance,
        clock: ClockFormat,
        battery: Option<BatterySource>,
    ) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                atlas: None,
                latest_battery: None,
                style: Style {
                    appearance,
                    clock,
                    clip: None,
                    layout: WatchLayout::Standard,
                    language: Language::English,
                    expanded: false,
                    inbox_open: false,
                    glass_blur: false,
                    desktop_open: false,
                    keyboard_open: false,
                    settings_open: false,
                    perf_open: false,
                    perf_pinned: false,
                    perf_progress: 0,
                    media_island_progress: 0,
                    perf: WatchPerfSnapshot::default(),
                    mic_enabled: None,
                    sleep_active: false,
                    host_name: None,
                    latency_ms: None,
                    share_vrc_confirmed: false,
                    brightness_pct: 100,
                    volume_override: None,
                    hovered_watch_drop: None,
                    pressed_watch_drop: None,
                    telemetry: HostTelemetryState::default(),
                    unread_notifications: 0,
                    inbox: Vec::new(),
                    inbox_scroll_px: 0,
                    inbox_swipe: None,
                    hovered_action: None,
                    pressed_action: None,
                    room: None,
                },
                shutdown: false,
            }),
            wake: Condvar::new(),
            revision: AtomicU64::new(0),
        });
        let thread_shared = shared.clone();
        let thread = std::thread::Builder::new()
            .name("snailxr-watch".to_owned())
            .spawn(move || run(&thread_shared, battery))?;
        Ok(Self {
            shared,
            thread: Some(thread),
        })
    }

    /// Repaints the face in `appearance` with `clock` (Settings, BUB-8).
    pub(crate) fn set_style(&self, appearance: Appearance, clock: ClockFormat) {
        let mut state = lock(&self.shared);
        if state.style.appearance != appearance || state.style.clock != clock {
            state.style.appearance = appearance;
            state.style.clock = clock;
            self.shared.wake.notify_one();
        }
    }

    /// Switches between solid (`Sin blur`) and translucent frosted (`Con blur`) glass surfaces.
    pub(crate) fn set_glass_blur(&self, glass_blur: bool) {
        let mut state = lock(&self.shared);
        if state.style.glass_blur != glass_blur {
            state.style.glass_blur = glass_blur;
            self.shared.wake.notify_one();
        }
    }

    /// Repaints the room bubble (passthrough).
    pub(crate) fn set_room(&self, room: Option<RoomBadge>) {
        let Ok(mut state) = self.shared.state.try_lock() else {
            return;
        };
        if state.style.room != room {
            state.style.room = room;
            self.shared.wake.notify_one();
        }
    }

    /// Updates `OVERLAY_EX_V1` telemetry, WatchLayout, inbox, and expanded state.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn set_overlay_ex(
        &self,
        layout: WatchLayout,
        language: Language,
        expanded: bool,
        inbox_open: bool,
        desktop_open: bool,
        keyboard_open: bool,
        settings_open: bool,
        perf_open: bool,
        perf_progress: u8,
        media_island_progress: u8,
        mic_enabled: Option<bool>,
        sleep_active: bool,
        host_name: Option<String>,
        latency_ms: Option<u16>,
        share_vrc_confirmed: bool,
        brightness_pct: u8,
        volume_override: Option<(u8, bool)>,
        hovered_watch_drop: Option<WatchDrop>,
        pressed_watch_drop: Option<WatchDrop>,
        telemetry: HostTelemetryState,
        inbox: Vec<VrNotificationItem>,
        unread_notifications: usize,
        inbox_scroll_px: i16,
        inbox_swipe: Option<(u32, i16)>,
        hovered_action: Option<WatchDashboardAction>,
        pressed_action: Option<WatchDashboardAction>,
    ) {
        let Ok(mut state) = self.shared.state.try_lock() else {
            return;
        };
        let changed = state.style.layout != layout
            || state.style.language != language
            || state.style.expanded != expanded
            || state.style.inbox_open != inbox_open
            || state.style.desktop_open != desktop_open
            || state.style.keyboard_open != keyboard_open
            || state.style.settings_open != settings_open
            || state.style.perf_open != perf_open
            || state.style.perf_progress != perf_progress
            || state.style.media_island_progress != media_island_progress
            || state.style.mic_enabled != mic_enabled
            || state.style.sleep_active != sleep_active
            || state.style.host_name != host_name
            || state.style.latency_ms != latency_ms
            || state.style.share_vrc_confirmed != share_vrc_confirmed
            || state.style.brightness_pct != brightness_pct
            || state.style.volume_override != volume_override
            || state.style.hovered_watch_drop != hovered_watch_drop
            || state.style.pressed_watch_drop != pressed_watch_drop
            || state.style.telemetry != telemetry
            || state.style.inbox != inbox
            || state.style.inbox_scroll_px != inbox_scroll_px
            || state.style.inbox_swipe != inbox_swipe
            || state.style.unread_notifications != unread_notifications
            || state.style.hovered_action != hovered_action
            || state.style.pressed_action != pressed_action;
        if changed {
            state.style.layout = layout;
            state.style.language = language;
            state.style.expanded = expanded;
            state.style.inbox_open = inbox_open;
            state.style.desktop_open = desktop_open;
            state.style.keyboard_open = keyboard_open;
            state.style.settings_open = settings_open;
            state.style.perf_open = perf_open;
            state.style.perf_progress = perf_progress;
            state.style.media_island_progress = media_island_progress;
            state.style.mic_enabled = mic_enabled;
            state.style.sleep_active = sleep_active;
            state.style.host_name = host_name;
            state.style.latency_ms = latency_ms;
            state.style.share_vrc_confirmed = share_vrc_confirmed;
            state.style.brightness_pct = brightness_pct;
            state.style.volume_override = volume_override;
            state.style.hovered_watch_drop = hovered_watch_drop;
            state.style.pressed_watch_drop = pressed_watch_drop;
            state.style.telemetry = telemetry;
            state.style.inbox = inbox;
            state.style.inbox_scroll_px = inbox_scroll_px;
            state.style.inbox_swipe = inbox_swipe;
            state.style.unread_notifications = unread_notifications;
            state.style.hovered_action = hovered_action;
            state.style.pressed_action = pressed_action;
            self.shared.wake.notify_one();
        }
    }

    /// Updates the watch performance card pin state and per-stage latency snapshot.
    pub(crate) fn set_perf(&self, perf_pinned: bool, perf: WatchPerfSnapshot) {
        let Ok(mut state) = self.shared.state.try_lock() else {
            return;
        };
        if state.style.perf_pinned != perf_pinned || state.style.perf != perf {
            state.style.perf_pinned = perf_pinned;
            state.style.perf = perf;
            self.shared.wake.notify_one();
        }
    }

    /// Most recent headset battery reading polled by the watch thread, if available.
    pub(crate) fn latest_battery(&self) -> Option<HeadsetBattery> {
        self.shared.state.try_lock().ok()?.latest_battery
    }

    /// Shows (or hides) the «Clip» drop. Never waits: a busy painter gets
    /// the change on the next frame.
    pub(crate) fn set_clip(&self, clip: Option<ClipBadge>) {
        let Ok(mut state) = self.shared.state.try_lock() else {
            return;
        };
        if state.style.clip != clip {
            state.style.clip = clip;
            self.shared.wake.notify_one();
        }
    }

    /// Newest atlas; `None` before the first one or while it is published.
    #[cfg(test)]
    pub(crate) fn latest(&self) -> Option<WatchAtlas> {
        self.shared.state.try_lock().ok()?.atlas.clone()
    }

    /// Newest atlas only if its revision is greater than `seen` (lock-free fast
    /// path on idle XR frames).
    pub(crate) fn latest_since(&self, seen: u64) -> Option<WatchAtlas> {
        if self.shared.revision.load(Ordering::Acquire) <= seen {
            return None;
        }
        self.shared.state.try_lock().ok()?.atlas.clone()
    }
}

impl Drop for WatchFaceThread {
    fn drop(&mut self) {
        lock(&self.shared).shutdown = true;
        self.shared.wake.notify_one();
        if let Some(thread) = self.thread.take() {
            if thread.join().is_err() {
                log::error!("SnailXR watch thread panicked");
            }
        }
    }
}

fn run(shared: &Shared, source: Option<BatterySource>) {
    let mut reader = source.map(BatterySource::open);
    let mut style = lock(shared).style.clone();
    let mut fonts = match Fonts::with_set(style.appearance.font_category().set()) {
        Ok(fonts) => fonts,
        Err(error) => {
            log::error!("SnailXR watch disabled: embedded fonts failed to load: {error}");
            return;
        }
    };
    let mut battery = None;
    let mut next_battery = Instant::now();
    let mut painted: Option<(Appearance, FaceContent)> = None;
    let mut revision = 0_u64;
    loop {
        let wanted = lock(shared).style.clone();
        if wanted.appearance != style.appearance {
            match Fonts::with_set(wanted.appearance.font_category().set()) {
                Ok(next) => fonts = next,
                Err(error) => {
                    log::error!("SnailXR watch: fonts of {:?}: {error}", wanted.appearance)
                }
            }
        }
        style = wanted;
        if Instant::now() >= next_battery {
            let read = reader.as_mut().and_then(BatteryReader::read);
            if let (None, Some(reading)) = (battery, read) {
                log::info!(
                    "SnailXR watch: headset battery {}% charging={}",
                    reading.percent(),
                    reading.charging
                );
            }
            battery = read;
            lock(shared).latest_battery = battery;
            next_battery = Instant::now() + BATTERY_POLL;
        }
        let time = LocalTime::now();
        let content = FaceContent {
            time,
            clock: style.clock,
            battery,
            clip: style.clip,
            layout: style.layout,
            language: style.language,
            telemetry: style.telemetry.clone(),
            unread_notifications: style.unread_notifications,
            expanded: style.expanded,
            inbox_open: style.inbox_open,
            glass_blur: style.glass_blur,
            desktop_open: style.desktop_open,
            keyboard_open: style.keyboard_open,
            settings_open: style.settings_open,
            perf_open: style.perf_open,
            perf_pinned: style.perf_pinned,
            perf_progress: style.perf_progress,
            media_island_progress: style.media_island_progress,
            perf: style.perf,
            mic_enabled: style.mic_enabled,
            sleep_active: style.sleep_active,
            host_name: style.host_name.clone(),
            latency_ms: style.latency_ms,
            share_vrc_confirmed: style.share_vrc_confirmed,
            brightness_pct: style.brightness_pct,
            volume_override: style.volume_override,
            hovered_watch_drop: style.hovered_watch_drop,
            pressed_watch_drop: style.pressed_watch_drop,
            inbox: style.inbox.clone(),
            inbox_scroll_px: style.inbox_scroll_px,
            inbox_swipe: style.inbox_swipe,
            hovered_action: style.hovered_action,
            pressed_action: style.pressed_action,
            room: style.room,
        };
        let appearance = style.appearance;
        let same = painted.as_ref().is_some_and(|(painted_in, painted)| {
            painted_in == &appearance && painted.looks_like(&content)
        });
        if !same {
            let (canvas, layout) = paint(&mut fonts, appearance, &content);
            revision += 1;
            let image = Arc::new(OverlayImage {
                width: ATLAS_SIZE.0,
                height: ATLAS_SIZE.1,
                revision,
                rgba: canvas.as_bytes().to_vec(),
            });
            lock(shared).atlas = Some(WatchAtlas {
                image,
                layout,
                appearance,
            });
            shared.revision.store(revision, Ordering::Release);
            painted = Some((appearance, content));
        }
        // Wake at the next minute (a little after, so the clock has turned)
        // or at the next battery read, whichever comes first.
        let subsec_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::from(d.subsec_millis()));
        let elapsed_ms = u64::from(time.second.min(59)) * 1_000 + subsec_ms;
        let to_minute = Duration::from_millis(60_050_u64.saturating_sub(elapsed_ms).max(50));
        let wait = to_minute.min(next_battery.saturating_duration_since(Instant::now()));
        let state = lock(shared);
        if state.shutdown {
            return;
        }
        if state.style != style {
            // Changed while painting: its wake-up came before this wait.
            continue;
        }
        let (state, _) = shared
            .wake
            .wait_timeout(state, wait)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.shutdown {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snail_ui::canvas_hash;

    fn ink(canvas: &Canvas, rect: Rect) -> usize {
        let mut count = 0;
        for y in rect.y as u32..rect.bottom() as u32 {
            for x in rect.x as u32..rect.right() as u32 {
                if canvas.pixel(x, y)[3] > 0 {
                    count += 1;
                }
            }
        }
        count
    }

    #[test]
    fn atlas_holds_watch_b_face_and_clip_inside_their_cells() {
        let mut fonts = Fonts::with_set(Appearance::Nacar.font_category().set()).unwrap();
        let (canvas, layout) = paint(&mut fonts, Appearance::Nacar, &FaceContent::sample());
        let (width, height) = ATLAS_SIZE;
        assert!(layout.face.right() <= width as f32 && layout.face.bottom() <= height as f32);
        assert!(
            ink(&canvas, layout.face) > 2_000,
            "Watch B face has content"
        );
        assert_eq!(layout.face, FACE_SPRITE_RECT);
        assert!(layout.clip.is_none());
        assert!(layout.dashboard.is_none());
        assert!(layout.vol_idle.is_none());
        assert!(layout.vol_bar.is_none());

        // Nothing painted outside the Watch B sprite cell (including 1 px border margin).
        let total = ink(&canvas, Rect::new(0.0, 0.0, width as f32, height as f32));
        assert_eq!(total, ink(&canvas, layout.face));
    }

    #[test]
    fn twelve_hour_worst_case_strings_fit_inside_face_in_all_appearances() {
        let worst_times = [
            LocalTime {
                year: 2026,
                month: 12,
                day: 28,
                hour: 10,
                minute: 0,
                second: 0,
            },
            LocalTime {
                year: 2026,
                month: 12,
                day: 28,
                hour: 0,
                minute: 0,
                second: 0,
            },
            LocalTime {
                year: 2026,
                month: 12,
                day: 28,
                hour: 12,
                minute: 58,
                second: 0,
            },
            LocalTime {
                year: 2026,
                month: 12,
                day: 28,
                hour: 22,
                minute: 0,
                second: 0,
            },
        ];
        for appearance in Appearance::ALL {
            let mut fonts = Fonts::with_set(appearance.font_category().set()).unwrap();
            for time in worst_times {
                for clock in [ClockFormat::H12, ClockFormat::H24] {
                    let content = FaceContent {
                        time,
                        clock,
                        battery: Some(HeadsetBattery {
                            level: 1.0,
                            charging: true,
                        }),
                        clip: Some(ClipBadge {
                            recording: true,
                            paused: false,
                            saving: true,
                            buffered_s: 30,
                        }),
                        unread_notifications: 16,
                        ..FaceContent::sample()
                    };
                    let (canvas, layout) = paint(&mut fonts, appearance, &content);
                    // No ink inside the 2 px transparent margin around the sprite source rect.
                    let top_border = Rect::new(0.0, 0.0, layout.face.w, 1.5);
                    let bottom_border = Rect::new(0.0, layout.face.h - 1.5, layout.face.w, 1.5);
                    assert_eq!(
                        ink(&canvas, top_border),
                        0,
                        "{appearance:?} {clock:?} leaked top"
                    );
                    assert_eq!(
                        ink(&canvas, bottom_border),
                        0,
                        "{appearance:?} {clock:?} leaked bottom"
                    );
                    let total = ink(
                        &canvas,
                        Rect::new(0.0, 0.0, ATLAS_SIZE.0 as f32, ATLAS_SIZE.1 as f32),
                    );
                    let cells = ink(&canvas, layout.face) + ink(&canvas, layout.clip.unwrap());
                    assert_eq!(
                        total, cells,
                        "{appearance:?} {clock:?} leaked outside Watch B + Clip cells"
                    );
                }
            }
        }
    }

    #[test]
    fn face_changes_with_the_minute_format_and_battery_only() {
        let mut fonts = Fonts::with_set(Appearance::Nacar.font_category().set()).unwrap();
        let sample = FaceContent::sample();
        let hash = |fonts: &mut Fonts, content: &FaceContent| {
            canvas_hash(&paint(fonts, Appearance::Nacar, content).0)
        };
        let base = hash(&mut fonts, &sample);
        let later_second = FaceContent {
            time: LocalTime {
                second: 50,
                ..sample.time
            },
            ..sample.clone()
        };
        assert!(sample.looks_like(&later_second));
        assert_eq!(base, hash(&mut fonts, &later_second));

        let next_minute = FaceContent {
            time: LocalTime::utc(1_795_530_727 + 60),
            ..sample.clone()
        };
        let twelve = FaceContent {
            clock: ClockFormat::H12,
            ..sample.clone()
        };
        let charging = FaceContent {
            battery: Some(HeadsetBattery {
                level: 0.82,
                charging: true,
            }),
            ..sample.clone()
        };
        let unknown = FaceContent {
            battery: None,
            ..sample.clone()
        };
        for other in [&next_minute, &twelve, &charging, &unknown] {
            assert!(!sample.looks_like(other));
            assert_ne!(base, hash(&mut fonts, other), "{other:?}");
        }
        assert!(
            paint(&mut fonts, Appearance::Nacar, &unknown)
                .0
                .pixel(180, 30)[3]
                > 0
        );
    }

    #[test]
    fn thread_publishes_an_atlas_and_stops() {
        let thread = WatchFaceThread::spawn(Appearance::Nacar, ClockFormat::H24, None).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let atlas = loop {
            if let Some(atlas) = thread.latest() {
                break atlas;
            }
            assert!(Instant::now() < deadline, "no atlas");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(atlas.image.revision, 1);
        assert_eq!(
            atlas.image.rgba.len(),
            (ATLAS_SIZE.0 * ATLAS_SIZE.1 * 4) as usize
        );
        assert_eq!(atlas.appearance, Appearance::Nacar);

        // Settings change the look right away, not at the next minute.
        thread.set_style(Appearance::PinkBubblegum, ClockFormat::H12);
        let deadline = Instant::now() + Duration::from_secs(5);
        let repainted = loop {
            if let Some(atlas) = thread.latest_since(1) {
                break atlas;
            }
            assert!(Instant::now() < deadline, "no repaint");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(repainted.appearance, Appearance::PinkBubblegum);
        assert_ne!(repainted.image.rgba, atlas.image.rgba);
        drop(thread);
    }

    #[test]
    fn glance_unread_badge_stays_inside_safe_face_bounds() {
        let mut fonts = Fonts::with_set(Appearance::Nacar.font_category().set()).unwrap();
        let content = FaceContent {
            unread_notifications: 3,
            ..FaceContent::sample()
        };
        let (canvas, layout) = paint(&mut fonts, Appearance::Nacar, &content);
        assert!(ink(&canvas, layout.face) > 2_000);
        let corner = Rect::new(0.0, 0.0, layout.face.w, 1.5);
        assert_eq!(ink(&canvas, corner), 0);
    }

    #[test]
    fn expanded_dashboard_and_volume_b_hitboxes_and_all_appearances_render_cleanly() {
        let buttons = dashboard_buttons(false);
        let expected_len = if super::super::vision_watch::ENABLED {
            15
        } else {
            10
        };
        assert_eq!(buttons.len(), expected_len);
        for (rect, action) in buttons {
            let expected = match action {
                WatchDashboardAction::SetBrightness(_) => WatchDashboardAction::SetBrightness(60),
                other => other,
            };
            let hit = dashboard_hit_test(rect.center().x, rect.center().y, false);
            assert_eq!(hit, Some(expected), "{action:?}");
        }
        if super::super::vision_watch::ENABLED {
            let br = super::super::vision_watch::brightness_rect(false);
            assert_eq!(
                dashboard_hit_test(br.center().x, br.bottom() - 1.0, false),
                Some(WatchDashboardAction::SetBrightness(20))
            );
            assert_eq!(
                dashboard_hit_test(br.center().x, br.y + 1.0, false),
                Some(WatchDashboardAction::SetBrightness(100))
            );
            let vr = super::super::vision_watch::volume_rect(false);
            let dy = super::super::watch::DASHBOARD_ORIGIN_PX.y;
            assert_eq!(volume_from_bar_y(dy + vr.y + 12.0), 100);
            assert_eq!(volume_from_bar_y(dy + vr.center().y), 50);
            assert_eq!(volume_from_bar_y(dy + vr.bottom() - 12.0), 0);
        } else {
            assert_eq!(
                dashboard_hit_test(
                    BRIGHTNESS_SLIDER_RECT.x + 1.0,
                    BRIGHTNESS_SLIDER_RECT.center().y,
                    false
                ),
                Some(WatchDashboardAction::SetBrightness(20))
            );
            assert_eq!(
                dashboard_hit_test(
                    BRIGHTNESS_SLIDER_RECT.right() - 1.0,
                    BRIGHTNESS_SLIDER_RECT.center().y,
                    false
                ),
                Some(WatchDashboardAction::SetBrightness(100))
            );
            assert_eq!(volume_from_bar_y(VOL_BAR_TRACK_TOP_Y), 100);
            assert_eq!(
                volume_from_bar_y((VOL_BAR_TRACK_TOP_Y + VOL_BAR_TRACK_BOTTOM_Y) * 0.5),
                50
            );
            assert_eq!(volume_from_bar_y(VOL_BAR_TRACK_BOTTOM_Y), 0);
        }

        for (rect, action) in dashboard_buttons(true) {
            if matches!(
                action,
                WatchDashboardAction::InboxBack | WatchDashboardAction::InboxClear
            ) {
                assert_eq!(
                    dashboard_hit_test(rect.center().x, rect.center().y, true),
                    Some(action),
                    "{action:?}"
                );
            }
        }

        let telemetry = HostTelemetryState {
            cpu_percent: 42,
            gpu_percent: 68,
            vram_used_mb: 5_120,
            vram_total_mb: 8_192,
            host_fps_tenths: 900,
            tracker_count: 5,
            media_flags: snail_protocol::MEDIA_FLAG_HAS_MEDIA | snail_protocol::MEDIA_FLAG_PLAYING,
            media_app: "spotify".to_owned(),
            media_title: "Resonance".to_owned(),
            media_artist: "HOME".to_owned(),
            media_volume_pct: 75,
            ..HostTelemetryState::default()
        };
        let inbox_items: Vec<VrNotificationItem> = (1..=6)
            .map(|id| VrNotificationItem {
                id,
                timeout_ms: 4000,
                urgency: 1,
                app_name: "Discord".to_owned(),
                title: format!("Ping {id}"),
                body: format!("Join VR? #{id}"),
                received_at: Instant::now(),
            })
            .collect();
        let list_r = active_inbox_list_rect();
        let row_pitch = if super::super::vision_watch::ENABLED {
            super::super::vision_watch::INBOX_ROW_PITCH
        } else {
            INBOX_ROW_PITCH
        };
        assert!(inbox_max_scroll(6) > 40.0);
        assert!(inbox_max_scroll(8) > 70.0);
        assert_eq!(
            inbox_row_at(Point::new(100.0, list_r.y + 10.0), 0.0, &inbox_items),
            Some(1)
        );
        assert_eq!(
            inbox_row_at(
                Point::new(100.0, list_r.y + 10.0),
                row_pitch * 2.0,
                &inbox_items
            ),
            Some(3)
        );

        for appearance in Appearance::ALL {
            let mut fonts = Fonts::with_set(appearance.font_category().set()).unwrap();
            for lang in [Language::English, Language::Spanish] {
                let label = quick_action_label(WatchDashboardAction::OpenInbox, lang);
                assert!(
                    fonts.measure(TextStyle::new(13.0, Weight::Bold, Color::WHITE), label) <= 132.0,
                    "{appearance:?} {lang:?} Notifications label too wide"
                );
            }
            let expanded = FaceContent {
                expanded: true,
                desktop_open: true,
                keyboard_open: true,
                settings_open: true,
                share_vrc_confirmed: true,
                brightness_pct: 65,
                unread_notifications: 16,
                telemetry: telemetry.clone(),
                hovered_action: Some(WatchDashboardAction::MediaPlayPause),
                ..FaceContent::sample()
            };
            let (canvas, layout) = paint(&mut fonts, appearance, &expanded);
            let rect = layout.dashboard.expect("dashboard rect");
            assert!(
                ink(&canvas, rect) > 50_000,
                "{appearance:?} dashboard empty"
            );
            assert!(ink(&canvas, layout.vol_idle.unwrap()) > 800);
            assert!(ink(&canvas, layout.vol_bar.unwrap()) > 3_000);
            assert!(ink(&canvas, layout.inbox_bubble.unwrap()) > 15_000);

            let inbox_view = FaceContent {
                expanded: true,
                inbox_open: true,
                inbox: inbox_items.clone(),
                inbox_scroll_px: 20,
                inbox_swipe: Some((2, 60)),
                ..FaceContent::sample()
            };
            let (inbox_canvas, inbox_layout) = paint(&mut fonts, appearance, &inbox_view);
            assert!(
                ink(&inbox_canvas, inbox_layout.inbox_bubble.unwrap()) > 25_000,
                "{appearance:?} inbox bubble empty"
            );
        }
    }
}

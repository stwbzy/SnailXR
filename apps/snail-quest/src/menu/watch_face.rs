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
use super::rocio::{paint_liquid, paint_pool};
use super::toast::sanitize_latin1;
use super::watch::{FACE_SIZE, WATCH_PX_PER_M};
use crate::overlay_ex::{HostTelemetryState, VrNotificationItem};
use crate::settings::{ClockFormat, WatchLayout};

/// Atlas of the watch layer (top 224 px Glance cells + bottom 488 px expanded dashboard).
pub(crate) const ATLAS_SIZE: (u32, u32) = (560, 740);
/// Expanded smartwatch dashboard sprite source rectangle inside `ATLAS_SIZE`.
pub(crate) const DASHBOARD_RECT: Rect = Rect::new(16.0, 228.0, 528.0, 488.0);
/// Round drop cells, and the drop diameter their content is drawn for.
const CELL: f32 = 96.0;
pub(crate) const CONTENT_DIAMETER: f32 = 84.0;
const CELLS_TOP: f32 = 124.0;
/// How often the headset battery is read (plan §5.3).
const BATTERY_POLL: Duration = Duration::from_secs(30);

/// Interactive actions on the expanded «Rocío» smartwatch dashboard.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WatchDashboardAction {
    MediaPrev,
    MediaPlayPause,
    MediaNext,
    VolDown,
    VolUp,
    ToggleMute,
    ShareToVrc,
    ToggleDesktop,
    ToggleKeyboard,
    Recenter,
    ToggleMenu,
    BrightnessDown,
    BrightnessUp,
    OpenInbox,
    CloseDashboard,
    InboxBack,
    InboxClear,
}

/// The «Clip» drop of the watch (RFC-0010 R8), shown while clips are on.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ClipBadge {
    /// The PC's replay buffer is recording.
    pub recording: bool,
    /// A clip is being written.
    pub saving: bool,
}

/// What the face shows.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FaceContent {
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
    pub desktop_open: bool,
    pub keyboard_open: bool,
    pub share_vrc_confirmed: bool,
    pub inbox: Vec<VrNotificationItem>,
    pub hovered_action: Option<WatchDashboardAction>,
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
        let layout_unchanged = if !self.expanded
            && !other.expanded
            && matches!(self.layout, WatchLayout::Standard | WatchLayout::Compact)
            && matches!(other.layout, WatchLayout::Standard | WatchLayout::Compact)
        {
            self.unread_notifications == other.unread_notifications
        } else {
            self.telemetry == other.telemetry
                && self.inbox_open == other.inbox_open
                && self.desktop_open == other.desktop_open
                && self.keyboard_open == other.keyboard_open
                && self.share_vrc_confirmed == other.share_vrc_confirmed
                && self.inbox == other.inbox
                && self.unread_notifications == other.unread_notifications
                && self.hovered_action == other.hovered_action
        };
        self.time.same_minute(other.time)
            && self.clock == other.clock
            && battery(self) == battery(other)
            && self.clip == other.clip
            && self.layout == other.layout
            && self.language == other.language
            && self.expanded == other.expanded
            && layout_unchanged
    }

    #[cfg(test)]
    pub(crate) fn sample() -> Self {
        Self {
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
            desktop_open: false,
            keyboard_open: false,
            share_vrc_confirmed: false,
            inbox: Vec::new(),
            hovered_action: None,
        }
    }
}

/// Where each picture is in the atlas; `battery` is `None` without a
/// reading (the drop is then not drawn, plan §5.4 spirit: never invent).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FaceLayout {
    pub face: Rect,
    pub battery: Option<Rect>,
    pub monitor: Rect,
    /// The «Clip» drop, only while clips are on.
    pub clip: Option<Rect>,
    /// Expanded dashboard rect (`Some(DASHBOARD_RECT)` when `expanded`).
    pub dashboard: Option<Rect>,
}

/// Paints the watch pictures of `appearance`.
pub(crate) fn paint(
    fonts: &mut Fonts,
    appearance: Appearance,
    content: &FaceContent,
) -> (Canvas, FaceLayout) {
    let (width, height) = ATLAS_SIZE;
    let mut canvas = Canvas::new(width, height);
    let theme = appearance.theme();
    let ink = appearance.on_liquid();

    // Face: the digits and the tiny date, sized like the liquid pill.
    let face = Rect::new(
        0.0,
        0.0,
        (FACE_SIZE.x * WATCH_PX_PER_M).round(),
        (FACE_SIZE.y * WATCH_PX_PER_M).round(),
    );
    let time = content.time.time_text(content.clock);
    let suffix = content.time.meridiem(content.clock);
    let gap = 6.0;
    let base_digits = if suffix.is_some() { 50.0 } else { 62.0 };
    let base_meridiem = 20.0;
    let max_width = face.w - 24.0;
    let mut digits = TextStyle::new(base_digits, Weight::Bold, ink).display();
    let mut meridiem = TextStyle::new(base_meridiem, Weight::Bold, ink).display();
    let mut time_width = fonts.measure(digits, &time);
    let mut suffix_width = suffix.map_or(0.0, |text| gap + fonts.measure(meridiem, text));
    let total_width = time_width + suffix_width;
    if total_width > max_width && total_width > 0.0 {
        let scale = (max_width / total_width).clamp(0.5, 1.0);
        digits.size = (base_digits * scale).floor().max(28.0);
        meridiem.size = (base_meridiem * scale).floor().max(14.0);
        time_width = fonts.measure(digits, &time);
        suffix_width = suffix.map_or(0.0, |text| gap + fonts.measure(meridiem, text));
    }
    let digits_box = Rect::new(face.x, face.y + 14.0, face.w, 66.0);
    let baseline =
        (digits_box.y + (digits_box.h + fonts.line_metrics(digits).cap_height) * 0.5).round();
    let x = (face.x + (face.w - time_width - suffix_width) * 0.5).round();
    let pen = fonts.draw(&mut canvas, digits, x, baseline, &time);
    if let Some(text) = suffix {
        fonts.draw(&mut canvas, meridiem, (pen + gap).round(), baseline, text);
    }
    let sub_rect = Rect::new(face.x + 12.0, face.y + 80.0, face.w - 24.0, 24.0);
    let sub_color = ink.with_alpha(205);
    match content.layout {
        WatchLayout::Standard | WatchLayout::Compact => {
            let date = TextStyle::new(19.0, Weight::Medium, sub_color);
            fonts.draw_in(
                &mut canvas,
                date,
                sub_rect,
                Align::Center,
                &content.time.date_text(),
            );
        }
        WatchLayout::Music => {
            let text = if content.telemetry.has_media() && !content.telemetry.media_title.is_empty()
            {
                sanitize_latin1(&content.telemetry.media_title)
            } else {
                TextId::NoMediaPlaying.text(content.language).to_owned()
            };
            let style = TextStyle::new(17.0, Weight::Medium, sub_color);
            let fit = fonts.ellipsize(style, &text, sub_rect.w);
            fonts.draw_in(&mut canvas, style, sub_rect, Align::Center, &fit);
        }
        WatchLayout::Performance => {
            let fps = if content.telemetry.host_fps_tenths > 0 {
                format!("{}", content.telemetry.host_fps_tenths / 10)
            } else {
                "--".to_owned()
            };
            let cpu = if content.telemetry.cpu_percent <= 100 {
                format!("{}%", content.telemetry.cpu_percent)
            } else {
                "--".to_owned()
            };
            let gpu = if content.telemetry.gpu_percent <= 100 {
                format!("{}%", content.telemetry.gpu_percent)
            } else {
                "--".to_owned()
            };
            let line = format!("{fps}f · C {cpu} · G {gpu}");
            let style = TextStyle::new(16.0, Weight::Bold, sub_color);
            let fit = fonts.ellipsize(style, &line, sub_rect.w);
            fonts.draw_in(&mut canvas, style, sub_rect, Align::Center, &fit);
        }
    }
    if content.unread_notifications > 0 {
        let pill = Rect::new(face.center().x - 14.0, face.y + 8.0, 28.0, 5.0);
        canvas.fill_rounded_rect(pill, 2.5, theme.accent);
    }

    // Battery drop: level ring, percent, and a bolt while charging.
    let battery = content.battery.map(|battery| {
        let cell = Rect::new(0.0, CELLS_TOP, CELL, CELL);
        let center = cell.center();
        let radius = CONTENT_DIAMETER * 0.5 - 10.0;
        canvas.stroke_arc(center, radius, 5.0, 0.0, 1.0, ink.with_alpha(60));
        if battery.level > 0.0 {
            canvas.stroke_arc(
                center,
                radius,
                5.0,
                0.0,
                battery.level.clamp(0.0, 1.0),
                battery_color(&theme, battery.level),
            );
        }
        let percent = TextStyle::new(22.0, Weight::Bold, ink).display();
        let lift = if battery.charging { 5.0 } else { 0.0 };
        fonts.draw_in(
            &mut canvas,
            percent,
            Rect::new(cell.x, center.y - 14.0 - lift, cell.w, 28.0),
            Align::Center,
            &battery.percent().to_string(),
        );
        if battery.charging {
            draw_icon(
                &mut canvas,
                Icon::Bolt,
                Point::new(center.x, center.y + 15.0),
                14.0,
                battery_color(&theme, battery.level),
            );
        }
        cell
    });

    // Monitor drop.
    let monitor = Rect::new(CELL + 8.0, CELLS_TOP, CELL, CELL);
    draw_icon(&mut canvas, Icon::Monitor, monitor.center(), 46.0, ink);

    // Clip drop: the record icon, red while recording, a ring while saving.
    let clip = content.clip.map(|badge| {
        let cell = Rect::new(2.0 * (CELL + 8.0), CELLS_TOP, CELL, CELL);
        let center = cell.center();
        let color = if badge.recording { theme.danger } else { ink };
        draw_icon(&mut canvas, Icon::Clip, center, 44.0, color);
        if badge.saving {
            canvas.stroke_arc(center, CONTENT_DIAMETER * 0.5 - 6.0, 4.0, 0.0, 0.7, ink);
        }
        cell
    });

    let dashboard = if content.expanded {
        paint_dashboard(&mut canvas, fonts, appearance, content);
        Some(DASHBOARD_RECT)
    } else {
        None
    };

    (
        canvas,
        FaceLayout {
            face,
            battery,
            monitor,
            clip,
            dashboard,
        },
    )
}

/// Interactive button hitboxes in `[0..528, 0..488]` local dashboard pixels.
pub(crate) fn dashboard_buttons(inbox_open: bool) -> Vec<(Rect, WatchDashboardAction)> {
    let mut out = Vec::with_capacity(16);
    if inbox_open {
        out.push((
            Rect::new(24.0, 88.0, 120.0, 42.0),
            WatchDashboardAction::InboxBack,
        ));
        out.push((
            Rect::new(384.0, 88.0, 120.0, 42.0),
            WatchDashboardAction::InboxClear,
        ));
        return out;
    }

    // Media transport + player volume + Share-to-VRC row inside the Now Playing pool (y = 192..236).
    let btn_y = 192.0_f32;
    let btn_h = 44.0_f32;
    out.push((
        Rect::new(28.0, btn_y, 48.0, btn_h),
        WatchDashboardAction::MediaPrev,
    ));
    out.push((
        Rect::new(82.0, btn_y, 62.0, btn_h),
        WatchDashboardAction::MediaPlayPause,
    ));
    out.push((
        Rect::new(150.0, btn_y, 48.0, btn_h),
        WatchDashboardAction::MediaNext,
    ));
    out.push((
        Rect::new(212.0, btn_y, 42.0, btn_h),
        WatchDashboardAction::VolDown,
    ));
    out.push((
        Rect::new(260.0, btn_y, 44.0, btn_h),
        WatchDashboardAction::ToggleMute,
    ));
    out.push((
        Rect::new(310.0, btn_y, 42.0, btn_h),
        WatchDashboardAction::VolUp,
    ));
    out.push((
        Rect::new(364.0, btn_y, 132.0, btn_h),
        WatchDashboardAction::ShareToVrc,
    ));

    // 2x4 organic «Rocío» quick-action drops (y = 264..456).
    let grid_x = 24.0_f32;
    let grid_y = 264.0_f32;
    let cell_w = 114.0_f32;
    let cell_h = 92.0_f32;
    let gap = 8.0_f32;
    let actions = [
        WatchDashboardAction::ToggleDesktop,
        WatchDashboardAction::ToggleKeyboard,
        WatchDashboardAction::Recenter,
        WatchDashboardAction::ToggleMenu,
        WatchDashboardAction::BrightnessDown,
        WatchDashboardAction::BrightnessUp,
        WatchDashboardAction::OpenInbox,
        WatchDashboardAction::CloseDashboard,
    ];
    for (idx, action) in actions.into_iter().enumerate() {
        let col = (idx % 4) as f32;
        let row = (idx / 4) as f32;
        out.push((
            Rect::new(
                grid_x + col * (cell_w + gap),
                grid_y + row * (cell_h + gap),
                cell_w,
                cell_h,
            ),
            action,
        ));
    }
    out
}

pub(crate) fn dashboard_hit_test(
    local_px_x: f32,
    local_px_y: f32,
    inbox_open: bool,
) -> Option<WatchDashboardAction> {
    let pt = Point::new(local_px_x, local_px_y);
    dashboard_buttons(inbox_open)
        .into_iter()
        .find(|(rect, _)| rect.contains(pt))
        .map(|(_, action)| action)
}

fn quick_action_label(action: WatchDashboardAction, lang: Language) -> &'static str {
    match (action, lang) {
        (WatchDashboardAction::ToggleDesktop, Language::English) => "Screen",
        (WatchDashboardAction::ToggleDesktop, Language::Spanish) => "Pantalla",
        (WatchDashboardAction::ToggleKeyboard, Language::English) => "Keys",
        (WatchDashboardAction::ToggleKeyboard, Language::Spanish) => "Teclas",
        (WatchDashboardAction::Recenter, Language::English) => "Center",
        (WatchDashboardAction::Recenter, Language::Spanish) => "Centrar",
        (WatchDashboardAction::ToggleMenu, Language::English) => "Menu",
        (WatchDashboardAction::ToggleMenu, Language::Spanish) => "Menú",
        (WatchDashboardAction::BrightnessDown, Language::English) => "Dim",
        (WatchDashboardAction::BrightnessDown, Language::Spanish) => "Brillo -",
        (WatchDashboardAction::BrightnessUp, Language::English) => "Bright",
        (WatchDashboardAction::BrightnessUp, Language::Spanish) => "Brillo +",
        (WatchDashboardAction::OpenInbox, Language::English) => "Alerts",
        (WatchDashboardAction::OpenInbox, Language::Spanish) => "Avisos",
        (WatchDashboardAction::CloseDashboard, Language::English) => "Close",
        (WatchDashboardAction::CloseDashboard, Language::Spanish) => "Cerrar",
        _ => "",
    }
}

fn paint_telemetry_bar(canvas: &mut Canvas, theme: &Theme, bar: Rect, pct: Option<u8>) {
    paint_pool(canvas, theme, bar, bar.h * 0.5);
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

fn paint_dashboard(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    appearance: Appearance,
    content: &FaceContent,
) {
    let theme = appearance.theme();
    let ox = DASHBOARD_RECT.x;
    let oy = DASHBOARD_RECT.y;
    let dw = DASHBOARD_RECT.w;
    let shift = |r: Rect| Rect::new(ox + r.x, oy + r.y, r.w, r.h);

    // Inner frosted «Rocío» lens plate framed inside the outer liquid drop.
    let plate = DASHBOARD_RECT.inset(10.0);
    canvas.fill_rounded_rect(plate, 34.0, appearance.lens_plate());
    canvas.stroke_rounded_rect(plate, 34.0, 1.5, theme.liquid_rim.with_alpha(95));
    let sheen = Rect::new(plate.x + 28.0, plate.y + 4.0, plate.w - 56.0, 2.5);
    canvas.fill_rounded_rect(sheen, 1.25, Color::WHITE.with_alpha(55));

    // Header: crisp clock + date on the left, headset battery + FPS + FBT pill on the right.
    let time_str = content.time.time_text(content.clock);
    let suffix = content.time.meridiem(content.clock).unwrap_or("");
    let clock_full = if suffix.is_empty() {
        time_str
    } else {
        format!("{time_str} {suffix}")
    };
    let clock_style = TextStyle::new(32.0, Weight::Bold, theme.text).display();
    let clock_fit = fonts.ellipsize(clock_style, &clock_full, 184.0);
    fonts.draw_in(
        canvas,
        clock_style,
        Rect::new(ox + 26.0, oy + 19.0, 184.0, 34.0),
        Align::Start,
        &clock_fit,
    );
    fonts.draw_in(
        canvas,
        TextStyle::new(14.0, Weight::Medium, theme.text_dim),
        Rect::new(ox + 26.0, oy + 53.0, 184.0, 18.0),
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
        let fbt_style = TextStyle::new(14.0, Weight::Bold, theme.accent_ink);
        let text_w = fonts.measure(fbt_style, &fbt_text);
        let pill_w = (text_w + 18.0).clamp(54.0, 118.0);
        let pill = Rect::new(right_edge - pill_w, oy + 24.0, pill_w, 28.0);
        paint_pool(canvas, &theme, pill, 14.0);
        let fbt_fit = fonts.ellipsize(fbt_style, &fbt_text, pill.w - 12.0);
        fonts.draw_in(canvas, fbt_style, pill, Align::Center, &fbt_fit);
        right_edge = pill.x - 10.0;
    }
    let bat_text = content
        .battery
        .map_or_else(|| "--%".to_owned(), |b| format!("{}%", b.percent()));
    let right_meta = format!("{bat_text} · {fps_str}");
    let meta_style = TextStyle::new(17.0, Weight::Bold, theme.text);
    let meta_w = fonts
        .measure(meta_style, &right_meta)
        .min(right_edge - (ox + 214.0));
    let meta_rect = Rect::new(right_edge - meta_w, oy + 22.0, meta_w, 30.0);
    fonts.draw_in(canvas, meta_style, meta_rect, Align::End, &right_meta);
    if let Some(bat) = content.battery {
        canvas.fill_circle(
            Point::new(meta_rect.x - 10.0, meta_rect.center().y),
            4.5,
            battery_color(&theme, bat.level),
        );
    }

    if content.inbox_open {
        let divider = Rect::new(ox + 24.0, oy + 76.0, dw - 48.0, 1.0);
        canvas.fill_rounded_rect(divider, 0.5, theme.border.with_alpha(120));

        fonts.draw_in(
            canvas,
            TextStyle::new(21.0, Weight::Bold, theme.text),
            Rect::new(ox + 150.0, oy + 92.0, 228.0, 34.0),
            Align::Center,
            TextId::NotificationsTitle.text(content.language),
        );

        for (local_r, action) in dashboard_buttons(true) {
            let r = shift(local_r);
            let hovered = content.hovered_action == Some(action);
            let is_clear = action == WatchDashboardAction::InboxClear;
            let radius = r.h * 0.5;
            let fg = if hovered && is_clear {
                canvas.fill_rounded_rect(r, radius, theme.danger.with_alpha(220));
                theme.on_accent
            } else if hovered {
                paint_liquid(canvas, &theme, r, radius);
                theme.liquid_ink
            } else {
                paint_pool(canvas, &theme, r, radius);
                if is_clear {
                    theme.danger
                } else {
                    theme.text
                }
            };
            let label = match action {
                WatchDashboardAction::InboxBack => TextId::Back.text(content.language),
                WatchDashboardAction::InboxClear => TextId::ClearAll.text(content.language),
                _ => "",
            };
            fonts.draw_in(
                canvas,
                TextStyle::new(18.0, Weight::Bold, fg),
                r,
                Align::Center,
                label,
            );
        }

        if content.inbox.is_empty() {
            let empty_pool = Rect::new(ox + 24.0, oy + 148.0, dw - 48.0, 304.0);
            paint_pool(canvas, &theme, empty_pool, 22.0);
            fonts.draw_in(
                canvas,
                TextStyle::new(19.0, Weight::Medium, theme.text_dim),
                empty_pool.inset(20.0),
                Align::Center,
                TextId::NotificationsEmpty.text(content.language),
            );
        } else {
            for (idx, item) in content.inbox.iter().take(5).enumerate() {
                let row = Rect::new(ox + 24.0, oy + 144.0 + idx as f32 * 64.0, dw - 48.0, 56.0);
                paint_pool(canvas, &theme, row, 16.0);
                let title = sanitize_latin1(&format!("{} - {}", item.app_name, item.title));
                let t_style = TextStyle::new(16.0, Weight::Bold, theme.text);
                let t_fit = fonts.ellipsize(t_style, &title, row.w - 24.0);
                fonts.draw_in(
                    canvas,
                    t_style,
                    Rect::new(row.x + 12.0, row.y + 7.0, row.w - 24.0, 22.0),
                    Align::Start,
                    &t_fit,
                );
                let body = sanitize_latin1(&item.body);
                let b_style = TextStyle::new(14.0, Weight::Medium, theme.text_dim);
                let b_fit = fonts.ellipsize(b_style, &body, row.w - 24.0);
                fonts.draw_in(
                    canvas,
                    b_style,
                    Rect::new(row.x + 12.0, row.y + 30.0, row.w - 24.0, 20.0),
                    Align::Start,
                    &b_fit,
                );
            }
        }
        return;
    }

    // Telemetry strip: subtle divider + CPU / GPU / VRAM metrics with slim load hairlines.
    let divider = Rect::new(ox + 24.0, oy + 74.0, dw - 48.0, 1.0);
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
        format!(
            "{:.1}/{:.1}G",
            f32::from(content.telemetry.vram_used_mb) / 1024.0,
            f32::from(content.telemetry.vram_total_mb) / 1024.0
        )
    } else {
        "--".to_owned()
    };

    let stats = [
        (ox + 26.0, 146.0_f32, format!("CPU {cpu_s}"), cpu_pct),
        (ox + 188.0, 146.0_f32, format!("GPU {gpu_s}"), gpu_pct),
        (
            ox + 350.0,
            152.0_f32,
            format!("{} {vram_s}", TextId::VramLabel.text(content.language)),
            vram_pct,
        ),
    ];
    let stat_style = TextStyle::new(15.0, Weight::Bold, theme.text);
    for (sx, sw, label, pct) in stats {
        let fit = fonts.ellipsize(stat_style, &label, sw);
        fonts.draw_in(
            canvas,
            stat_style,
            Rect::new(sx, oy + 78.0, sw, 20.0),
            Align::Start,
            &fit,
        );
        paint_telemetry_bar(canvas, &theme, Rect::new(sx, oy + 100.0, sw, 3.0), pct);
    }

    // Unified sunken Now Playing pool (y = 110..248 local).
    let media_pool = Rect::new(ox + 22.0, oy + 110.0, dw - 44.0, 138.0);
    paint_pool(canvas, &theme, media_pool, 22.0);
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

    let show_vol = content.telemetry.media_volume_pct <= 100 || content.telemetry.is_muted();
    let vol_reserve = if show_vol { 76.0 } else { 0.0 };
    let t_style = TextStyle::new(
        20.0,
        Weight::Bold,
        if has_media {
            theme.text
        } else {
            theme.text_dim
        },
    );
    let t_max = media_pool.w - 32.0 - vol_reserve;
    let t_fit = fonts.ellipsize(t_style, &title_text, t_max);
    fonts.draw_in(
        canvas,
        t_style,
        Rect::new(media_pool.x + 16.0, media_pool.y + 11.0, t_max, 26.0),
        Align::Start,
        &t_fit,
    );
    if show_vol {
        let vol_label = if content.telemetry.is_muted() {
            "Mute".to_owned()
        } else {
            format!("{}%", content.telemetry.media_volume_pct)
        };
        let vol_color = if content.telemetry.is_muted() {
            theme.warning
        } else {
            theme.text_dim
        };
        fonts.draw_in(
            canvas,
            TextStyle::new(15.0, Weight::Bold, vol_color),
            Rect::new(media_pool.right() - 86.0, media_pool.y + 13.0, 70.0, 22.0),
            Align::End,
            &vol_label,
        );
    }
    if !artist_text.is_empty() {
        let a_style = TextStyle::new(15.0, Weight::Medium, theme.text_dim);
        let a_fit = fonts.ellipsize(a_style, &artist_text, media_pool.w - 32.0);
        fonts.draw_in(
            canvas,
            a_style,
            Rect::new(
                media_pool.x + 16.0,
                media_pool.y + 39.0,
                media_pool.w - 32.0,
                22.0,
            ),
            Align::Start,
            &a_fit,
        );
    }

    // Subtle hairline separator between transport and player volume inside media pool.
    let media_sep = Rect::new(ox + 204.5, oy + 199.0, 1.5, 30.0);
    canvas.fill_rounded_rect(media_sep, 0.75, theme.border.with_alpha(105));

    for (local_r, action) in dashboard_buttons(false) {
        let r = shift(local_r);
        let hovered = content.hovered_action == Some(action);
        match action {
            WatchDashboardAction::MediaPrev
            | WatchDashboardAction::MediaNext
            | WatchDashboardAction::VolDown
            | WatchDashboardAction::ToggleMute
            | WatchDashboardAction::VolUp => {
                let is_muted_btn =
                    action == WatchDashboardAction::ToggleMute && content.telemetry.is_muted();
                let fg = if hovered {
                    canvas.fill_rounded_rect(r, r.h * 0.5, theme.surface_hover);
                    canvas.stroke_rounded_rect(r, r.h * 0.5, 1.5, theme.liquid_rim.with_alpha(170));
                    theme.text
                } else {
                    canvas.fill_rounded_rect(r, r.h * 0.5, theme.surface.with_alpha(150));
                    if is_muted_btn {
                        theme.warning
                    } else {
                        theme.text
                    }
                };
                match action {
                    WatchDashboardAction::MediaPrev => {
                        draw_icon(canvas, Icon::SkipPrev, r.center(), 22.0, fg);
                    }
                    WatchDashboardAction::MediaNext => {
                        draw_icon(canvas, Icon::SkipNext, r.center(), 22.0, fg);
                    }
                    WatchDashboardAction::VolDown => {
                        draw_icon(canvas, Icon::Minus, r.center(), 20.0, fg);
                    }
                    WatchDashboardAction::VolUp => {
                        draw_icon(canvas, Icon::Plus, r.center(), 20.0, fg);
                    }
                    WatchDashboardAction::ToggleMute => {
                        draw_icon(
                            canvas,
                            if content.telemetry.is_muted() {
                                Icon::VolumeMute
                            } else {
                                Icon::Audio
                            },
                            r.center(),
                            22.0,
                            fg,
                        );
                    }
                    _ => {}
                }
            }
            WatchDashboardAction::MediaPlayPause => {
                paint_liquid(canvas, &theme, r, r.h * 0.5);
                if hovered {
                    canvas.fill_rounded_rect(r, r.h * 0.5, Color::WHITE.with_alpha(32));
                }
                draw_icon(
                    canvas,
                    if content.telemetry.is_playing() {
                        Icon::Pause
                    } else {
                        Icon::Play
                    },
                    r.center(),
                    24.0,
                    theme.liquid_ink,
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
                        20.0,
                        theme.on_accent,
                    );
                    fonts.draw_in(
                        canvas,
                        TextStyle::new(17.0, Weight::Bold, theme.on_accent),
                        Rect::new(r.x + 48.0, r.y, r.w - 56.0, r.h),
                        Align::Start,
                        "OK",
                    );
                } else {
                    let fg = if hovered {
                        canvas.fill_rounded_rect(r, radius, theme.surface_hover);
                        canvas.stroke_rounded_rect(r, radius, 1.5, theme.liquid_rim);
                        theme.text
                    } else {
                        canvas.fill_rounded_rect(r, radius, theme.surface.with_alpha(200));
                        canvas.stroke_rounded_rect(r, radius, 1.0, theme.border.with_alpha(120));
                        theme.text
                    };
                    draw_icon(
                        canvas,
                        Icon::Chat,
                        Point::new(r.x + 28.0, r.center().y),
                        20.0,
                        fg,
                    );
                    fonts.draw_in(
                        canvas,
                        TextStyle::new(17.0, Weight::Bold, fg),
                        Rect::new(r.x + 46.0, r.y, r.w - 54.0, r.h),
                        Align::Start,
                        "VRC",
                    );
                }
            }
            WatchDashboardAction::ToggleDesktop
            | WatchDashboardAction::ToggleKeyboard
            | WatchDashboardAction::Recenter
            | WatchDashboardAction::ToggleMenu
            | WatchDashboardAction::BrightnessDown
            | WatchDashboardAction::BrightnessUp
            | WatchDashboardAction::OpenInbox
            | WatchDashboardAction::CloseDashboard => {
                let is_close = action == WatchDashboardAction::CloseDashboard;
                let active = matches!(
                    (action, content.desktop_open, content.keyboard_open),
                    (WatchDashboardAction::ToggleDesktop, true, _)
                        | (WatchDashboardAction::ToggleKeyboard, _, true)
                );
                let drop_d = 56.0_f32;
                let drop_r = drop_d * 0.5;
                let drop_center = Point::new(r.center().x, r.y + 4.0 + drop_r);
                let drop_rect = Rect::new(
                    drop_center.x - drop_r,
                    drop_center.y - drop_r,
                    drop_d,
                    drop_d,
                );

                let (icon_fg, label_fg, label_weight) = if active {
                    paint_liquid(canvas, &theme, drop_rect, drop_r);
                    if hovered {
                        canvas.fill_circle(drop_center, drop_r, Color::WHITE.with_alpha(28));
                    }
                    (theme.liquid_ink, theme.text, Weight::Bold)
                } else if is_close && hovered {
                    canvas.fill_circle(drop_center, drop_r, theme.danger.with_alpha(220));
                    (theme.on_accent, theme.danger, Weight::Bold)
                } else if hovered {
                    canvas.fill_circle(drop_center, drop_r, theme.surface_hover);
                    canvas.stroke_rounded_rect(drop_rect, drop_r, 1.5, theme.liquid_rim);
                    (theme.text, theme.text, Weight::Bold)
                } else {
                    canvas.fill_circle(drop_center, drop_r, theme.surface);
                    canvas.stroke_rounded_rect(drop_rect, drop_r, 1.0, theme.border.with_alpha(90));
                    (
                        if is_close { theme.danger } else { theme.text },
                        theme.text_dim,
                        Weight::Medium,
                    )
                };

                match action {
                    WatchDashboardAction::ToggleDesktop => {
                        draw_icon(canvas, Icon::Monitor, drop_center, 28.0, icon_fg);
                    }
                    WatchDashboardAction::ToggleKeyboard => {
                        draw_icon(canvas, Icon::Keyboard, drop_center, 28.0, icon_fg);
                    }
                    WatchDashboardAction::Recenter => {
                        draw_icon(canvas, Icon::Recenter, drop_center, 28.0, icon_fg);
                    }
                    WatchDashboardAction::ToggleMenu => {
                        draw_icon(canvas, Icon::Settings, drop_center, 28.0, icon_fg);
                    }
                    WatchDashboardAction::BrightnessDown => {
                        draw_icon(
                            canvas,
                            Icon::Drop,
                            Point::new(drop_center.x - 10.0, drop_center.y),
                            20.0,
                            icon_fg,
                        );
                        draw_icon(
                            canvas,
                            Icon::Minus,
                            Point::new(drop_center.x + 11.0, drop_center.y),
                            14.0,
                            icon_fg,
                        );
                    }
                    WatchDashboardAction::BrightnessUp => {
                        draw_icon(
                            canvas,
                            Icon::Drop,
                            Point::new(drop_center.x - 10.0, drop_center.y),
                            20.0,
                            icon_fg,
                        );
                        draw_icon(
                            canvas,
                            Icon::Plus,
                            Point::new(drop_center.x + 11.0, drop_center.y),
                            14.0,
                            icon_fg,
                        );
                    }
                    WatchDashboardAction::OpenInbox => {
                        draw_icon(canvas, Icon::Bell, drop_center, 28.0, icon_fg);
                        if content.unread_notifications > 0 {
                            let badge = Point::new(drop_center.x + 20.0, drop_center.y - 19.0);
                            canvas.fill_circle(badge, 12.0, appearance.lens_plate());
                            canvas.fill_circle(badge, 10.5, theme.danger);
                            let badge_txt = if content.unread_notifications > 99 {
                                "99+".to_owned()
                            } else {
                                content.unread_notifications.to_string()
                            };
                            fonts.draw_in(
                                canvas,
                                TextStyle::new(13.0, Weight::Bold, Color::WHITE),
                                Rect::new(badge.x - 12.0, badge.y - 9.0, 24.0, 18.0),
                                Align::Center,
                                &badge_txt,
                            );
                        }
                    }
                    WatchDashboardAction::CloseDashboard => {
                        draw_icon(canvas, Icon::Close, drop_center, 24.0, icon_fg);
                    }
                    _ => {}
                }

                let label = quick_action_label(action, content.language);
                let label_rect = Rect::new(r.x, r.y + 66.0, r.w, 22.0);
                let label_style = TextStyle::new(14.0, label_weight, label_fg);
                let fit = fonts.ellipsize(label_style, label, r.w - 4.0);
                fonts.draw_in(canvas, label_style, label_rect, Align::Center, &fit);
            }
            WatchDashboardAction::InboxBack | WatchDashboardAction::InboxClear => {}
        }
    }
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
    desktop_open: bool,
    keyboard_open: bool,
    share_vrc_confirmed: bool,
    telemetry: HostTelemetryState,
    unread_notifications: usize,
    inbox: Vec<VrNotificationItem>,
    hovered_action: Option<WatchDashboardAction>,
}

struct State {
    atlas: Option<WatchAtlas>,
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
                style: Style {
                    appearance,
                    clock,
                    clip: None,
                    layout: WatchLayout::Standard,
                    language: Language::English,
                    expanded: false,
                    inbox_open: false,
                    desktop_open: false,
                    keyboard_open: false,
                    share_vrc_confirmed: false,
                    telemetry: HostTelemetryState::default(),
                    unread_notifications: 0,
                    inbox: Vec::new(),
                    hovered_action: None,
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
        share_vrc_confirmed: bool,
        telemetry: HostTelemetryState,
        inbox: Vec<VrNotificationItem>,
        unread_notifications: usize,
        hovered_action: Option<WatchDashboardAction>,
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
            || state.style.share_vrc_confirmed != share_vrc_confirmed
            || state.style.telemetry != telemetry
            || state.style.inbox != inbox
            || state.style.unread_notifications != unread_notifications
            || state.style.hovered_action != hovered_action;
        if changed {
            state.style.layout = layout;
            state.style.language = language;
            state.style.expanded = expanded;
            state.style.inbox_open = inbox_open;
            state.style.desktop_open = desktop_open;
            state.style.keyboard_open = keyboard_open;
            state.style.share_vrc_confirmed = share_vrc_confirmed;
            state.style.telemetry = telemetry;
            state.style.inbox = inbox;
            state.style.unread_notifications = unread_notifications;
            state.style.hovered_action = hovered_action;
            self.shared.wake.notify_one();
        }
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
            desktop_open: style.desktop_open,
            keyboard_open: style.keyboard_open,
            share_vrc_confirmed: style.share_vrc_confirmed,
            inbox: style.inbox.clone(),
            hovered_action: style.hovered_action,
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
    fn atlas_holds_face_battery_and_monitor_inside_their_cells() {
        let mut fonts = Fonts::with_set(Appearance::Nacar.font_category().set()).unwrap();
        let (canvas, layout) = paint(&mut fonts, Appearance::Nacar, &FaceContent::sample());
        let (width, height) = ATLAS_SIZE;
        for rect in [layout.face, layout.battery.unwrap(), layout.monitor] {
            assert!(rect.right() <= width as f32 && rect.bottom() <= height as f32);
            assert!(ink(&canvas, rect) > 200, "{rect:?} has content");
        }
        assert_eq!(layout.face.w, 216.0);
        assert_eq!(layout.face.h, 120.0);
        // Nothing painted outside the cells.
        let total = ink(&canvas, Rect::new(0.0, 0.0, width as f32, height as f32));
        let cells: usize = [layout.face, layout.battery.unwrap(), layout.monitor]
            .iter()
            .map(|rect| ink(&canvas, *rect))
            .sum();
        assert_eq!(total, cells);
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
                            saving: true,
                        }),
                        ..FaceContent::sample()
                    };
                    let (canvas, layout) = paint(&mut fonts, appearance, &content);
                    // No ink in the 6 px left/right safety margin of the face pill.
                    let left_margin = Rect::new(0.0, 0.0, 6.0, layout.face.h);
                    let right_margin = Rect::new(layout.face.w - 6.0, 0.0, 6.0, layout.face.h);
                    assert_eq!(
                        ink(&canvas, left_margin),
                        0,
                        "{appearance:?} {clock:?} {:?} clipped left",
                        time.time_text(clock)
                    );
                    assert_eq!(
                        ink(&canvas, right_margin),
                        0,
                        "{appearance:?} {clock:?} {:?} clipped right",
                        time.time_text(clock)
                    );
                    let total = ink(
                        &canvas,
                        Rect::new(0.0, 0.0, ATLAS_SIZE.0 as f32, ATLAS_SIZE.1 as f32),
                    );
                    let cells: usize = [
                        layout.face,
                        layout.battery.unwrap(),
                        layout.monitor,
                        layout.clip.unwrap(),
                    ]
                    .iter()
                    .map(|rect| ink(&canvas, *rect))
                    .sum();
                    assert_eq!(
                        total, cells,
                        "{appearance:?} {clock:?} leaked outside cells"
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
        assert!(paint(&mut fonts, Appearance::Nacar, &unknown)
            .1
            .battery
            .is_none());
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
        assert!(atlas.layout.battery.is_none(), "no battery on the PC");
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
    fn glance_unread_pill_stays_inside_safe_face_bounds() {
        let mut fonts = Fonts::with_set(Appearance::Nacar.font_category().set()).unwrap();
        let content = FaceContent {
            unread_notifications: 3,
            ..FaceContent::sample()
        };
        let (canvas, layout) = paint(&mut fonts, Appearance::Nacar, &content);
        assert!(ink(&canvas, layout.face) > 200);
        // Unread pill sits centered near the top flat edge of the pill, away from curved corners.
        let top_center = Rect::new(
            layout.face.center().x - 14.0,
            layout.face.y + 8.0,
            28.0,
            5.0,
        );
        assert!(ink(&canvas, top_center) >= 100);
        let corner = Rect::new(layout.face.right() - 22.0, layout.face.y + 6.0, 14.0, 14.0);
        assert_eq!(ink(&canvas, corner), 0);
    }

    #[test]
    fn expanded_dashboard_hitboxes_and_all_appearances_render_cleanly() {
        for (rect, action) in dashboard_buttons(false) {
            assert_eq!(
                dashboard_hit_test(rect.center().x, rect.center().y, false),
                Some(action),
                "{action:?}"
            );
        }
        for (rect, action) in dashboard_buttons(true) {
            assert_eq!(
                dashboard_hit_test(rect.center().x, rect.center().y, true),
                Some(action),
                "{action:?}"
            );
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
        };
        let inbox_items = vec![VrNotificationItem {
            id: 1,
            timeout_ms: 4000,
            urgency: 1,
            app_name: "Discord".to_owned(),
            title: "Ping".to_owned(),
            body: "Join VR?".to_owned(),
            received_at: Instant::now(),
        }];

        for appearance in Appearance::ALL {
            let mut fonts = Fonts::with_set(appearance.font_category().set()).unwrap();
            let expanded = FaceContent {
                expanded: true,
                desktop_open: true,
                keyboard_open: true,
                share_vrc_confirmed: true,
                unread_notifications: 2,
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

            let inbox_view = FaceContent {
                expanded: true,
                inbox_open: true,
                inbox: inbox_items.clone(),
                ..FaceContent::sample()
            };
            let (inbox_canvas, inbox_layout) = paint(&mut fonts, appearance, &inbox_view);
            assert!(
                ink(&inbox_canvas, inbox_layout.dashboard.unwrap()) > 50_000,
                "{appearance:?} inbox empty"
            );
        }
    }
}

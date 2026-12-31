//! Pure visionOS dark-mode spatial glass painters for the compact watch pill,
//! Prototype v2 Bento Control Center (with collapsible telemetry), and Inbox sheet.
//!
//! Shares exact hit-test geometry with `watch.rs` and `watch_face.rs` so the
//! collapsed watch capsule, now-playing micro pill, and expanded 2×2 Bento grid
//! match Prototype v2 1:1.

use snail_ui::vision;
use snail_ui::{
    draw_icon, Align, Canvas, Color, Fonts, Icon, Point, Rect, TextId, TextStyle, Weight,
};

use super::toast::drawable_text;
use super::watch::{WatchDrop, COLLAPSED_SHELL, DASHBOARD_ORIGIN_PX};
use super::watch_face::{
    effective_volume, FaceContent, FaceLayout, RoomBadge, WatchDashboardAction, ATLAS_SIZE,
    CLIP_CELL_RECT, CONTENT_DIAMETER, DASHBOARD_RECT, DASHBOARD_SPRITE_RECT, FACE_RECT,
    FACE_SPRITE_RECT, INBOX_BUBBLE_RECT, INBOX_BUBBLE_SPRITE_RECT, INBOX_SWIPE_DISMISS_PX,
    ROOM_OFF_RECT, ROOM_OFF_SPRITE_RECT, ROOM_ON_RECT, ROOM_ON_SPRITE_RECT, VISION_INBOX_RECT,
    VISION_INBOX_SPRITE_RECT, VOL_BAR_RECT, VOL_BAR_SPRITE_RECT, VOL_IDLE_RECT,
    VOL_IDLE_SPRITE_RECT,
};
use crate::overlay_ex::VrNotificationItem;
use crate::settings::WatchLayout;

/// Master switch for the visionOS dark-mode watch & Prototype v2 Bento Control Center.
pub(crate) const ENABLED: bool = true;

// ------------------------------------------------------------------ Collapsed Geometry (FACE_RECT-local 488 × 176)

/// Full outer capsule (`464 × 92 px`) used by Music & Recording layouts, inset 12 px for shadows.
const CAPSULE_LOCAL: Rect = Rect::new(12.0, 12.0, COLLAPSED_SHELL.w, COLLAPSED_SHELL.h);

/// Standard capsule (`396 × 92 px`, centered at x=244) with Room + Monitor buttons (no Mic).
const STD_CAPSULE_LOCAL: Rect = Rect::new(46.0, 12.0, 396.0, 92.0);
const STD_ROOM_BTN_LOCAL: Rect = Rect::new(289.0, 25.0, 66.0, 66.0);
const STD_MONITOR_BTN_LOCAL: Rect = Rect::new(363.0, 25.0, 66.0, 66.0);

/// Music capsule playback controls (centered vertically at y=58 inside `CAPSULE_LOCAL`).
const MUSIC_PREV_LOCAL: Rect = Rect::new(308.0, 36.0, 44.0, 44.0);
const MUSIC_PREV_HIT_LOCAL: Rect = Rect::new(304.0, 22.0, 50.0, 72.0);
const MUSIC_PLAY_LOCAL: Rect = Rect::new(358.0, 30.0, 56.0, 56.0);
const MUSIC_PLAY_HIT_LOCAL: Rect = Rect::new(354.0, 22.0, 64.0, 72.0);
const MUSIC_NEXT_LOCAL: Rect = Rect::new(420.0, 36.0, 44.0, 44.0);
const MUSIC_NEXT_HIT_LOCAL: Rect = Rect::new(418.0, 22.0, 50.0, 72.0);

/// Recording capsule 3 concentric circular action buttons (Clip, Room, Monitor).
const REC_CLIP_BTN_LOCAL: Rect = Rect::new(251.0, 25.0, 66.0, 66.0);
const REC_ROOM_BTN_LOCAL: Rect = Rect::new(324.0, 25.0, 66.0, 66.0);
const REC_MONITOR_BTN_LOCAL: Rect = Rect::new(397.0, 25.0, 66.0, 66.0);

/// Compact round watch dial (`110 × 110 px`, centered at `(244, 60)`).
const COMPACT_CIRCLE_LOCAL: Rect = Rect::new(189.0, 5.0, 110.0, 110.0);

/// Floating Now-Playing micro pill revealed on hover beneath non-Music layouts.
const NP_PILL_LOCAL: Rect = Rect::new(96.0, 120.0, 296.0, 46.0);
const NP_PLAY_LOCAL: Rect = Rect::new(350.0, 125.0, 36.0, 36.0);
const NP_PLAY_HIT_LOCAL: Rect = Rect::new(344.0, 120.0, 48.0, 46.0);
/// Pinned compact performance card beneath the collapsed capsule (`perf_pinned == true`).
const PINNED_PERF_LOCAL: Rect = Rect::new(12.0, 114.0, 464.0, 56.0);

// ------------------------------------------------------------------ Dashboard Layout Geometry (DASHBOARD_RECT-local 544 × 536)

/// Inner 520 px Bento shell inset 12 px inside `DASHBOARD_RECT` for shadow headroom.
const BENTO_PAD: f32 = 12.0;
const BENTO_W: f32 = 520.0;

const TOP_BAR_RECT: Rect = Rect::new(BENTO_PAD, BENTO_PAD, BENTO_W, 50.0);
const BTN_PERF_RECT: Rect = Rect::new(BENTO_PAD + 312.0, BENTO_PAD + 8.0, 112.0, 34.0);
const BTN_SETTINGS_RECT: Rect = Rect::new(BENTO_PAD + 432.0, BENTO_PAD + 8.0, 34.0, 34.0);
const BTN_CLOSE_RECT: Rect = Rect::new(BENTO_PAD + 474.0, BENTO_PAD + 8.0, 34.0, 34.0);

const TELEMETRY_RECT: Rect = Rect::new(BENTO_PAD, BENTO_PAD + 62.0, BENTO_W, 92.0);
const BTN_PERF_PIN_RECT: Rect = Rect::new(
    TELEMETRY_RECT.x + TELEMETRY_RECT.w - 78.0,
    TELEMETRY_RECT.y + 8.0,
    66.0,
    24.0,
);

/// Bento module rectangles computed from whether the top telemetry strip is expanded.
struct BentoRects {
    media: Rect,
    vrc: Rect,
    prev: Rect,
    play: Rect,
    next: Rect,
    screen: Rect,
    keys: Rect,
    mic: Rect,
    sleep: Rect,
    notif: Rect,
    brightness: Rect,
    volume: Rect,
    room: Rect,
}

fn bento_rects_at(perf_t: f32) -> BentoRects {
    let t = perf_t.clamp(0.0, 1.0);
    let mix = |a: f32, b: f32| a + (b - a) * t;
    let x0 = BENTO_PAD;
    let y0 = BENTO_PAD + mix(62.0, 166.0);
    let left_w = 344.0;
    let media_h = mix(146.0, 118.0);
    let media = Rect::new(x0, y0, left_w, media_h);
    let vrc = Rect::new(
        media.x + media.w - 68.0,
        media.y + mix(18.0, 12.0),
        52.0,
        30.0,
    );

    let play_y = media.y + media_h - mix(58.0, 50.0);
    let prev_y = play_y + 3.0;
    let ctrl_cx = media.x + left_w * 0.5;
    let prev = Rect::new(ctrl_cx - 74.0, prev_y, 38.0, 38.0);
    let play = Rect::new(ctrl_cx - 22.0, play_y, 44.0, 44.0);
    let next = Rect::new(ctrl_cx + 36.0, prev_y, 38.0, 38.0);

    let tile_w = 166.0;
    let tile_h = mix(80.0, 68.0);
    let col_gap = 12.0;
    let row_gap = mix(12.0, 8.0);
    let grid_y1 = y0 + media_h + mix(12.0, 10.0);
    let grid_y2 = grid_y1 + tile_h + row_gap;

    let screen = Rect::new(x0, grid_y1, tile_w, tile_h);
    let keys = Rect::new(x0 + tile_w + col_gap, grid_y1, tile_w, tile_h);
    let mic = Rect::new(x0, grid_y2, tile_w, tile_h);
    let sleep = Rect::new(x0 + tile_w + col_gap, grid_y2, tile_w, tile_h);

    let notif_y = grid_y2 + tile_h + mix(12.0, 10.0);
    let notif = Rect::new(x0, notif_y, left_w, 54.0);

    let right_x = x0 + left_w + 12.0;
    let vslider_h = (grid_y2 + tile_h) - y0;
    let brightness = Rect::new(right_x, y0, 76.0, vslider_h);
    let volume = Rect::new(right_x + 88.0, y0, 76.0, vslider_h);
    let room = Rect::new(right_x, notif_y, 164.0, 54.0);

    BentoRects {
        media,
        vrc,
        prev,
        play,
        next,
        screen,
        keys,
        mic,
        sleep,
        notif,
        brightness,
        volume,
        room,
    }
}

fn bento_rects(perf_open: bool) -> BentoRects {
    bento_rects_at(if perf_open { 1.0 } else { 0.0 })
}

/// Full-height Bento Notifications card (`inbox_open == true`).
const INBOX_CARD_RECT: Rect = Rect::new(BENTO_PAD, BENTO_PAD + 62.0, BENTO_W, 438.0);
const BTN_INBOX_BACK_RECT: Rect = Rect::new(BENTO_PAD + 16.0, BENTO_PAD + 74.0, 96.0, 34.0);
const BTN_INBOX_CLEAR_RECT: Rect = Rect::new(BENTO_PAD + 400.0, BENTO_PAD + 74.0, 104.0, 34.0);

pub(crate) const INBOX_LIST_RECT: Rect =
    Rect::new(BENTO_PAD + 16.0, BENTO_PAD + 128.0, 488.0, 356.0);
pub(crate) const INBOX_ROW_H: f32 = 60.0;
pub(crate) const INBOX_ROW_GAP: f32 = 8.0;
pub(crate) const INBOX_ROW_PITCH: f32 = INBOX_ROW_H + INBOX_ROW_GAP;

// ------------------------------------------------------------------ Interactive Helpers

/// Hit-tests `face_local` (relative to `FACE_RECT` top-left, `[0..488, 0..176]`) for collapsed interactions.
pub(crate) fn collapsed_hit_test(
    face_local: Point,
    has_media: bool,
    media_island_open: bool,
    perf_pinned: bool,
    layout: WatchLayout,
    room_available: bool,
) -> Option<WatchDrop> {
    let margin = 10.0;
    match layout {
        WatchLayout::Standard => {
            if STD_CAPSULE_LOCAL.inset(-margin).contains(face_local) {
                if STD_ROOM_BTN_LOCAL.contains(face_local) && room_available {
                    return Some(WatchDrop::Room);
                }
                if STD_MONITOR_BTN_LOCAL.contains(face_local) {
                    return Some(WatchDrop::Monitor);
                }
                return Some(WatchDrop::Face);
            }
        }
        WatchLayout::Music => {
            if CAPSULE_LOCAL.inset(-margin).contains(face_local) {
                if MUSIC_PREV_HIT_LOCAL.contains(face_local) {
                    return Some(WatchDrop::MediaPrev);
                }
                if MUSIC_PLAY_HIT_LOCAL.contains(face_local) {
                    return Some(WatchDrop::MediaPlayPause);
                }
                if MUSIC_NEXT_HIT_LOCAL.contains(face_local) {
                    return Some(WatchDrop::MediaNext);
                }
                return Some(WatchDrop::Face);
            }
            return None;
        }
        WatchLayout::Recording => {
            if CAPSULE_LOCAL.inset(-margin).contains(face_local) {
                if REC_CLIP_BTN_LOCAL.contains(face_local) {
                    return Some(WatchDrop::Clip);
                }
                if REC_ROOM_BTN_LOCAL.contains(face_local) && room_available {
                    return Some(WatchDrop::Room);
                }
                if REC_MONITOR_BTN_LOCAL.contains(face_local) {
                    return Some(WatchDrop::Monitor);
                }
                return Some(WatchDrop::Face);
            }
        }
        WatchLayout::Compact => {
            let c = COMPACT_CIRCLE_LOCAL.center();
            let r = COMPACT_CIRCLE_LOCAL.w * 0.5 + margin;
            if (face_local.x - c.x).hypot(face_local.y - c.y) <= r {
                return Some(WatchDrop::Face);
            }
        }
    }

    if perf_pinned && PINNED_PERF_LOCAL.inset(-6.0).contains(face_local) {
        return Some(WatchDrop::Face);
    }
    if !perf_pinned && layout != WatchLayout::Music && has_media && media_island_open {
        let bridge = Rect::new(
            NP_PILL_LOCAL.x,
            100.0,
            NP_PILL_LOCAL.w,
            NP_PILL_LOCAL.y - 100.0,
        );
        if NP_PILL_LOCAL.inset(-8.0).contains(face_local) {
            if NP_PLAY_HIT_LOCAL.contains(face_local) {
                return Some(WatchDrop::MediaPlayPause);
            }
            return Some(WatchDrop::Face);
        }
        if bridge.contains(face_local) {
            return Some(WatchDrop::Face);
        }
    }
    None
}

pub(crate) fn dashboard_buttons(
    inbox_open: bool,
    perf_open: bool,
) -> Vec<(Rect, WatchDashboardAction)> {
    let mut out = Vec::with_capacity(16);
    if !inbox_open {
        out.push((BTN_PERF_RECT, WatchDashboardAction::TogglePerf));
        if perf_open {
            out.push((BTN_PERF_PIN_RECT, WatchDashboardAction::TogglePerfPin));
        }
    }
    out.push((BTN_SETTINGS_RECT, WatchDashboardAction::ToggleMenu));
    out.push((BTN_CLOSE_RECT, WatchDashboardAction::CloseDashboard));

    if inbox_open {
        out.push((BTN_INBOX_BACK_RECT, WatchDashboardAction::InboxBack));
        out.push((BTN_INBOX_CLEAR_RECT, WatchDashboardAction::InboxClear));
    } else {
        let r = bento_rects(perf_open);
        out.push((r.prev, WatchDashboardAction::MediaPrev));
        out.push((r.play, WatchDashboardAction::MediaPlayPause));
        out.push((r.next, WatchDashboardAction::MediaNext));
        out.push((r.vrc, WatchDashboardAction::ShareToVrc));
        out.push((r.screen, WatchDashboardAction::ToggleDesktop));
        out.push((r.keys, WatchDashboardAction::ToggleKeyboard));
        out.push((r.mic, WatchDashboardAction::ToggleMic));
        out.push((r.sleep, WatchDashboardAction::ToggleSleep));
        out.push((r.notif, WatchDashboardAction::OpenInbox));
        out.push((r.brightness, WatchDashboardAction::SetBrightness(100)));
        out.push((r.volume, WatchDashboardAction::VolumeBubble));
        out.push((r.room, WatchDashboardAction::RoomBubble));
    }
    out
}

pub(crate) fn brightness_rect(perf_open: bool) -> Rect {
    bento_rects(perf_open).brightness
}

pub(crate) fn volume_rect(perf_open: bool) -> Rect {
    bento_rects(perf_open).volume
}

pub(crate) fn room_rect(perf_open: bool) -> Rect {
    bento_rects(perf_open).room
}

/// Left icon/label tap zone of the horizontal passthrough slider that toggles ON/OFF cleanly.
pub(crate) fn is_room_toggle_zone(local_px_x: f32, perf_open: bool) -> bool {
    local_px_x <= room_rect(perf_open).x + 46.0
}

/// Maps dashboard-local X inside the bottom-right passthrough slider to `0` (off) or `10..=100` in 5 % steps.
pub(crate) fn room_mix_from_dashboard_x(local_px_x: f32, perf_open: bool) -> u8 {
    let r = room_rect(perf_open);
    let left = r.x + 14.0;
    let right = r.right() - 14.0;
    let span = (right - left).max(1.0);
    let t = ((local_px_x - left) / span).clamp(0.0, 1.0);
    if t <= 0.06 {
        return 0;
    }
    let raw = 10.0 + ((t - 0.06) / 0.94) * 90.0;
    ((raw / 5.0).round() * 5.0).clamp(10.0, 100.0) as u8
}

pub(crate) fn brightness_from_dashboard_y(local_px_y: f32, perf_open: bool) -> u8 {
    let r = brightness_rect(perf_open);
    let t = (1.0 - (local_px_y - r.y) / r.h.max(1.0)).clamp(0.0, 1.0);
    let raw = 20.0 + t * 80.0;
    ((raw / 5.0).round() * 5.0).clamp(20.0, 100.0) as u8
}

pub(crate) fn volume_from_layer_y(layer_y: f32, perf_open: bool) -> u8 {
    let r = volume_rect(perf_open);
    let top = DASHBOARD_ORIGIN_PX.y + r.y + 12.0;
    let bottom = DASHBOARD_ORIGIN_PX.y + r.bottom() - 12.0;
    let span = (bottom - top).max(1.0);
    let t = (1.0 - (layer_y - top) / span).clamp(0.0, 1.0);
    (t * 100.0).round().clamp(0.0, 100.0) as u8
}

pub(crate) fn is_volume_mute_zone(layer_y: f32, perf_open: bool) -> bool {
    layer_y >= DASHBOARD_ORIGIN_PX.y + volume_rect(perf_open).bottom() - 52.0
}

pub(crate) fn inbox_max_scroll(count: usize) -> f32 {
    if count == 0 {
        return 0.0;
    }
    let total_h = count as f32 * INBOX_ROW_PITCH - INBOX_ROW_GAP;
    (total_h - INBOX_LIST_RECT.h).max(0.0)
}

pub(crate) fn inbox_row_at(
    local_pt: Point,
    scroll_px: f32,
    inbox: &[VrNotificationItem],
) -> Option<u32> {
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

/// Returns layer-space `(Rect, corner_radius_px)` regions for real GPU backdrop blur.
pub(crate) fn blur_rects(
    expanded: bool,
    inbox_open: bool,
    perf_open: bool,
    perf_pinned: bool,
    layout: WatchLayout,
    media_island_visible: bool,
) -> Vec<(Rect, f32)> {
    let mut out = Vec::with_capacity(11);
    if !expanded {
        let base_x = COLLAPSED_SHELL.x - 12.0;
        let base_y = COLLAPSED_SHELL.y - 12.0;
        let shift = |r: Rect| Rect::new(base_x + r.x, base_y + r.y, r.w, r.h);
        match layout {
            WatchLayout::Standard => out.push((shift(STD_CAPSULE_LOCAL), 46.0)),
            WatchLayout::Music | WatchLayout::Recording => out.push((shift(CAPSULE_LOCAL), 46.0)),
            WatchLayout::Compact => out.push((shift(COMPACT_CIRCLE_LOCAL), 55.0)),
        }
        if perf_pinned {
            out.push((shift(PINNED_PERF_LOCAL), 18.0));
        } else if layout != WatchLayout::Music && media_island_visible {
            out.push((shift(NP_PILL_LOCAL), NP_PILL_LOCAL.h * 0.5));
        }
        return out;
    }

    let shift = |r: Rect| {
        Rect::new(
            DASHBOARD_ORIGIN_PX.x + r.x,
            DASHBOARD_ORIGIN_PX.y + r.y,
            r.w,
            r.h,
        )
    };
    out.push((shift(TOP_BAR_RECT), 25.0));
    if inbox_open {
        out.push((shift(INBOX_CARD_RECT), 22.0));
        return out;
    }
    if perf_open {
        out.push((shift(TELEMETRY_RECT), 18.0));
    }
    let b = bento_rects(perf_open);
    out.push((shift(b.media), 26.0));
    out.push((shift(b.screen), 24.0));
    out.push((shift(b.keys), 24.0));
    out.push((shift(b.mic), 24.0));
    out.push((shift(b.sleep), 24.0));
    out.push((shift(b.notif), 27.0));
    out.push((shift(b.brightness), 28.0));
    out.push((shift(b.volume), 28.0));
    out.push((shift(b.room), 27.0));
    out
}

// ------------------------------------------------------------------ Drawing Helpers

fn semantic_battery_color(level: f32) -> Color {
    if level <= 0.20 {
        vision::RED
    } else if level <= 0.40 {
        vision::ORANGE
    } else {
        vision::GREEN
    }
}

fn draw_badge_pip(canvas: &mut Canvas, fonts: &mut Fonts, center: Point, count: usize) {
    if count == 0 {
        return;
    }
    canvas.fill_circle(center, 10.5, vision::BLUE);
    let txt = if count > 99 {
        "99+".to_owned()
    } else {
        count.to_string()
    };
    fonts.draw_in(
        canvas,
        TextStyle::new(11.0, Weight::Bold, Color::WHITE).tabular(),
        Rect::new(center.x - 12.0, center.y - 8.0, 24.0, 16.0),
        Align::Center,
        &txt,
    );
}

fn draw_eq_bars(canvas: &mut Canvas, x: f32, baseline_y: f32, playing: bool) {
    let heights = if playing {
        [6.0_f32, 11.0, 5.0]
    } else {
        [3.0, 3.0, 3.0]
    };
    let col = if playing {
        vision::INK_2
    } else {
        vision::INK_3
    };
    for (i, h) in heights.into_iter().enumerate() {
        canvas.fill_rounded_rect(
            Rect::new(x + i as f32 * 4.5, baseline_y - h, 2.5, h),
            1.2,
            col,
        );
    }
}

// ------------------------------------------------------------------ Atlas Painter

/// Paints the compact Watch capsule, Now-Playing micro pill, and Prototype v2 Bento Control Center atlas.
pub(crate) fn paint(fonts: &mut Fonts, content: &FaceContent) -> (Canvas, FaceLayout) {
    let (width, height) = ATLAS_SIZE;
    let mut canvas = Canvas::new(width, height);

    paint_collapsed_watch(&mut canvas, fonts, content);

    // 2. Clip quick capsule.
    let mode = vision::GlassMode::from(content.glass_blur);
    let clip = content.clip.map(|badge| {
        let cell = CLIP_CELL_RECT;
        let plate = cell.inset(6.0);
        vision::glass_ornament_mode(&mut canvas, plate, plate.w * 0.5, mode);
        let center = cell.center();
        let color = if badge.recording {
            vision::RED
        } else {
            vision::INK_1
        };
        draw_icon(&mut canvas, Icon::Clip, center, 40.0, color);
        if badge.saving {
            canvas.stroke_arc(
                center,
                CONTENT_DIAMETER * 0.5 - 6.0,
                3.5,
                0.0,
                0.7,
                vision::INK_1,
            );
        }
        cell
    });

    // 3. Expanded Prototype v2 Bento Control Center + dedicated Inbox sheet for smooth GPU cross-fade.
    let (dashboard, vol_idle, vol_bar, inbox_bubble, vision_inbox) = if content.expanded {
        paint_dashboard_bento(&mut canvas, fonts, content);
        paint_vision_inbox_sheet(&mut canvas, fonts, content);
        // Keep secondary atlas slots non-empty cleanly for generic sprite checks.
        vision::glass_ornament_mode(&mut canvas, VOL_IDLE_RECT, VOL_IDLE_RECT.w * 0.5, mode);
        draw_icon(
            &mut canvas,
            Icon::Audio,
            VOL_IDLE_RECT.center(),
            24.0,
            vision::INK_1,
        );
        vision::vertical_slider_mode(&mut canvas, VOL_BAR_RECT, VOL_BAR_RECT.w * 0.5, 0.8, mode);
        vision::glass_ornament_mode(&mut canvas, INBOX_BUBBLE_RECT, 24.0, mode);
        draw_icon(
            &mut canvas,
            Icon::Bell,
            INBOX_BUBBLE_RECT.center(),
            28.0,
            vision::INK_2,
        );
        (
            Some(DASHBOARD_SPRITE_RECT),
            Some(VOL_IDLE_SPRITE_RECT),
            Some(VOL_BAR_SPRITE_RECT),
            Some(INBOX_BUBBLE_SPRITE_RECT),
            Some(VISION_INBOX_SPRITE_RECT),
        )
    } else {
        (None, None, None, None, None)
    };
    let room = content.room.filter(|_| content.expanded).map(|badge| {
        paint_room_atlas_fallback(&mut canvas, badge);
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
            vision_inbox,
            room,
        },
    )
}

fn draw_battery_chip(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    x: f32,
    y: f32,
    h: f32,
    battery: crate::menu::battery::HeadsetBattery,
    size: f32,
) -> f32 {
    let bat_col = semantic_battery_color(battery.level);
    let cy = y + h * 0.5;
    if battery.charging {
        draw_icon(canvas, Icon::Bolt, Point::new(x + 6.0, cy), size, bat_col);
    } else {
        canvas.fill_circle(Point::new(x + 4.5, cy), 3.4, bat_col);
    }
    let pct_str = format!("{}%", battery.percent());
    let pct_style = TextStyle::new(size, Weight::Bold, vision::INK_1).tabular();
    let pct_w = fonts.measure(pct_style, &pct_str);
    fonts.draw_in(
        canvas,
        pct_style,
        Rect::new(x + 13.5, y, pct_w + 4.0, h),
        Align::Start,
        &pct_str,
    );
    13.5 + pct_w
}

fn draw_room_and_monitor_btns(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    content: &FaceContent,
    room_rect: Rect,
    mon_rect: Rect,
) {
    let room_avail = content.room.is_some();
    let room_on = content.room.is_some_and(|r| r.on);
    let room_hovered = room_avail && content.hovered_watch_drop == Some(WatchDrop::Room);
    let room_pressed = room_avail && content.pressed_watch_drop == Some(WatchDrop::Room);
    let room_r = room_rect.w * 0.5 - if room_pressed { 1.5 } else { 0.0 };
    let room_fg = vision::circle_btn(
        canvas,
        room_rect.center(),
        room_r,
        room_on,
        room_hovered || room_pressed,
    );
    let room_fg = if room_avail { room_fg } else { vision::INK_3 };
    draw_icon(
        canvas,
        Icon::Eye,
        Point::new(room_rect.center().x, room_rect.y + 22.0),
        21.0,
        room_fg,
    );
    let room_lbl = TextId::ArpaPagePassthrough.text(content.language);
    let room_style = TextStyle::new(10.0, Weight::Medium, room_fg);
    let (room_style, room_fit) = fonts.shrink_to_fit(room_style, room_lbl, room_rect.w - 8.0);
    fonts.draw_in(
        canvas,
        room_style,
        Rect::new(
            room_rect.x + 4.0,
            room_rect.y + 40.0,
            room_rect.w - 8.0,
            15.0,
        ),
        Align::Center,
        &room_fit,
    );

    let mon_hovered = content.hovered_watch_drop == Some(WatchDrop::Monitor);
    let mon_pressed = content.pressed_watch_drop == Some(WatchDrop::Monitor);
    let mon_r = mon_rect.w * 0.5 - if mon_pressed { 1.5 } else { 0.0 };
    let mon_fg = vision::circle_btn(
        canvas,
        mon_rect.center(),
        mon_r,
        content.desktop_open,
        mon_hovered || mon_pressed,
    );
    draw_icon(
        canvas,
        Icon::Monitor,
        Point::new(mon_rect.center().x, mon_rect.y + 22.0),
        21.0,
        mon_fg,
    );
    let mon_lbl = TextId::WatchMonitor.text(content.language);
    let mon_style = TextStyle::new(10.0, Weight::Medium, mon_fg);
    let (mon_style, mon_fit) = fonts.shrink_to_fit(mon_style, mon_lbl, mon_rect.w - 8.0);
    fonts.draw_in(
        canvas,
        mon_style,
        Rect::new(mon_rect.x + 4.0, mon_rect.y + 40.0, mon_rect.w - 8.0, 15.0),
        Align::Center,
        &mon_fit,
    );
}

fn draw_large_time_row(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    content: &FaceContent,
    bounds: Rect,
    dot_color: Color,
    show_eq: bool,
) {
    let x = bounds.x;
    let max_w = bounds.w;
    let time = content.time.time_text(content.clock);
    let suffix = content.time.meridiem(content.clock);
    let mut digits = TextStyle::new(
        if suffix.is_some() { 31.0 } else { 34.0 },
        Weight::Bold,
        vision::INK_1,
    )
    .display()
    .tabular()
    .tracked(-0.028);
    let mut meridiem = TextStyle::new(11.5, Weight::Bold, vision::INK_2)
        .display()
        .tracked(0.02);
    let gap = 3.0;
    let mut time_w = fonts.measure(digits, &time);
    let mut suffix_w = suffix.map_or(0.0, |t| gap + fonts.measure(meridiem, t));
    let reserve_icons = if show_eq { 26.0 } else { 12.0 };
    if time_w + suffix_w + reserve_icons > max_w && time_w + suffix_w > 0.0 {
        let scale = ((max_w - reserve_icons).max(52.0) / (time_w + suffix_w)).clamp(0.58, 1.0);
        digits.size = (digits.size * scale).floor().max(20.0);
        meridiem.size = (meridiem.size * scale).floor().max(10.0);
        time_w = fonts.measure(digits, &time);
        suffix_w = suffix.map_or(0.0, |t| gap + fonts.measure(meridiem, t));
    }
    let _ = (time_w, suffix_w);

    let digits_box = Rect::new(x, bounds.y, max_w, bounds.h);
    let baseline =
        (digits_box.y + (digits_box.h + fonts.line_metrics(digits).cap_height) * 0.5).round();
    let pen = fonts.draw(canvas, digits, x, baseline, &time);
    let mut dot_x = pen + 7.0;
    if let Some(text) = suffix {
        let end_pen = fonts.draw(canvas, meridiem, (pen + gap).round(), baseline, text);
        dot_x = end_pen + 7.0;
    }
    let right_limit = x + max_w;
    if dot_x + 8.0 <= right_limit {
        canvas.fill_circle(
            Point::new(dot_x, digits_box.center().y + 1.0),
            3.6,
            dot_color,
        );
        dot_x += 9.0;
    }
    if show_eq && content.telemetry.has_media() && dot_x + 14.0 <= right_limit {
        draw_eq_bars(
            canvas,
            dot_x + 2.0,
            digits_box.center().y + 6.0,
            content.telemetry.is_playing(),
        );
    }
}

/// Premultiplied src-over blit of `src` onto `dst` at `(dst_x, dst_y)`.
fn blit_src_over(dst: &mut Canvas, src: &Canvas, dst_x: f32, dst_y: f32) {
    let sb = src.bounds();
    let rect = Rect::new(dst_x, dst_y, sb.w, sb.h);
    let mut bg = dst.read_region(rect);
    let fg = src.pixels();
    if bg.len() != fg.len() {
        return;
    }
    for (d, s) in bg.iter_mut().zip(fg.iter()) {
        let sa = u32::from(s[3]);
        if sa == 0 {
            continue;
        }
        if sa == 255 {
            *d = *s;
            continue;
        }
        let inv = 255 - sa;
        d[0] = (u32::from(s[0]) + ((u32::from(d[0]) * inv + 127) / 255)).min(255) as u8;
        d[1] = (u32::from(s[1]) + ((u32::from(d[1]) * inv + 127) / 255)).min(255) as u8;
        d[2] = (u32::from(s[2]) + ((u32::from(d[2]) * inv + 127) / 255)).min(255) as u8;
        d[3] = (sa + ((u32::from(d[3]) * inv + 127) / 255)).min(255) as u8;
    }
    dst.write_region(rect, &bg);
}

fn paint_collapsed_watch(canvas: &mut Canvas, fonts: &mut Fonts, content: &FaceContent) {
    let ox = FACE_RECT.x;
    let oy = FACE_RECT.y;
    let shift = |r: Rect| Rect::new(ox + r.x, oy + r.y, r.w, r.h);
    let mode = vision::GlassMode::from(content.glass_blur);
    let connected = content.host_name.is_some() || content.telemetry.host_fps_tenths > 0;
    let conn_dot = if connected {
        vision::GREEN
    } else {
        vision::ORANGE
    };

    let pip_anchor = match content.layout {
        WatchLayout::Standard => {
            let capsule = shift(STD_CAPSULE_LOCAL);
            vision::drop_shadow(canvas, capsule, capsule.h * 0.5, 7.0);
            vision::glass_window_mode(canvas, capsule, capsule.h * 0.5, mode);

            let clock_left = capsule.x + 24.0;
            let clock_right = ox + 266.0;
            draw_large_time_row(
                canvas,
                fonts,
                content,
                Rect::new(
                    clock_left,
                    capsule.y + 14.0,
                    (clock_right - clock_left).max(60.0),
                    34.0,
                ),
                conn_dot,
                true,
            );

            let sub_y = capsule.y + 54.0;
            let mut sub_x = clock_left;
            if let Some(battery) = content.battery {
                sub_x += draw_battery_chip(canvas, fonts, sub_x, sub_y, 20.0, battery, 12.0);
                let sep_style = TextStyle::new(12.0, Weight::Medium, vision::INK_3);
                let sep = " · ";
                let sep_w = fonts.measure(sep_style, sep);
                fonts.draw_in(
                    canvas,
                    sep_style,
                    Rect::new(sub_x, sub_y, sep_w + 2.0, 20.0),
                    Align::Start,
                    sep,
                );
                sub_x += sep_w;
            }
            let date_text = content.time.date_text();
            let date_rect = Rect::new(sub_x, sub_y, (clock_right - sub_x).max(24.0), 20.0);
            let date_style = TextStyle::new(12.0, Weight::Medium, vision::INK_2).tabular();
            let date_fit = fonts.ellipsize(date_style, &date_text, date_rect.w);
            fonts.draw_in(canvas, date_style, date_rect, Align::Start, &date_fit);

            vision::hairline_v_faded(
                canvas,
                ox + 277.0,
                capsule.y + 18.0,
                capsule.bottom() - 18.0,
            );
            draw_room_and_monitor_btns(
                canvas,
                fonts,
                content,
                shift(STD_ROOM_BTN_LOCAL),
                shift(STD_MONITOR_BTN_LOCAL),
            );
            Point::new(capsule.x + 14.0, capsule.y + 12.0)
        }
        WatchLayout::Music => {
            let capsule = shift(CAPSULE_LOCAL);
            vision::drop_shadow(canvas, capsule, capsule.h * 0.5, 7.0);
            vision::glass_window_mode(canvas, capsule, capsule.h * 0.5, mode);

            let left_x = capsule.x + 22.0;
            let left_right = ox + 286.0;
            let left_w = (left_right - left_x).max(80.0);

            // Top compact status row: time + dot + battery.
            let top_y = capsule.y + 12.0;
            let time = content.time.time_text(content.clock);
            let suffix = content.time.meridiem(content.clock);
            let t_style = TextStyle::new(18.0, Weight::Bold, vision::INK_1)
                .display()
                .tabular()
                .tracked(-0.02);
            let base = (top_y + (22.0 + fonts.line_metrics(t_style).cap_height) * 0.5).round();
            let mut pen = fonts.draw(canvas, t_style, left_x, base, &time);
            if let Some(m) = suffix {
                let m_style = TextStyle::new(10.0, Weight::Bold, vision::INK_2).display();
                pen = fonts.draw(canvas, m_style, pen + 2.5, base, m);
            }
            canvas.fill_circle(Point::new(pen + 7.5, top_y + 11.0), 3.0, conn_dot);
            if let Some(battery) = content.battery {
                draw_battery_chip(canvas, fonts, pen + 16.0, top_y + 1.0, 20.0, battery, 11.5);
            }

            // Middle row: music icon / eq + track title.
            let has_media = content.telemetry.has_media();
            let mid_y = capsule.y + 39.0;
            if has_media && content.telemetry.is_playing() {
                draw_eq_bars(canvas, left_x + 1.0, mid_y + 15.0, true);
            } else {
                draw_icon(
                    canvas,
                    Icon::Music,
                    Point::new(left_x + 6.5, mid_y + 10.0),
                    13.0,
                    if has_media {
                        vision::INK_1
                    } else {
                        vision::INK_3
                    },
                );
            }
            let title_raw = if has_media {
                let t = drawable_text(&content.telemetry.media_title);
                if t.is_empty() {
                    TextId::WatchNoMusicShort.text(content.language).to_owned()
                } else {
                    t
                }
            } else {
                TextId::WatchNoMusicShort.text(content.language).to_owned()
            };
            let title_style = TextStyle::new(
                13.5,
                Weight::Bold,
                if has_media {
                    vision::INK_1
                } else {
                    vision::INK_2
                },
            );
            let title_rect = Rect::new(left_x + 19.0, mid_y, (left_w - 19.0).max(20.0), 20.0);
            let title_fit = fonts.ellipsize(title_style, &title_raw, title_rect.w);
            fonts.draw_in(canvas, title_style, title_rect, Align::Start, &title_fit);

            // Bottom row: artist (fallback to app) or date when nothing plays.
            let bot_y = capsule.y + 60.0;
            let artist_raw = if has_media {
                let artist = drawable_text(&content.telemetry.media_artist);
                if !artist.is_empty() {
                    artist
                } else {
                    let app = drawable_text(&content.telemetry.media_app);
                    if !app.is_empty() {
                        app
                    } else {
                        content.time.date_text()
                    }
                }
            } else {
                content.time.date_text()
            };
            let artist_style = TextStyle::new(11.5, Weight::Medium, vision::INK_2);
            let artist_rect = Rect::new(left_x + 19.0, bot_y, (left_w - 19.0).max(20.0), 18.0);
            let artist_fit = fonts.ellipsize(artist_style, &artist_raw, artist_rect.w);
            fonts.draw_in(canvas, artist_style, artist_rect, Align::Start, &artist_fit);

            vision::hairline_v_faded(
                canvas,
                ox + 296.0,
                capsule.y + 18.0,
                capsule.bottom() - 18.0,
            );

            // Prev / Play-Pause / Next buttons.
            let prev_r = shift(MUSIC_PREV_LOCAL);
            let prev_hov = content.hovered_watch_drop == Some(WatchDrop::MediaPrev);
            let prev_prs = content.pressed_watch_drop == Some(WatchDrop::MediaPrev);
            let prev_fg = vision::circle_btn(
                canvas,
                prev_r.center(),
                prev_r.w * 0.5 - if prev_prs { 1.5 } else { 0.0 },
                false,
                prev_hov || prev_prs,
            );
            draw_icon(canvas, Icon::SkipPrev, prev_r.center(), 18.5, prev_fg);

            let play_r = shift(MUSIC_PLAY_LOCAL);
            let play_hov = content.hovered_watch_drop == Some(WatchDrop::MediaPlayPause);
            let play_prs = content.pressed_watch_drop == Some(WatchDrop::MediaPlayPause);
            let is_playing = content.telemetry.is_playing();
            let play_fg = vision::circle_btn(
                canvas,
                play_r.center(),
                play_r.w * 0.5 - if play_prs { 1.5 } else { 0.0 },
                is_playing,
                play_hov || play_prs,
            );
            draw_icon(
                canvas,
                if is_playing { Icon::Pause } else { Icon::Play },
                play_r.center(),
                21.0,
                play_fg,
            );

            let next_r = shift(MUSIC_NEXT_LOCAL);
            let next_hov = content.hovered_watch_drop == Some(WatchDrop::MediaNext);
            let next_prs = content.pressed_watch_drop == Some(WatchDrop::MediaNext);
            let next_fg = vision::circle_btn(
                canvas,
                next_r.center(),
                next_r.w * 0.5 - if next_prs { 1.5 } else { 0.0 },
                false,
                next_hov || next_prs,
            );
            draw_icon(canvas, Icon::SkipNext, next_r.center(), 18.5, next_fg);

            Point::new(capsule.x + 14.0, capsule.y + 12.0)
        }
        WatchLayout::Recording => {
            let capsule = shift(CAPSULE_LOCAL);
            vision::drop_shadow(canvas, capsule, capsule.h * 0.5, 7.0);
            vision::glass_window_mode(canvas, capsule, capsule.h * 0.5, mode);

            let clip = content.clip;
            let is_recording = clip.is_some_and(|c| c.recording);
            let is_saving = clip.is_some_and(|c| c.saving);
            let is_paused = clip.is_some_and(|c| c.paused);
            let dot_col = if is_recording {
                vision::RED
            } else if is_saving || is_paused || !connected {
                vision::ORANGE
            } else {
                vision::GREEN
            };

            let clock_left = capsule.x + 24.0;
            let clock_right = ox + 228.0;
            draw_large_time_row(
                canvas,
                fonts,
                content,
                Rect::new(
                    clock_left,
                    capsule.y + 14.0,
                    (clock_right - clock_left).max(60.0),
                    34.0,
                ),
                dot_col,
                false,
            );

            let sub_y = capsule.y + 54.0;
            let mut sub_x = clock_left;
            if let Some(battery) = content.battery {
                sub_x += draw_battery_chip(canvas, fonts, sub_x, sub_y, 20.0, battery, 12.0);
                let sep_style = TextStyle::new(12.0, Weight::Medium, vision::INK_3);
                let sep = " · ";
                let sep_w = fonts.measure(sep_style, sep);
                fonts.draw_in(
                    canvas,
                    sep_style,
                    Rect::new(sub_x, sub_y, sep_w + 2.0, 20.0),
                    Align::Start,
                    sep,
                );
                sub_x += sep_w;
            }
            let (status_txt, status_col) = if is_saving {
                (
                    TextId::WatchSavingShort.text(content.language).to_owned(),
                    vision::ORANGE,
                )
            } else if let Some(c) = clip.filter(|c| c.recording) {
                (format!("REC · {}s", c.buffered_s), vision::RED)
            } else if is_paused {
                (
                    TextId::WatchPausedShort.text(content.language).to_owned(),
                    vision::INK_2,
                )
            } else {
                (
                    TextId::WatchClipsOffShort.text(content.language).to_owned(),
                    vision::INK_2,
                )
            };
            let st_rect = Rect::new(sub_x, sub_y, (clock_right - sub_x).max(24.0), 20.0);
            let st_style = TextStyle::new(12.0, Weight::Bold, status_col).tabular();
            let st_fit = fonts.ellipsize(st_style, &status_txt, st_rect.w);
            fonts.draw_in(canvas, st_style, st_rect, Align::Start, &st_fit);

            vision::hairline_v_faded(
                canvas,
                ox + 238.0,
                capsule.y + 18.0,
                capsule.bottom() - 18.0,
            );

            // Clip button (semantic red tint when recording, progress arc when saving).
            let clip_rect = shift(REC_CLIP_BTN_LOCAL);
            let clip_hov = content.hovered_watch_drop == Some(WatchDrop::Clip);
            let clip_prs = content.pressed_watch_drop == Some(WatchDrop::Clip);
            let clip_r = clip_rect.w * 0.5 - if clip_prs { 1.5 } else { 0.0 };
            let clip_fg = if is_recording {
                vision::muted_circle_btn(canvas, clip_rect.center(), clip_r, clip_hov || clip_prs)
            } else {
                vision::circle_btn(
                    canvas,
                    clip_rect.center(),
                    clip_r,
                    false,
                    clip_hov || clip_prs,
                )
            };
            let clip_fg = if clip.is_some() {
                clip_fg
            } else {
                vision::INK_3
            };
            if is_saving {
                canvas.stroke_arc(
                    clip_rect.center(),
                    clip_r - 2.0,
                    2.4,
                    -std::f32::consts::FRAC_PI_2,
                    1.35,
                    vision::ORANGE,
                );
            }
            draw_icon(
                canvas,
                Icon::Clip,
                Point::new(clip_rect.center().x, clip_rect.y + 22.0),
                21.0,
                clip_fg,
            );
            let clip_lbl = TextId::WatchClipShort.text(content.language);
            let clip_lbl_col = if is_recording && clip.is_some() {
                Color::rgba(255, 196, 192, 255)
            } else {
                clip_fg
            };
            fonts.draw_in(
                canvas,
                TextStyle::new(10.0, Weight::Medium, clip_lbl_col),
                Rect::new(
                    clip_rect.x + 4.0,
                    clip_rect.y + 40.0,
                    clip_rect.w - 8.0,
                    15.0,
                ),
                Align::Center,
                clip_lbl,
            );

            draw_room_and_monitor_btns(
                canvas,
                fonts,
                content,
                shift(REC_ROOM_BTN_LOCAL),
                shift(REC_MONITOR_BTN_LOCAL),
            );
            Point::new(capsule.x + 14.0, capsule.y + 12.0)
        }
        WatchLayout::Compact => {
            let circle = shift(COMPACT_CIRCLE_LOCAL);
            let radius = circle.w * 0.5;
            let center = circle.center();
            vision::drop_shadow(canvas, circle, radius, 6.0);
            vision::glass_window_mode(canvas, circle, radius, mode);

            // Subtle concentric battery progress ring around the dial.
            if let Some(battery) = content.battery {
                let ring_r = radius - 6.0;
                canvas.stroke_arc(
                    center,
                    ring_r,
                    2.2,
                    0.0,
                    std::f32::consts::TAU,
                    Color::rgba(255, 255, 255, 22),
                );
                let sweep = battery.level.clamp(0.0, 1.0) * std::f32::consts::TAU;
                if sweep > 0.02 {
                    canvas.stroke_arc(
                        center,
                        ring_r,
                        2.2,
                        -std::f32::consts::FRAC_PI_2,
                        sweep,
                        semantic_battery_color(battery.level),
                    );
                }
            }

            // Top row: status dot + optional AM/PM + optional EQ bars.
            let time = content.time.time_text(content.clock);
            let suffix = content.time.meridiem(content.clock);
            let top_y = circle.y + 16.0;
            let m_style = TextStyle::new(10.0, Weight::Bold, vision::INK_2)
                .display()
                .tracked(0.02);
            let show_eq = content.telemetry.has_media() && content.telemetry.is_playing();
            let mut row_w = 6.5_f32;
            let suf_w = suffix.map_or(0.0, |s| 4.5 + fonts.measure(m_style, s));
            row_w += suf_w;
            if show_eq {
                row_w += 16.0;
            }
            let mut rx = center.x - row_w * 0.5;
            canvas.fill_circle(Point::new(rx + 3.0, top_y + 8.0), 3.0, conn_dot);
            rx += 6.5;
            if let Some(s) = suffix {
                let b = (top_y + (16.0 + fonts.line_metrics(m_style).cap_height) * 0.5).round();
                fonts.draw(canvas, m_style, rx + 4.5, b, s);
                rx += suf_w;
            }
            if show_eq {
                draw_eq_bars(canvas, rx + 5.0, top_y + 13.0, true);
            }

            // Middle row: centered bold tabular time.
            let mut digits = TextStyle::new(
                if suffix.is_some() { 25.0 } else { 27.0 },
                Weight::Bold,
                vision::INK_1,
            )
            .display()
            .tabular()
            .tracked(-0.028);
            let max_time_w = circle.w - 26.0;
            let measured = fonts.measure(digits, &time);
            if measured > max_time_w && measured > 0.0 {
                digits.size = (digits.size * (max_time_w / measured)).floor().max(19.0);
            }
            fonts.draw_in(
                canvas,
                digits,
                Rect::new(circle.x + 12.0, circle.y + 34.0, circle.w - 24.0, 34.0),
                Align::Center,
                &time,
            );

            // Bottom row: centered battery % (or date if battery unavailable).
            let bot_y = circle.y + 72.0;
            if let Some(battery) = content.battery {
                let bat_col = semantic_battery_color(battery.level);
                let pct_str = format!("{}%", battery.percent());
                let p_style = TextStyle::new(11.5, Weight::Bold, vision::INK_1).tabular();
                let pct_w = fonts.measure(p_style, &pct_str);
                let icon_w = if battery.charging { 12.5 } else { 0.0 };
                let bx = center.x - (icon_w + pct_w) * 0.5;
                if battery.charging {
                    draw_icon(
                        canvas,
                        Icon::Bolt,
                        Point::new(bx + 5.0, bot_y + 9.0),
                        11.0,
                        bat_col,
                    );
                }
                fonts.draw_in(
                    canvas,
                    p_style,
                    Rect::new(bx + icon_w, bot_y, pct_w + 4.0, 18.0),
                    Align::Start,
                    &pct_str,
                );
            } else {
                let short_date = format!("{:02}/{:02}", content.time.day, content.time.month);
                fonts.draw_in(
                    canvas,
                    TextStyle::new(11.0, Weight::Medium, vision::INK_2).tabular(),
                    Rect::new(circle.x + 14.0, bot_y, circle.w - 28.0, 18.0),
                    Align::Center,
                    &short_date,
                );
            }

            Point::new(circle.right() - 16.0, circle.y + 16.0)
        }
    };

    if content.unread_notifications > 0 {
        draw_badge_pip(canvas, fonts, pip_anchor, content.unread_notifications);
    }

    // Pinned compact performance card (when pinned) or hover-revealed Now-Playing micro pill.
    if content.perf_pinned {
        paint_pinned_perf_card(canvas, fonts, content, shift(PINNED_PERF_LOCAL), mode);
    } else if content.layout != WatchLayout::Music
        && content.telemetry.has_media()
        && content.media_island_progress > 0
    {
        let t = (f32::from(content.media_island_progress) / 8.0).clamp(0.0, 1.0);
        let sub_x = ox + 84.0;
        let sub_y = oy + 116.0;
        let mut sub = Canvas::new(320, 60);
        let dy = -(1.0 - t) * 8.0;
        let np = Rect::new(
            ox + NP_PILL_LOCAL.x - sub_x,
            oy + NP_PILL_LOCAL.y - sub_y + dy,
            NP_PILL_LOCAL.w,
            NP_PILL_LOCAL.h,
        );
        vision::drop_shadow(&mut sub, np, np.h * 0.5, 4.0);
        vision::glass_ornament_mode(&mut sub, np, np.h * 0.5, mode);

        let disc_c = Point::new(np.x + 23.0, np.center().y);
        sub.fill_circle(disc_c, 14.5, Color::rgba(255, 255, 255, 28));
        draw_icon(&mut sub, Icon::Music, disc_c, 14.5, vision::INK_1);

        let title = drawable_text(&content.telemetry.media_title);
        let artist = drawable_text(&content.telemetry.media_artist);
        let np_play = Rect::new(
            ox + NP_PLAY_LOCAL.x - sub_x,
            oy + NP_PLAY_LOCAL.y - sub_y + dy,
            NP_PLAY_LOCAL.w,
            NP_PLAY_LOCAL.h,
        );
        let txt_x = np.x + 44.0;
        let txt_max_w = (np_play.x - txt_x - 8.0).max(40.0);
        let title_str = if title.is_empty() {
            TextId::NoMediaPlaying.text(content.language).to_owned()
        } else {
            title
        };
        let t_style = TextStyle::new(12.5, Weight::Bold, vision::INK_1);
        let t_fit = fonts.ellipsize(t_style, &title_str, txt_max_w);
        let t_w = fonts.measure(t_style, &t_fit);
        fonts.draw_in(
            &mut sub,
            t_style,
            Rect::new(txt_x, np.y, t_w + 2.0, np.h),
            Align::Start,
            &t_fit,
        );
        if !artist.is_empty() && t_w + 24.0 < txt_max_w {
            let art_x = txt_x + t_w + 4.0;
            let art_w = (txt_x + txt_max_w - art_x).max(0.0);
            let a_style = TextStyle::new(12.0, Weight::Medium, vision::INK_2);
            let a_txt = format!("· {artist}");
            let a_fit = fonts.ellipsize(a_style, &a_txt, art_w);
            fonts.draw_in(
                &mut sub,
                a_style,
                Rect::new(art_x, np.y, art_w, np.h),
                Align::Start,
                &a_fit,
            );
        }

        let play_hovered = content.hovered_watch_drop == Some(WatchDrop::MediaPlayPause);
        let play_pressed = content.pressed_watch_drop == Some(WatchDrop::MediaPlayPause);
        let play_r = np_play.w * 0.5 - if play_pressed { 1.5 } else { 0.0 };
        let play_fill = if play_pressed {
            Color::rgba(255, 255, 255, 58)
        } else if play_hovered {
            vision::CARD_ACTIVE
        } else {
            vision::CARD_HOVER
        };
        sub.fill_circle(np_play.center(), play_r, play_fill);
        draw_icon(
            &mut sub,
            if content.telemetry.is_playing() {
                Icon::Pause
            } else {
                Icon::Play
            },
            np_play.center(),
            14.5,
            vision::INK_1,
        );
        if t < 1.0 {
            sub.fade(t);
        }
        blit_src_over(canvas, &sub, sub_x, sub_y);
    }
}

fn paint_room_atlas_fallback(canvas: &mut Canvas, _badge: RoomBadge) {
    vision::glass_ornament(canvas, ROOM_OFF_RECT, ROOM_OFF_RECT.w * 0.5);
    draw_icon(
        canvas,
        Icon::Eye,
        ROOM_OFF_RECT.center(),
        24.0,
        vision::INK_1,
    );
    canvas.fill_circle(
        ROOM_ON_RECT.center(),
        ROOM_ON_RECT.w * 0.5,
        vision::PILL_SELECTED,
    );
    draw_icon(
        canvas,
        Icon::Eye,
        ROOM_ON_RECT.center(),
        24.0,
        vision::INK_DARK,
    );
}

type StageBreakdownTuple = (
    Option<f32>,
    Option<f32>,
    Option<f32>,
    Option<f32>,
    Option<f32>,
    f32,
);

/// Extracts `(render, encode, wifi, decode, total, budget_ms)` for the watch performance card.
fn stage_breakdown(content: &FaceContent) -> StageBreakdownTuple {
    let render = content.telemetry.render_ms();
    let encode = content.telemetry.encode_ms();
    let wifi = content.perf.wifi_rtt_ms_tenths.map(|v| f32::from(v) / 10.0);
    let decode = content.perf.decode_ms_tenths.map(|v| f32::from(v) / 10.0);
    let any = render.is_some() || encode.is_some() || wifi.is_some() || decode.is_some();
    let total = if any {
        Some(
            render.unwrap_or(0.0)
                + encode.unwrap_or(0.0)
                + wifi.unwrap_or(0.0)
                + decode.unwrap_or(0.0),
        )
    } else {
        content.latency_ms.map(f32::from)
    };
    let hz = if content.perf.refresh_hz >= 60 {
        f32::from(content.perf.refresh_hz)
    } else {
        90.0
    };
    (render, encode, wifi, decode, total, 1_000.0 / hz)
}

/// Paints a Virtual-Desktop-style segmented latency bar against the `1000 / Hz` budget tick.
fn paint_stage_budget_bar(
    canvas: &mut Canvas,
    bar: Rect,
    stages: [(Option<f32>, Color); 4],
    budget_ms: f32,
) {
    canvas.fill_rounded_rect(bar, bar.h * 0.5, Color::rgba(255, 255, 255, 24));
    let sum: f32 = stages.iter().filter_map(|(ms, _)| *ms).sum();
    let scale = (budget_ms.max(1.0) * 1.25).max(sum * 1.05).max(16.0);
    let mut cursor = bar.x;
    for (ms, color) in stages {
        let Some(ms) = ms.filter(|&v| v > 0.05) else {
            continue;
        };
        let remaining = (bar.right() - cursor).max(0.0);
        if remaining <= 1.0 {
            break;
        }
        let seg_w = ((ms / scale) * bar.w).min(remaining).max(3.0);
        canvas.fill_rounded_rect(
            Rect::new(cursor, bar.y, (seg_w - 1.5).max(2.0), bar.h),
            bar.h * 0.45,
            color,
        );
        cursor += seg_w;
    }
    if budget_ms > 0.0 {
        let mark_x =
            (bar.x + ((budget_ms / scale).min(1.0)) * bar.w - 0.75).clamp(bar.x, bar.right() - 1.5);
        canvas.fill_rounded_rect(
            Rect::new(mark_x, bar.y - 2.0, 1.5, bar.h + 4.0),
            0.75,
            Color::rgba(255, 255, 255, 210),
        );
    }
}

/// Paints the expanded Bento per-stage performance card (hardware vitals + latency budget + Pin).
fn paint_expanded_perf_card(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    content: &FaceContent,
    tele: Rect,
    pin_rect: Rect,
) {
    let lang = content.language;
    let (render, encode, wifi, decode, total, budget) = stage_breakdown(content);

    // Band 1: compact PC vitals on left + total/budget readout + Pin toggle on right.
    let mut vitals = Vec::with_capacity(4);
    if content.telemetry.cpu_percent <= 100 {
        vitals.push(format!("CPU {}%", content.telemetry.cpu_percent));
    }
    if content.telemetry.gpu_percent <= 100 {
        vitals.push(format!("GPU {}%", content.telemetry.gpu_percent));
    }
    if content.telemetry.vram_total_mb > 0 {
        vitals.push(format!(
            "{} {:.1}G",
            TextId::VramLabel.text(lang),
            f32::from(content.telemetry.vram_used_mb) / 1024.0
        ));
    }
    if let Some(bat) = content.battery {
        vitals.push(format!("{}%", bat.percent().min(100)));
    }
    let vitals_txt = if vitals.is_empty() {
        TextId::WatchTelemetry.text(lang).to_owned()
    } else {
        vitals.join(" · ")
    };

    let total_txt = match total {
        Some(ms) => format!("{ms:.1} / {budget:.1} ms"),
        None => format!("- / {budget:.1} ms"),
    };
    let total_col = match total {
        Some(ms) if ms > budget => vision::ORANGE,
        Some(_) => vision::GREEN,
        None => vision::INK_2,
    };
    let total_style = TextStyle::new(12.0, Weight::Bold, total_col).tabular();
    let total_w = fonts.measure(total_style, &total_txt) + 6.0;
    let total_x = (pin_rect.x - total_w - 8.0).max(tele.x + 14.0);
    let vitals_w = (total_x - (tele.x + 14.0) - 8.0).max(60.0);
    let vitals_style = TextStyle::new(11.5, Weight::Medium, vision::INK_2).tabular();
    let vitals_fit = fonts.ellipsize(vitals_style, &vitals_txt, vitals_w);
    fonts.draw_in(
        canvas,
        vitals_style,
        Rect::new(tele.x + 14.0, tele.y + 8.0, vitals_w, 24.0),
        Align::Start,
        &vitals_fit,
    );
    fonts.draw_in(
        canvas,
        total_style,
        Rect::new(total_x, tele.y + 8.0, total_w, 24.0),
        Align::End,
        &total_txt,
    );

    // Pin / Unpin pill button for keeping the compact perf card visible when watch is collapsed.
    {
        let hovered = content.hovered_action == Some(WatchDashboardAction::TogglePerfPin);
        let pressed = content.pressed_action == Some(WatchDashboardAction::TogglePerfPin);
        let r = vision::press_inset(pin_rect, pressed);
        let fg = if content.perf_pinned {
            vision::accent_pill(canvas, r, vision::BLUE, hovered || pressed)
        } else {
            let c = vision::pill(canvas, r, false, hovered || pressed);
            if hovered || pressed {
                c
            } else {
                vision::INK_1
            }
        };
        let label = if content.perf_pinned {
            TextId::PerfPinned.text(lang)
        } else {
            TextId::PerfPin.text(lang)
        };
        let style = TextStyle::new(11.0, Weight::Bold, fg);
        let (style, fit) = fonts.shrink_to_fit(style, label, r.w - 8.0);
        fonts.draw_in(canvas, style, r, Align::Center, &fit);
    }

    // Band 2: Segmented latency budget bar (Render / Encode / Wi-Fi / Decode vs 1000/Hz).
    let bar = Rect::new(tele.x + 14.0, tele.y + 39.0, tele.w - 28.0, 9.0);
    paint_stage_budget_bar(
        canvas,
        bar,
        [
            (render, vision::BLUE),
            (encode, vision::GREEN),
            (wifi, vision::ORANGE),
            (decode, vision::INK_2),
        ],
        budget,
    );

    // Band 3: Per-stage ms readouts on left + live bitrate / drops on right.
    let fmt_opt = |v: Option<f32>| v.map_or_else(|| "-".to_owned(), |ms| format!("{ms:.1}"));
    let stage_cols = [
        (TextId::PerfRender.text(lang), fmt_opt(render), vision::BLUE),
        (
            TextId::PerfEncode.text(lang),
            fmt_opt(encode),
            vision::GREEN,
        ),
        (TextId::PerfWifi.text(lang), fmt_opt(wifi), vision::ORANGE),
        (
            TextId::PerfDecode.text(lang),
            fmt_opt(decode),
            vision::INK_2,
        ),
    ];
    let mut sx = tele.x + 14.0;
    let row_y = tele.y + 56.0;
    for (name, val, col) in stage_cols {
        canvas.fill_circle(Point::new(sx + 3.5, row_y + 13.0), 3.0, col);
        let text = format!("{name} {val}");
        let st = TextStyle::new(11.5, Weight::Medium, vision::INK_1).tabular();
        let (st, fit) = fonts.shrink_to_fit(st, &text, 86.0);
        let w = fonts.measure(st, &fit);
        fonts.draw_in(
            canvas,
            st,
            Rect::new(sx + 10.0, row_y, w + 2.0, 26.0),
            Align::Start,
            &fit,
        );
        sx += 10.0 + w + 10.0;
    }

    let mut right_parts = Vec::with_capacity(2);
    if let Some(mbps) = content
        .telemetry
        .effective_bitrate_mbps()
        .filter(|&v| v > 0.05)
    {
        right_parts.push(format!("{mbps:.1} Mbps"));
    } else if let Some((w, h)) = content.perf.resolution {
        right_parts.push(format!("{w}×{h}"));
    }
    if content.perf.dropped_frames > 0 {
        right_parts.push(format!(
            "{} {}",
            content.perf.dropped_frames,
            TextId::PerfDropped.text(lang)
        ));
    }
    if !right_parts.is_empty() {
        let right_txt = right_parts.join(" · ");
        let r_col = if content.perf.dropped_frames > 0 {
            vision::ORANGE
        } else {
            vision::INK_2
        };
        let r_style = TextStyle::new(11.5, Weight::Bold, r_col).tabular();
        let avail = (tele.right() - 14.0 - sx).max(40.0);
        let fit = fonts.ellipsize(r_style, &right_txt, avail);
        fonts.draw_in(
            canvas,
            r_style,
            Rect::new(sx, row_y, avail, 26.0),
            Align::End,
            &fit,
        );
    }
}

/// Paints the pinned compact performance card below the collapsed watch capsule.
fn paint_pinned_perf_card(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    content: &FaceContent,
    card: Rect,
    mode: vision::GlassMode,
) {
    let lang = content.language;
    vision::drop_shadow(canvas, card, 18.0, 5.0);
    vision::glass_ornament_mode(canvas, card, 18.0, mode);

    let (render, encode, wifi, decode, total, budget) = stage_breakdown(content);
    let fmt_opt = |v: Option<f32>| v.map_or_else(|| "-".to_owned(), |ms| format!("{ms:.1}"));

    // Row 1: R / E / W / D breakdown on left, total / budget ms on right.
    let stages_txt = format!(
        "R {} · E {} · W {} · D {}",
        fmt_opt(render),
        fmt_opt(encode),
        fmt_opt(wifi),
        fmt_opt(decode)
    );
    let total_txt = match total {
        Some(ms) => format!("{ms:.1}/{budget:.1} ms"),
        None => format!("-/{budget:.1} ms"),
    };
    let total_col = match total {
        Some(ms) if ms > budget => vision::ORANGE,
        Some(_) => vision::GREEN,
        None => vision::INK_2,
    };
    let total_style = TextStyle::new(11.5, Weight::Bold, total_col).tabular();
    let total_w = fonts.measure(total_style, &total_txt) + 4.0;
    let left_w = (card.w - 28.0 - total_w - 8.0).max(80.0);
    let stages_style = TextStyle::new(11.5, Weight::Medium, vision::INK_1).tabular();
    let stages_fit = fonts.ellipsize(stages_style, &stages_txt, left_w);
    fonts.draw_in(
        canvas,
        stages_style,
        Rect::new(card.x + 14.0, card.y + 5.0, left_w, 17.0),
        Align::Start,
        &stages_fit,
    );
    fonts.draw_in(
        canvas,
        total_style,
        Rect::new(card.right() - 14.0 - total_w, card.y + 5.0, total_w, 17.0),
        Align::End,
        &total_txt,
    );

    // Row 2: Segmented budget bar.
    let bar = Rect::new(card.x + 14.0, card.y + 26.0, card.w - 28.0, 7.0);
    paint_stage_budget_bar(
        canvas,
        bar,
        [
            (render, vision::BLUE),
            (encode, vision::GREEN),
            (wifi, vision::ORANGE),
            (decode, vision::INK_2),
        ],
        budget,
    );

    // Row 3: Live bitrate / resolution on left, drops on right.
    let mut left_meta = Vec::with_capacity(2);
    if let Some(mbps) = content
        .telemetry
        .effective_bitrate_mbps()
        .filter(|&v| v > 0.05)
    {
        left_meta.push(format!("{mbps:.1} Mbps"));
    }
    if let Some((w, h)) = content.perf.resolution {
        left_meta.push(format!("{w}×{h}"));
    }
    let meta_str = left_meta.join(" · ");
    let drop_str = format!(
        "{}: {}",
        TextId::PerfDropped.text(lang),
        content.perf.dropped_frames
    );
    let drop_col = if content.perf.dropped_frames > 0 {
        vision::ORANGE
    } else {
        vision::INK_2
    };
    let drop_style = TextStyle::new(10.5, Weight::Medium, drop_col).tabular();
    let drop_w = fonts.measure(drop_style, &drop_str) + 4.0;
    let meta_w = (card.w - 28.0 - drop_w - 8.0).max(60.0);
    let meta_style = TextStyle::new(10.5, Weight::Medium, vision::INK_2).tabular();
    if !meta_str.is_empty() {
        let meta_fit = fonts.ellipsize(meta_style, &meta_str, meta_w);
        fonts.draw_in(
            canvas,
            meta_style,
            Rect::new(card.x + 14.0, card.y + 37.0, meta_w, 15.0),
            Align::Start,
            &meta_fit,
        );
    }
    fonts.draw_in(
        canvas,
        drop_style,
        Rect::new(card.right() - 14.0 - drop_w, card.y + 37.0, drop_w, 15.0),
        Align::End,
        &drop_str,
    );
}

fn paint_top_status_bar(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    content: &FaceContent,
    shift: impl Fn(Rect) -> Rect,
    mode: vision::GlassMode,
    inbox_sheet: bool,
) {
    // Module A: Detached Top Slim Status Ornament Pill
    let top_bar = shift(TOP_BAR_RECT);
    vision::drop_shadow(canvas, top_bar, top_bar.h * 0.5, 6.0);
    vision::glass_ornament_mode(canvas, top_bar, top_bar.h * 0.5, mode);

    let time_str = content.time.time_text(content.clock);
    let suffix = content.time.meridiem(content.clock).unwrap_or("");
    let clock_full = if suffix.is_empty() {
        time_str
    } else {
        format!("{time_str} {suffix}")
    };
    let clock_style = TextStyle::new(15.5, Weight::Bold, vision::INK_1)
        .display()
        .tabular()
        .tracked(-0.02);
    let clock_w = fonts.measure(clock_style, &clock_full).min(100.0);
    fonts.draw_in(
        canvas,
        clock_style,
        Rect::new(top_bar.x + 18.0, top_bar.y, clock_w, top_bar.h),
        Align::Start,
        &clock_full,
    );

    let mut cur_x = top_bar.x + 18.0 + clock_w + 12.0;

    let connected = content.host_name.is_some() || content.telemetry.host_fps_tenths > 0;
    let dot_col = if connected {
        vision::GREEN
    } else if let Some(b) = content.battery {
        semantic_battery_color(b.level)
    } else {
        vision::ORANGE
    };
    canvas.fill_circle(Point::new(cur_x + 3.5, top_bar.center().y), 3.6, dot_col);
    cur_x += 13.0;

    let mut parts = Vec::with_capacity(3);
    if let Some(host) = &content.host_name {
        parts.push(drawable_text(host));
    } else if let Some(b) = content.battery {
        parts.push(format!("{}%", b.percent()));
    }
    if content.telemetry.host_fps_tenths > 0 {
        parts.push(format!("{} fps", content.telemetry.host_fps_tenths / 10));
    }
    if let Some(ms) = content.latency_ms {
        parts.push(format!("{ms} ms"));
    } else if parts.is_empty() {
        parts.push(content.time.date_text());
    }
    let meta_str = parts.join(" · ");
    let meta_style = TextStyle::new(12.5, Weight::Medium, vision::INK_2).tabular();
    let max_meta_right = if inbox_sheet {
        shift(BTN_SETTINGS_RECT).x - 10.0
    } else {
        shift(BTN_PERF_RECT).x - 8.0
    };
    let meta_w = (max_meta_right - cur_x).max(32.0);
    let meta_fit = fonts.ellipsize(meta_style, &meta_str, meta_w);
    fonts.draw_in(
        canvas,
        meta_style,
        Rect::new(cur_x, top_bar.y, meta_w, top_bar.h),
        Align::Start,
        &meta_fit,
    );

    // Collapsible Telemetry Pill ("Rendimiento" / "Telemetry")
    if !inbox_sheet {
        let pressed = content.pressed_action == Some(WatchDashboardAction::TogglePerf);
        let r = vision::press_inset(shift(BTN_PERF_RECT), pressed);
        let hovered = content.hovered_action == Some(WatchDashboardAction::TogglePerf);
        let fg = vision::pill(canvas, r, content.perf_open, hovered || pressed);
        let fg = if content.perf_open {
            vision::INK_DARK
        } else if hovered || pressed {
            fg
        } else {
            vision::INK_1
        };
        let perf_txt = TextId::WatchTelemetry.text(content.language);
        let label_r = Rect::new(r.x + 10.0, r.y, r.w - 28.0, r.h);
        let p_style = TextStyle::new(12.0, Weight::Bold, fg);
        let (p_style, fit) = fonts.shrink_to_fit(p_style, perf_txt, label_r.w);
        fonts.draw_in(canvas, p_style, label_r, Align::Center, &fit);

        let cx = r.right() - 13.0;
        let cy = r.center().y;
        if content.perf_open {
            canvas.line(
                Point::new(cx - 3.5, cy + 1.5),
                Point::new(cx, cy - 2.0),
                1.6,
                fg,
            );
            canvas.line(
                Point::new(cx, cy - 2.0),
                Point::new(cx + 3.5, cy + 1.5),
                1.6,
                fg,
            );
        } else {
            draw_icon(canvas, Icon::ChevronDown, Point::new(cx, cy), 11.0, fg);
        }
    }

    // Settings circular button (calm frosted ring when open — never solid white block in top bar)
    {
        let r = shift(BTN_SETTINGS_RECT);
        let hovered = content.hovered_action == Some(WatchDashboardAction::ToggleMenu);
        let pressed = content.pressed_action == Some(WatchDashboardAction::ToggleMenu);
        let rad = r.w * 0.5 - if pressed { 1.5 } else { 0.0 };
        if content.settings_open {
            canvas.fill_circle(r.center(), rad, vision::TAB_SELECTED);
            canvas.stroke_rounded_rect(vision::press_inset(r, pressed), rad, 1.0, vision::RIM_TOP);
            draw_icon(canvas, Icon::Settings, r.center(), 17.5, vision::INK_1);
        } else {
            let fg = vision::circle_btn(canvas, r.center(), rad, false, hovered || pressed);
            draw_icon(canvas, Icon::Settings, r.center(), 17.5, fg);
        }
    }
    // Calm Close circular button (turns Apple Red on hover/press)
    {
        let r = shift(BTN_CLOSE_RECT);
        let hovered = content.hovered_action == Some(WatchDashboardAction::CloseDashboard);
        let pressed = content.pressed_action == Some(WatchDashboardAction::CloseDashboard);
        let rad = r.w * 0.5 - if pressed { 1.5 } else { 0.0 };
        vision::circle_btn(canvas, r.center(), rad, false, hovered || pressed);
        let icon_col = if hovered || pressed {
            canvas.fill_circle(r.center(), (rad - 1.0).max(1.0), vision::RED.with_alpha(48));
            vision::RED
        } else {
            vision::INK_1
        };
        draw_icon(canvas, Icon::Close, r.center(), 15.0, icon_col);
    }
}

fn paint_vision_inbox_sheet(canvas: &mut Canvas, fonts: &mut Fonts, content: &FaceContent) {
    let ox = VISION_INBOX_RECT.x;
    let oy = VISION_INBOX_RECT.y;
    let shift = |r: Rect| Rect::new(ox + r.x, oy + r.y, r.w, r.h);
    let mode = vision::GlassMode::from(content.glass_blur);
    paint_top_status_bar(canvas, fonts, content, shift, mode, true);
    paint_bento_inbox(canvas, fonts, content, shift);
}

fn paint_dashboard_bento(canvas: &mut Canvas, fonts: &mut Fonts, content: &FaceContent) {
    let ox = DASHBOARD_RECT.x;
    let oy = DASHBOARD_RECT.y;
    let shift = |r: Rect| Rect::new(ox + r.x, oy + r.y, r.w, r.h);
    let mode = vision::GlassMode::from(content.glass_blur);
    paint_top_status_bar(canvas, fonts, content, shift, mode, false);

    // Optional Telemetry Strip (unfolds smoothly as `perf_progress` animates `0..=12`)
    let perf_t = if content.perf_progress > 0 {
        f32::from(content.perf_progress) / 12.0
    } else if content.perf_open {
        1.0
    } else {
        0.0
    };
    if perf_t > 0.01 {
        let full_tele = shift(TELEMETRY_RECT);
        let reveal_h = (full_tele.h + 12.0) * perf_t;
        let clip_rect = Rect::new(
            full_tele.x - 6.0,
            full_tele.y - 6.0,
            full_tele.w + 12.0,
            reveal_h,
        );
        let prev_clip = canvas.set_clip(clip_rect.intersect(canvas.clip()));
        let slide_y = -(1.0 - perf_t) * 10.0;
        let tele = Rect::new(full_tele.x, full_tele.y + slide_y, full_tele.w, full_tele.h);
        vision::drop_shadow(canvas, tele, 22.0, 5.0 * perf_t);
        vision::glass_window_mode(canvas, tele, 22.0, mode);

        let pin_r = Rect::new(
            shift(BTN_PERF_PIN_RECT).x,
            shift(BTN_PERF_PIN_RECT).y + slide_y,
            BTN_PERF_PIN_RECT.w,
            BTN_PERF_PIN_RECT.h,
        );
        paint_expanded_perf_card(canvas, fonts, content, tele, pin_r);
        canvas.set_clip(prev_clip);
    }

    let br = bento_rects_at(perf_t);

    // Module B: Left Bento Media Card
    let media_card = shift(br.media);
    vision::drop_shadow(canvas, media_card, 26.0, 6.0);
    vision::glass_window_mode(canvas, media_card, 26.0, mode);
    {
        let art_y = media_card.y + 16.0 - 4.0 * perf_t;
        let art_rect = Rect::new(media_card.x + 16.0, art_y, 42.0, 42.0);
        vision::glass_card(canvas, art_rect, 11.0);
        draw_icon(canvas, Icon::Music, art_rect.center(), 20.0, vision::INK_1);

        let has_media = content.telemetry.has_media() && !content.telemetry.media_title.is_empty();
        let title_text = if has_media {
            drawable_text(&content.telemetry.media_title)
        } else {
            TextId::NoMediaPlaying.text(content.language).to_owned()
        };
        let artist_text = if has_media {
            let artist = drawable_text(&content.telemetry.media_artist);
            if artist.is_empty() {
                drawable_text(&content.telemetry.media_app)
            } else if !content.telemetry.media_app.is_empty() {
                format!("{artist} · {}", drawable_text(&content.telemetry.media_app))
            } else {
                artist
            }
        } else {
            TextId::NoMediaPlayingSub.text(content.language).to_owned()
        };

        let meta_x = media_card.x + 70.0;
        let meta_w = (shift(br.vrc).x - meta_x - 10.0).max(80.0);
        let t_style = TextStyle::new(
            14.5,
            Weight::Bold,
            if has_media {
                vision::INK_1
            } else {
                vision::INK_2
            },
        );
        let (t_style, t_fit) = fonts.shrink_to_fit(t_style, &title_text, meta_w);
        if artist_text.is_empty() {
            fonts.draw_in(
                canvas,
                t_style,
                Rect::new(meta_x, art_rect.y, meta_w, art_rect.h),
                Align::Start,
                &t_fit,
            );
        } else {
            fonts.draw_in(
                canvas,
                t_style,
                Rect::new(meta_x, art_rect.y + 1.0, meta_w, 22.0),
                Align::Start,
                &t_fit,
            );
            let a_style = TextStyle::new(12.5, Weight::Medium, vision::INK_2);
            let a_fit = fonts.ellipsize(a_style, &artist_text, meta_w);
            fonts.draw_in(
                canvas,
                a_style,
                Rect::new(meta_x, art_rect.y + 23.0, meta_w, 18.0),
                Align::Start,
                &a_fit,
            );
        }
    }

    // VRC pill & centered transport buttons
    {
        let pressed = content.pressed_action == Some(WatchDashboardAction::ShareToVrc);
        let r = vision::press_inset(shift(br.vrc), pressed);
        let hovered = content.hovered_action == Some(WatchDashboardAction::ShareToVrc);
        let fg = if content.share_vrc_confirmed {
            vision::accent_pill(canvas, r, vision::BLUE, hovered || pressed)
        } else {
            let c = vision::pill(canvas, r, false, hovered || pressed);
            if hovered || pressed {
                c
            } else {
                vision::INK_1
            }
        };
        fonts.draw_in(
            canvas,
            TextStyle::new(12.5, Weight::Bold, fg),
            r,
            Align::Center,
            "VRC",
        );
    }
    for (local_r, action) in [
        (br.prev, WatchDashboardAction::MediaPrev),
        (br.play, WatchDashboardAction::MediaPlayPause),
        (br.next, WatchDashboardAction::MediaNext),
    ] {
        let r = shift(local_r);
        let hovered = content.hovered_action == Some(action);
        let pressed = content.pressed_action == Some(action);
        let is_play = action == WatchDashboardAction::MediaPlayPause;
        let rad = r.w * 0.5 - if pressed { 1.5 } else { 0.0 };
        let fg = vision::circle_btn(canvas, r.center(), rad, is_play, hovered || pressed);
        let ic = match action {
            WatchDashboardAction::MediaPrev => Icon::SkipPrev,
            WatchDashboardAction::MediaNext => Icon::SkipNext,
            _ if content.telemetry.is_playing() => Icon::Pause,
            _ => Icon::Play,
        };
        draw_icon(
            canvas,
            ic,
            r.center(),
            if is_play { 19.0 } else { 16.5 },
            fg,
        );
    }

    // Module C: Authentic Apple Control Center Horizontal Icon-Badge Bento Tiles
    let mic_muted = content.mic_enabled == Some(false);
    let lang = content.language;
    let screen_sub = if content.desktop_open {
        TextId::WatchScreenOn
    } else {
        TextId::WatchScreenOff
    }
    .text(lang);
    let keys_sub = if content.keyboard_open {
        TextId::WatchKeysShown
    } else {
        TextId::WatchKeysHidden
    }
    .text(lang);
    let mic_sub = if mic_muted {
        TextId::WatchMicMuted
    } else {
        TextId::WatchStateActive
    }
    .text(lang);
    let sleep_sub = if content.sleep_active {
        TextId::WatchStateActive
    } else {
        TextId::ArpaOff
    }
    .text(lang);

    for (local_r, action, active, danger, accent, icon, title, sub) in [
        (
            br.screen,
            WatchDashboardAction::ToggleDesktop,
            content.desktop_open,
            false,
            vision::BLUE,
            Icon::Monitor,
            TextId::ToolbarScreen.text(lang),
            screen_sub,
        ),
        (
            br.keys,
            WatchDashboardAction::ToggleKeyboard,
            content.keyboard_open,
            false,
            vision::BLUE,
            Icon::Keyboard,
            TextId::ToolbarKeyboard.text(lang),
            keys_sub,
        ),
        (
            br.mic,
            WatchDashboardAction::ToggleMic,
            false,
            mic_muted,
            vision::GREEN,
            if mic_muted { Icon::MicOff } else { Icon::Mic },
            TextId::WatchMicShort.text(lang),
            mic_sub,
        ),
        (
            br.sleep,
            WatchDashboardAction::ToggleSleep,
            content.sleep_active,
            false,
            vision::ORANGE,
            Icon::Moon,
            TextId::ArpaSleepMode.text(lang),
            sleep_sub,
        ),
    ] {
        let pressed = content.pressed_action == Some(action);
        let r = vision::press_inset(shift(local_r), pressed);
        let hovered = content.hovered_action == Some(action);
        vision::drop_shadow(canvas, r, 24.0, 5.0);
        let tile_fg =
            vision::glass_tile_mode(canvas, r, 24.0, active, danger, hovered || pressed, mode);

        let badge_c = Point::new(r.x + 28.0, r.center().y);
        let badge_r = 18.5;
        let (badge_bg, icon_fg, title_ink, sub_ink) = if danger {
            (vision::RED, Color::WHITE, vision::INK_1, vision::RED)
        } else if active {
            (
                accent,
                Color::WHITE,
                vision::INK_DARK,
                Color::rgba(17, 19, 24, 175),
            )
        } else if action == WatchDashboardAction::ToggleMic {
            (
                Color::rgba(48, 209, 88, 38),
                vision::GREEN,
                tile_fg,
                vision::INK_2,
            )
        } else {
            (
                Color::rgba(255, 255, 255, 24),
                vision::INK_1,
                tile_fg,
                vision::INK_2,
            )
        };
        canvas.fill_circle(badge_c, badge_r, badge_bg);
        draw_icon(canvas, icon, badge_c, 19.0, icon_fg);

        let text_x = r.x + 56.0;
        let text_w = (r.w - 66.0).max(40.0);
        let top_y = r.center().y - 16.0;
        let t_style = TextStyle::new(13.0, Weight::Bold, title_ink);
        let (t_style, t_fit) = fonts.shrink_to_fit(t_style, title, text_w);
        fonts.draw_in(
            canvas,
            t_style,
            Rect::new(text_x, top_y, text_w, 17.0),
            Align::Start,
            &t_fit,
        );
        let s_style = TextStyle::new(11.5, Weight::Medium, sub_ink);
        let (s_style, s_fit) = fonts.shrink_to_fit(s_style, sub, text_w);
        fonts.draw_in(
            canvas,
            s_style,
            Rect::new(text_x, top_y + 16.0, text_w, 16.0),
            Align::Start,
            &s_fit,
        );
    }

    // Module D: Sleek Notifications Strip
    {
        let pressed = content.pressed_action == Some(WatchDashboardAction::OpenInbox);
        let r = vision::press_inset(shift(br.notif), pressed);
        let rad = r.h * 0.5;
        let hovered = content.hovered_action == Some(WatchDashboardAction::OpenInbox);
        vision::drop_shadow(canvas, r, rad, 5.0);
        vision::glass_window_mode(canvas, r, rad, mode);
        if hovered || pressed {
            canvas.fill_rounded_rect(
                r,
                rad,
                Color::rgba(255, 255, 255, if pressed { 26 } else { 16 }),
            );
        }
        draw_icon(
            canvas,
            Icon::Bell,
            Point::new(r.x + 24.0, r.center().y),
            18.5,
            vision::INK_1,
        );
        let preview_w = if content.unread_notifications > 0 {
            r.w - 88.0
        } else {
            r.w - 62.0
        };
        let preview = if let Some(first) = content.inbox.first() {
            let title = drawable_text(&first.title);
            let app = drawable_text(&first.app_name);
            if app.is_empty() {
                title
            } else {
                format!("{title} · {app}")
            }
        } else {
            TextId::NotificationsEmpty.text(content.language).to_owned()
        };
        let p_style = TextStyle::new(12.5, Weight::Medium, vision::INK_2);
        let (p_style, p_fit) = fonts.shrink_to_fit(p_style, &preview, preview_w);
        fonts.draw_in(
            canvas,
            p_style,
            Rect::new(r.x + 44.0, r.y, preview_w, r.h),
            Align::Start,
            &p_fit,
        );
        if content.unread_notifications > 0 {
            draw_badge_pip(
                canvas,
                fonts,
                Point::new(r.right() - 24.0, r.center().y),
                content.unread_notifications,
            );
        }
    }

    // Module E: Apple Dual Vertical Sliders (Brightness + Volume) with pixel-exact dual-clip contrast
    {
        let b_rect = shift(br.brightness);
        let pct = content.brightness_pct.clamp(20, 100);
        let frac = f32::from(pct - 20) / 80.0;
        vision::drop_shadow(canvas, b_rect, 28.0, 5.0);
        vision::vertical_slider_mode(canvas, b_rect, 28.0, frac, mode);
        if matches!(
            content.hovered_action,
            Some(WatchDashboardAction::SetBrightness(_))
        ) {
            canvas.stroke_rounded_rect(b_rect, 28.0, 1.5, Color::rgba(255, 255, 255, 96));
        }
        let pct_str = format!("{pct}%");
        let draw_b_fg = |canvas: &mut Canvas, fonts: &mut Fonts, ink: Color| {
            fonts.draw_in(
                canvas,
                TextStyle::new(12.0, Weight::Bold, ink).tabular(),
                Rect::new(b_rect.x + 4.0, b_rect.y + 12.0, b_rect.w - 8.0, 20.0),
                Align::Center,
                &pct_str,
            );
            draw_icon(
                canvas,
                Icon::Sun,
                Point::new(b_rect.center().x, b_rect.bottom() - 24.0),
                22.0,
                ink,
            );
        };
        let fill_top = b_rect.bottom() - (b_rect.h * frac).round();
        let prev_clip = canvas.clip();
        if fill_top > b_rect.y {
            let above = Rect::new(b_rect.x, b_rect.y, b_rect.w, fill_top - b_rect.y);
            canvas.set_clip(above.intersect(prev_clip));
            draw_b_fg(canvas, fonts, vision::INK_1);
        }
        if fill_top < b_rect.bottom() {
            let below = Rect::new(b_rect.x, fill_top, b_rect.w, b_rect.bottom() - fill_top);
            canvas.set_clip(below.intersect(prev_clip));
            draw_b_fg(canvas, fonts, vision::INK_DARK);
        }
        canvas.set_clip(prev_clip);
    }
    {
        let v_rect = shift(br.volume);
        let (vol_pct, muted) = effective_volume(content);
        let frac = if muted {
            0.0
        } else {
            f32::from(vol_pct.min(100)) / 100.0
        };
        vision::drop_shadow(canvas, v_rect, 28.0, 5.0);
        vision::vertical_slider_mode(canvas, v_rect, 28.0, frac, mode);
        if content.hovered_action == Some(WatchDashboardAction::VolumeBubble) {
            canvas.stroke_rounded_rect(v_rect, 28.0, 1.5, Color::rgba(255, 255, 255, 96));
        }
        let vol_str = if muted {
            TextId::WatchMute.text(content.language).to_owned()
        } else {
            format!("{vol_pct}%")
        };
        let top_default_ink = if muted { vision::RED } else { vision::INK_1 };
        let draw_v_fg = |canvas: &mut Canvas, fonts: &mut Fonts, ink: Color| {
            fonts.draw_in(
                canvas,
                TextStyle::new(12.0, Weight::Bold, ink).tabular(),
                Rect::new(v_rect.x + 4.0, v_rect.y + 12.0, v_rect.w - 8.0, 20.0),
                Align::Center,
                &vol_str,
            );
            draw_icon(
                canvas,
                if muted { Icon::VolumeMute } else { Icon::Audio },
                Point::new(v_rect.center().x, v_rect.bottom() - 24.0),
                22.0,
                ink,
            );
        };
        let fill_top = v_rect.bottom() - (v_rect.h * frac).round();
        let prev_clip = canvas.clip();
        if fill_top > v_rect.y {
            let above = Rect::new(v_rect.x, v_rect.y, v_rect.w, fill_top - v_rect.y);
            canvas.set_clip(above.intersect(prev_clip));
            draw_v_fg(canvas, fonts, top_default_ink);
        }
        if fill_top < v_rect.bottom() {
            let below = Rect::new(v_rect.x, fill_top, v_rect.w, v_rect.bottom() - fill_top);
            canvas.set_clip(below.intersect(prev_clip));
            draw_v_fg(canvas, fonts, vision::INK_DARK);
        }
        canvas.set_clip(prev_clip);
    }

    // Module F: Passthrough Horizontal Capsule Slider (mirrors Volume & Brightness with dual-clip readability)
    {
        let pressed = content.pressed_action == Some(WatchDashboardAction::RoomBubble);
        let r = vision::press_inset(shift(br.room), pressed);
        let rad = r.h * 0.5;
        let hovered = content.hovered_action == Some(WatchDashboardAction::RoomBubble);
        let room_state = content.room;
        let is_on = room_state.is_some_and(|b| b.on);
        let frac = match room_state {
            Some(badge) if badge.on && badge.window => 1.0,
            Some(badge) if badge.on => {
                (f32::from(badge.mix_percent.min(100)) / 100.0).clamp(0.0, 1.0)
            }
            _ => 0.0,
        };
        vision::drop_shadow(canvas, r, rad, 5.0);
        vision::horizontal_slider_mode(canvas, r, rad, frac, mode);
        if hovered && room_state.is_some() {
            canvas.stroke_rounded_rect(r, rad, 1.5, Color::rgba(255, 255, 255, 96));
        }

        let name = TextId::ArpaPagePassthrough.text(content.language);
        let sub = match room_state {
            Some(badge) if badge.on => {
                if badge.window {
                    TextId::ArpaRoomWindow.text(content.language).to_owned()
                } else {
                    format!("{}%", badge.mix_percent)
                }
            }
            Some(_) => TextId::ArpaOff.text(content.language).to_owned(),
            None => "--".to_owned(),
        };
        let lbl_r = Rect::new(r.x + 46.0, r.y, (r.w - 60.0).max(40.0), r.h);
        let draw_room_fg =
            |canvas: &mut Canvas, fonts: &mut Fonts, primary: Color, secondary: Color| {
                let icon_col = if room_state.is_some() {
                    primary
                } else {
                    vision::INK_3
                };
                draw_icon(
                    canvas,
                    Icon::Eye,
                    Point::new(r.x + 25.0, r.center().y),
                    19.5,
                    icon_col,
                );
                let name_style = TextStyle::new(11.0, Weight::Medium, secondary);
                let (name_style, name_fit) = fonts.shrink_to_fit(name_style, name, lbl_r.w);
                fonts.draw_in(
                    canvas,
                    name_style,
                    Rect::new(lbl_r.x, r.y + 10.0, lbl_r.w, 15.0),
                    Align::End,
                    &name_fit,
                );
                let sub_style = TextStyle::new(13.0, Weight::Bold, primary).tabular();
                let (sub_style, sub_fit) = fonts.shrink_to_fit(sub_style, &sub, lbl_r.w);
                fonts.draw_in(
                    canvas,
                    sub_style,
                    Rect::new(lbl_r.x, r.y + 25.0, lbl_r.w, 18.0),
                    Align::End,
                    &sub_fit,
                );
            };

        let fill_x = r.x + (r.w * frac).round();
        let prev_clip = canvas.clip();
        if fill_x < r.right() {
            let right_part = Rect::new(fill_x, r.y, r.right() - fill_x, r.h);
            canvas.set_clip(right_part.intersect(prev_clip));
            let (p_col, s_col) = if room_state.is_some() {
                (vision::INK_1, vision::INK_2)
            } else {
                (vision::INK_3, vision::INK_3)
            };
            draw_room_fg(canvas, fonts, p_col, s_col);
        }
        if is_on && fill_x > r.x {
            let left_part = Rect::new(r.x, r.y, fill_x - r.x, r.h);
            canvas.set_clip(left_part.intersect(prev_clip));
            draw_room_fg(
                canvas,
                fonts,
                vision::INK_DARK,
                Color::rgba(17, 19, 24, 185),
            );
        }
        canvas.set_clip(prev_clip);
    }
}

fn paint_bento_inbox(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    content: &FaceContent,
    shift: impl Fn(Rect) -> Rect,
) {
    let card = shift(INBOX_CARD_RECT);
    vision::drop_shadow(canvas, card, 28.0, 6.0);
    vision::glass_window_mode(
        canvas,
        card,
        28.0,
        vision::GlassMode::from(content.glass_blur),
    );

    let count = content.inbox.len();
    let title_str = if count > 0 {
        format!(
            "{} ({count})",
            TextId::NotificationsTitle.text(content.language)
        )
    } else {
        TextId::NotificationsTitle.text(content.language).to_owned()
    };
    let title_style = TextStyle::new(17.0, Weight::Bold, vision::INK_1);
    let title_rect = Rect::new(card.x + 120.0, card.y + 12.0, card.w - 240.0, 34.0);
    let (title_style, title_fit) = fonts.shrink_to_fit(title_style, &title_str, title_rect.w);
    fonts.draw_in(canvas, title_style, title_rect, Align::Center, &title_fit);

    {
        let r = shift(BTN_INBOX_BACK_RECT);
        let hovered = content.hovered_action == Some(WatchDashboardAction::InboxBack);
        let fg = vision::pill(canvas, r, false, hovered);
        let ink = if hovered { fg } else { vision::INK_1 };
        draw_icon(
            canvas,
            Icon::ChevronLeft,
            Point::new(r.x + 16.0, r.center().y),
            12.0,
            ink,
        );
        let style = TextStyle::new(13.0, Weight::Bold, ink);
        let label_r = Rect::new(r.x + 24.0, r.y, r.w - 30.0, r.h);
        let text = TextId::Back.text(content.language);
        let (style, fit) = fonts.shrink_to_fit(style, text, label_r.w);
        fonts.draw_in(canvas, style, label_r, Align::Center, &fit);
    }
    {
        let r = shift(BTN_INBOX_CLEAR_RECT);
        let hovered = content.hovered_action == Some(WatchDashboardAction::InboxClear);
        let fill = if hovered {
            vision::RED.with_alpha(58)
        } else {
            vision::RED.with_alpha(28)
        };
        canvas.fill_rounded_rect(r, r.h * 0.5, fill);
        canvas.stroke_rounded_rect(r, r.h * 0.5, 1.0, vision::RED.with_alpha(72));
        let style = TextStyle::new(13.0, Weight::Bold, vision::RED);
        let text = TextId::ClearAll.text(content.language);
        let (style, fit) = fonts.shrink_to_fit(style, text, r.w - 12.0);
        fonts.draw_in(canvas, style, r, Align::Center, &fit);
    }

    vision::hairline_h(canvas, card.x + 16.0, card.right() - 16.0, card.y + 56.0);

    let list_clip = shift(INBOX_LIST_RECT);
    let prev_clip = canvas.set_clip(list_clip.intersect(canvas.clip()));
    if content.inbox.is_empty() {
        draw_icon(
            canvas,
            Icon::Bell,
            Point::new(list_clip.center().x, list_clip.center().y - 24.0),
            34.0,
            vision::INK_3,
        );
        fonts.draw_in(
            canvas,
            TextStyle::new(14.5, Weight::Medium, vision::INK_2),
            Rect::new(list_clip.x, list_clip.center().y + 6.0, list_clip.w, 28.0),
            Align::Center,
            TextId::NotificationsEmpty.text(content.language),
        );
    } else {
        let scroll = f32::from(content.inbox_scroll_px.max(0));
        let max_scroll = inbox_max_scroll(content.inbox.len());
        let scrollbar_pad = if max_scroll > 0.5 { 10.0 } else { 0.0 };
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
                let alpha = (frac * 225.0).round() as u8;
                canvas.fill_rounded_rect(base_row, 16.0, vision::RED.with_alpha(alpha));
                let ic_x = if swipe_dx > 0.0 {
                    base_row.x + 22.0
                } else {
                    base_row.right() - 22.0
                };
                draw_icon(
                    canvas,
                    Icon::Close,
                    Point::new(ic_x, base_row.center().y),
                    18.0,
                    Color::WHITE,
                );
            }
            let item_card = Rect::new(base_row.x + swipe_dx, base_row.y, base_row.w, base_row.h);
            vision::glass_card(canvas, item_card, 16.0);

            let app = drawable_text(&item.app_name);
            let title = drawable_text(&item.title);
            let body_txt = drawable_text(&item.body);

            let app_style = TextStyle::new(11.5, Weight::Bold, vision::BLUE);
            let app_fit = fonts.ellipsize(app_style, &app, 100.0);
            let app_w = fonts.measure(app_style, &app_fit).min(104.0);
            let app_pill = Rect::new(item_card.x + 12.0, item_card.y + 8.0, app_w + 14.0, 20.0);
            canvas.fill_rounded_rect(app_pill, 10.0, vision::BLUE.with_alpha(38));
            fonts.draw_in(canvas, app_style, app_pill, Align::Center, &app_fit);

            let title_x = app_pill.right() + 10.0;
            let title_w = (item_card.right() - 12.0 - title_x).max(40.0);
            let title_style = TextStyle::new(13.5, Weight::Bold, vision::INK_1);
            let title_fit = fonts.ellipsize(title_style, &title, title_w);
            fonts.draw_in(
                canvas,
                title_style,
                Rect::new(title_x, item_card.y + 8.0, title_w, 20.0),
                Align::Start,
                &title_fit,
            );

            let body_style = TextStyle::new(12.5, Weight::Medium, vision::INK_2);
            let body_fit = fonts.ellipsize(body_style, &body_txt, item_card.w - 24.0);
            fonts.draw_in(
                canvas,
                body_style,
                Rect::new(
                    item_card.x + 12.0,
                    item_card.y + 33.0,
                    item_card.w - 24.0,
                    19.0,
                ),
                Align::Start,
                &body_fit,
            );
        }
        if max_scroll > 0.5 {
            let track = Rect::new(
                list_clip.right() - 4.0,
                list_clip.y + 2.0,
                4.0,
                list_clip.h - 4.0,
            );
            canvas.fill_rounded_rect(track, 2.0, Color::rgba(255, 255, 255, 24));
            let thumb_h =
                ((list_clip.h / (list_clip.h + max_scroll)) * track.h).clamp(28.0, track.h);
            let thumb_y = track.y + (scroll / max_scroll).clamp(0.0, 1.0) * (track.h - thumb_h);
            canvas.fill_rounded_rect(
                Rect::new(track.x, thumb_y, track.w, thumb_h),
                2.0,
                Color::rgba(255, 255, 255, 165),
            );
        }
    }
    canvas.set_clip(prev_clip);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::menu::battery::HeadsetBattery;
    use crate::menu::watch::{Watch, WATCH_SIZE_PX};
    use crate::overlay_ex::HostTelemetryState;
    use crate::settings::{ClockFormat, WatchHand, WatchMode, WatchSettings};
    use snail_openxr_client::RigidPose;
    use snail_ui::{Appearance, Language};

    #[test]
    fn vision_watch_renders_collapsed_bento_and_inbox_cleanly() {
        let mut fonts = Fonts::with_set(Appearance::Nacar.font_category().set()).unwrap();

        let sample_inbox = vec![
            VrNotificationItem {
                id: 1,
                timeout_ms: 4000,
                urgency: 1,
                app_name: "Discord".to_owned(),
                title: "Zoink te envió un mensaje".to_owned(),
                body: "¿Entras a VRChat en 5 mins?".to_owned(),
                received_at: std::time::Instant::now(),
            },
            VrNotificationItem {
                id: 2,
                timeout_ms: 4000,
                urgency: 0,
                app_name: "SteamVR".to_owned(),
                title: "Standable FBE listo".to_owned(),
                body: "8 puntos de cuerpo activos en línea.".to_owned(),
                received_at: std::time::Instant::now(),
            },
            VrNotificationItem {
                id: 3,
                timeout_ms: 4000,
                urgency: 0,
                app_name: "Sistema".to_owned(),
                title: "Batería al 99%".to_owned(),
                body: "Cargando por cable USB.".to_owned(),
                received_at: std::time::Instant::now(),
            },
        ];

        let collapsed = FaceContent {
            clock: ClockFormat::H12,
            language: Language::Spanish,
            host_name: Some("CachyUwU".to_owned()),
            latency_ms: Some(38),
            mic_enabled: Some(true),
            battery: Some(HeadsetBattery {
                level: 0.99,
                charging: true,
            }),
            room: Some(RoomBadge {
                on: false,
                mix_percent: 35,
                window: false,
            }),
            telemetry: HostTelemetryState {
                host_fps_tenths: 900,
                media_flags: snail_protocol::MEDIA_FLAG_HAS_MEDIA
                    | snail_protocol::MEDIA_FLAG_PLAYING,
                media_app: "Mozilla zen".to_owned(),
                media_title: "HELIOPOLIS".to_owned(),
                media_artist: "Zoink".to_owned(),
                media_volume_pct: 100,
                ..HostTelemetryState::default()
            },
            ..FaceContent::sample()
        };
        let (c_atlas, c_layout) = paint(&mut fonts, &collapsed);

        let cc_default = FaceContent {
            expanded: true,
            desktop_open: true,
            clock: ClockFormat::H12,
            language: Language::Spanish,
            host_name: Some("CachyUwU".to_owned()),
            latency_ms: Some(38),
            mic_enabled: Some(true),
            sleep_active: false,
            battery: Some(HeadsetBattery {
                level: 0.99,
                charging: true,
            }),
            room: Some(RoomBadge {
                on: true,
                mix_percent: 35,
                window: false,
            }),
            telemetry: HostTelemetryState {
                cpu_percent: 39,
                gpu_percent: 42,
                vram_used_mb: 4_710,
                vram_total_mb: 8_192,
                host_fps_tenths: 900,
                media_flags: snail_protocol::MEDIA_FLAG_HAS_MEDIA
                    | snail_protocol::MEDIA_FLAG_PLAYING,
                media_app: "Mozilla zen".to_owned(),
                media_title: "HELIOPOLIS 80%x3, 79%".to_owned(),
                media_artist: "Zoink".to_owned(),
                media_volume_pct: 100,
                ..HostTelemetryState::default()
            },
            unread_notifications: 3,
            inbox: sample_inbox.clone(),
            brightness_pct: 70,
            ..FaceContent::sample()
        };
        let (d_atlas, d_layout) = paint(&mut fonts, &cc_default);

        let cc_perf = FaceContent {
            perf_open: true,
            ..cc_default.clone()
        };
        let (p_atlas, p_layout) = paint(&mut fonts, &cc_perf);

        let cc_offline = FaceContent {
            expanded: true,
            keyboard_open: true,
            mic_enabled: Some(false),
            sleep_active: true,
            language: Language::Spanish,
            battery: Some(HeadsetBattery {
                level: 0.99,
                charging: true,
            }),
            room: Some(RoomBadge {
                on: true,
                mix_percent: 35,
                window: false,
            }),
            brightness_pct: 100,
            ..FaceContent::sample()
        };
        let cc_room_off = FaceContent {
            room: Some(RoomBadge {
                on: false,
                mix_percent: 35,
                window: false,
            }),
            ..cc_default.clone()
        };
        let cc_room_75 = FaceContent {
            room: Some(RoomBadge {
                on: true,
                mix_percent: 75,
                window: false,
            }),
            ..cc_default.clone()
        };
        let cc_blur = FaceContent {
            glass_blur: true,
            ..cc_default.clone()
        };
        let (r_off_atlas, r_off_layout) = paint(&mut fonts, &cc_room_off);
        let (r_75_atlas, r_75_layout) = paint(&mut fonts, &cc_room_75);
        let (b_atlas, b_layout) = paint(&mut fonts, &cc_blur);
        let (o_atlas, o_layout) = paint(&mut fonts, &cc_offline);

        let inbox_open = FaceContent {
            inbox_open: true,
            ..cc_default.clone()
        };
        let (i_atlas, i_layout) = paint(&mut fonts, &inbox_open);

        let head = RigidPose {
            position: [0.0, 1.6, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        let grip = RigidPose {
            position: [0.05, 1.22, -0.25],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        let mut watch = Watch::new(WatchSettings {
            mode: WatchMode::Always,
            hand: WatchHand::Right,
            ..WatchSettings::default()
        });
        watch.update(Some(grip), Some(head), false, 0.0);
        let c_scene = watch.scene(Appearance::Nacar, &c_layout, 1.0).unwrap();
        assert!(c_scene.field.shapes().is_empty());

        watch.set_expanded(true, 2.0);
        watch.set_room(Some(true), 2.0);
        let d_scene = watch.scene(Appearance::Nacar, &d_layout, 4.0).unwrap();
        let r_off_scene = watch.scene(Appearance::Nacar, &r_off_layout, 4.0).unwrap();
        let r_75_scene = watch.scene(Appearance::Nacar, &r_75_layout, 4.0).unwrap();
        let b_scene = watch.scene(Appearance::Nacar, &b_layout, 4.0).unwrap();
        let p_scene = watch.scene(Appearance::Nacar, &p_layout, 4.0).unwrap();
        let o_scene = watch.scene(Appearance::Nacar, &o_layout, 4.0).unwrap();

        watch.set_inbox_open(true, 4.5);
        let i_scene = watch.scene(Appearance::Nacar, &i_layout, 6.0).unwrap();
        assert_eq!(i_scene.sprites().len(), 1);

        let render = |scene: &snail_ui::GooScene, atlas: &Canvas| {
            let mut out = Canvas::new(WATCH_SIZE_PX.0, WATCH_SIZE_PX.1);
            out.goo_scene(scene, atlas);
            out
        };
        let c_out = render(&c_scene, &c_atlas);
        let d_out = render(&d_scene, &d_atlas);
        let r_off_out = render(&r_off_scene, &r_off_atlas);
        let r_75_out = render(&r_75_scene, &r_75_atlas);
        let b_out = render(&b_scene, &b_atlas);
        let p_out = render(&p_scene, &p_atlas);
        let o_out = render(&o_scene, &o_atlas);
        let i_out = render(&i_scene, &i_atlas);

        // Verify Passthrough horizontal slider hitzones & mapping.
        let r_box = room_rect(false);
        assert!(is_room_toggle_zone(r_box.x + 24.0, false));
        assert!(!is_room_toggle_zone(r_box.right() - 24.0, false));
        assert_eq!(room_mix_from_dashboard_x(r_box.x + 8.0, false), 0);
        assert_eq!(room_mix_from_dashboard_x(r_box.right() - 8.0, false), 100);

        // Verify collapsed hit zones across all 4 watch layouts + hover music island.
        assert_eq!(
            collapsed_hit_test(
                STD_ROOM_BTN_LOCAL.center(),
                true,
                false,
                false,
                WatchLayout::Standard,
                true
            ),
            Some(WatchDrop::Room)
        );
        assert_eq!(
            collapsed_hit_test(
                STD_MONITOR_BTN_LOCAL.center(),
                true,
                false,
                false,
                WatchLayout::Standard,
                true
            ),
            Some(WatchDrop::Monitor)
        );
        // Music island only hit-tests when revealed on hover (never in Music layout).
        assert_eq!(
            collapsed_hit_test(
                NP_PLAY_LOCAL.center(),
                true,
                false,
                false,
                WatchLayout::Standard,
                true
            ),
            None
        );
        assert_eq!(
            collapsed_hit_test(
                NP_PLAY_LOCAL.center(),
                true,
                true,
                false,
                WatchLayout::Standard,
                true
            ),
            Some(WatchDrop::MediaPlayPause)
        );
        assert_eq!(
            collapsed_hit_test(
                Point::new(150.0, 140.0),
                true,
                true,
                false,
                WatchLayout::Standard,
                true
            ),
            Some(WatchDrop::Face)
        );
        assert_eq!(
            collapsed_hit_test(
                NP_PLAY_LOCAL.center(),
                true,
                true,
                false,
                WatchLayout::Music,
                true
            ),
            None
        );
        assert_eq!(
            collapsed_hit_test(
                MUSIC_PREV_LOCAL.center(),
                true,
                false,
                false,
                WatchLayout::Music,
                true
            ),
            Some(WatchDrop::MediaPrev)
        );
        assert_eq!(
            collapsed_hit_test(
                MUSIC_PLAY_LOCAL.center(),
                true,
                false,
                false,
                WatchLayout::Music,
                true
            ),
            Some(WatchDrop::MediaPlayPause)
        );
        assert_eq!(
            collapsed_hit_test(
                MUSIC_NEXT_LOCAL.center(),
                true,
                false,
                false,
                WatchLayout::Music,
                true
            ),
            Some(WatchDrop::MediaNext)
        );
        assert_eq!(
            collapsed_hit_test(
                REC_CLIP_BTN_LOCAL.center(),
                false,
                false,
                false,
                WatchLayout::Recording,
                true
            ),
            Some(WatchDrop::Clip)
        );
        assert_eq!(
            collapsed_hit_test(
                COMPACT_CIRCLE_LOCAL.center(),
                true,
                false,
                false,
                WatchLayout::Compact,
                true
            ),
            Some(WatchDrop::Face)
        );
        assert_eq!(
            collapsed_hit_test(
                Point::new(80.0, 60.0),
                true,
                false,
                false,
                WatchLayout::Compact,
                true
            ),
            None
        );
        // Verify pinned performance card hit-test, blur rect, and Pin button in expanded mode.
        assert_eq!(
            collapsed_hit_test(
                PINNED_PERF_LOCAL.center(),
                false,
                false,
                true,
                WatchLayout::Standard,
                true
            ),
            Some(WatchDrop::Face)
        );
        assert!(dashboard_buttons(false, true)
            .iter()
            .any(|(r, a)| *a == WatchDashboardAction::TogglePerfPin
                && r.contains(BTN_PERF_PIN_RECT.center())));
        assert_eq!(
            blur_rects(false, false, false, true, WatchLayout::Standard, false).len(),
            2
        );
        assert_eq!(
            blur_rects(false, false, false, false, WatchLayout::Music, true).len(),
            1
        );
        assert_eq!(
            blur_rects(false, false, false, false, WatchLayout::Compact, false).len(),
            1
        );
        assert_eq!(
            blur_rects(false, false, false, false, WatchLayout::Compact, true).len(),
            2
        );
        let pinned_collapsed = FaceContent {
            perf_pinned: true,
            perf: crate::menu::watch_face::WatchPerfSnapshot {
                refresh_hz: 90,
                wifi_rtt_ms_tenths: Some(31),
                decode_ms_tenths: Some(38),
                dropped_frames: 1,
                resolution: Some((1600, 1792)),
            },
            telemetry: HostTelemetryState {
                render_ms_tenths: Some(42),
                encode_ms_tenths: Some(26),
                effective_bitrate_kbps: Some(61_400),
                ..collapsed.telemetry.clone()
            },
            ..collapsed.clone()
        };
        let (_pinned_atlas, _pinned_layout) = paint(&mut fonts, &pinned_collapsed);

        let std_idle = FaceContent {
            layout: WatchLayout::Standard,
            media_island_progress: 0,
            ..collapsed.clone()
        };
        let std_hover_island = FaceContent {
            layout: WatchLayout::Standard,
            media_island_progress: 8,
            ..collapsed.clone()
        };
        let music_playing = FaceContent {
            layout: WatchLayout::Music,
            media_island_progress: 8,
            ..collapsed.clone()
        };
        let rec_active = FaceContent {
            layout: WatchLayout::Recording,
            media_island_progress: 0,
            clip: Some(crate::menu::watch_face::ClipBadge {
                recording: true,
                paused: false,
                saving: false,
                buffered_s: 45,
            }),
            ..collapsed.clone()
        };
        let compact_round = FaceContent {
            layout: WatchLayout::Compact,
            media_island_progress: 0,
            ..collapsed.clone()
        };
        let compact_hover_island = FaceContent {
            layout: WatchLayout::Compact,
            media_island_progress: 8,
            ..collapsed.clone()
        };
        let mut watch_collapsed = Watch::new(WatchSettings {
            mode: WatchMode::Always,
            hand: WatchHand::Right,
            ..WatchSettings::default()
        });
        watch_collapsed.update(Some(grip), Some(head), false, 0.0);
        let mut dump_face = |fc: &FaceContent, fonts: &mut Fonts| {
            watch_collapsed.set_config(WatchSettings {
                mode: WatchMode::Always,
                hand: WatchHand::Right,
                layout: fc.layout,
                ..WatchSettings::default()
            });
            let (atlas, layout) = paint(fonts, fc);
            let scene = watch_collapsed
                .scene(Appearance::Nacar, &layout, 5.0)
                .unwrap();
            render(&scene, &atlas)
        };
        let std_idle_out = dump_face(&std_idle, &mut fonts);
        let std_hover_out = dump_face(&std_hover_island, &mut fonts);
        let music_out = dump_face(&music_playing, &mut fonts);
        let rec_out = dump_face(&rec_active, &mut fonts);
        let compact_out = dump_face(&compact_round, &mut fonts);
        let compact_hover_out = dump_face(&compact_hover_island, &mut fonts);

        if let Ok(dir) = std::env::var("SNAIL_DUMP_VISION_RGBA_DIR") {
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::write(
                format!("{dir}/watch_standard_idle.rgba"),
                vision::encode_rgba_dump(&std_idle_out),
            );
            let _ = std::fs::write(
                format!("{dir}/watch_standard_hover_island.rgba"),
                vision::encode_rgba_dump(&std_hover_out),
            );
            let _ = std::fs::write(
                format!("{dir}/watch_music_playing.rgba"),
                vision::encode_rgba_dump(&music_out),
            );
            let _ = std::fs::write(
                format!("{dir}/watch_recording_active.rgba"),
                vision::encode_rgba_dump(&rec_out),
            );
            let _ = std::fs::write(
                format!("{dir}/watch_compact_round.rgba"),
                vision::encode_rgba_dump(&compact_out),
            );
            let _ = std::fs::write(
                format!("{dir}/watch_compact_hover_island.rgba"),
                vision::encode_rgba_dump(&compact_hover_out),
            );
            let _ = std::fs::write(
                format!("{dir}/watch_collapsed.rgba"),
                vision::encode_rgba_dump(&c_out),
            );
            let _ = std::fs::write(
                format!("{dir}/watch_cc_default.rgba"),
                vision::encode_rgba_dump(&d_out),
            );
            let _ = std::fs::write(
                format!("{dir}/watch_cc_room_off.rgba"),
                vision::encode_rgba_dump(&r_off_out),
            );
            let _ = std::fs::write(
                format!("{dir}/watch_cc_room_75.rgba"),
                vision::encode_rgba_dump(&r_75_out),
            );
            let _ = std::fs::write(
                format!("{dir}/watch_cc_blur.rgba"),
                vision::encode_rgba_dump(&b_out),
            );
            let _ = std::fs::write(
                format!("{dir}/watch_cc_perf.rgba"),
                vision::encode_rgba_dump(&p_out),
            );
            let _ = std::fs::write(
                format!("{dir}/watch_cc_offline.rgba"),
                vision::encode_rgba_dump(&o_out),
            );
            let _ = std::fs::write(
                format!("{dir}/watch_inbox.rgba"),
                vision::encode_rgba_dump(&i_out),
            );
        }
    }
}

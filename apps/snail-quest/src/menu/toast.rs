//! Non-blocking top-center VR notification toast banner (`OVERLAY_EX_V1`) in
//! pure visionOS dark spatial glass.

use std::sync::OnceLock;

use snail_ui::vision;
use snail_ui::{
    draw_icon, Align, Appearance, Canvas, Fonts, Icon, Language, Point, Rect, TextId, TextStyle,
    Weight,
};

use crate::overlay_ex::{OverlayExHandle, VrNotificationItem};

pub(crate) const TOAST_WIDTH: u32 = 640;
pub(crate) const TOAST_HEIGHT: u32 = 160;
pub(crate) const TOAST_SIZE_M: [f32; 2] = [0.46, 0.115];

const FADE_IN_S: f64 = 0.24;
const FADE_OUT_S: f64 = 0.18;
const SLIDE_M: f32 = 0.014;

/// Per-frame animated transform of the spatial notification toast banner.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ToastMotion {
    pub opacity: f32,
    pub slide_y_m: f32,
    pub scale: f32,
}

fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

/// What the embedded fonts can draw of a text that comes from the PC, so notification and media
/// strings never leave holes. Of Chinese, Japanese and Korean they only have the characters of
/// the menu: a text that needs others loses them all, rather than some in the middle of a word.
pub(crate) fn drawable_text(input: &str) -> String {
    static FONTS: OnceLock<Option<Fonts>> = OnceLock::new();
    let fonts = FONTS.get_or_init(|| Fonts::embedded().ok());
    let has = |ch: char| {
        fonts
            .as_ref()
            .is_some_and(|fonts| fonts.covers(Weight::Medium, ch.encode_utf8(&mut [0; 4])))
    };
    let asian = |ch: char| ('\u{2E80}'..='\u{FFEF}').contains(&ch);
    let whole = input.chars().filter(|ch| asian(*ch)).all(has);
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\n' | '\r' | '\t' => out.push(' '),
            c if asian(c) => {
                if whole {
                    out.push(c);
                }
            }
            c if has(c) => out.push(c),
            '‐' | '‑' | '−' => out.push('-'),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Lifecycle state for the active top-center HUD toast banner.
#[derive(Clone, Debug, Default)]
pub(crate) struct ToastController {
    active: Option<(VrNotificationItem, f64, bool)>,
}

impl ToastController {
    /// Advances queue/expiration at `now_s`. Returns `Some(id)` when a new
    /// toast begins showing so the renderer can repaint the `TOAST` image.
    pub(crate) fn update(&mut self, overlay_ex: &OverlayExHandle, now_s: f64) -> Option<u32> {
        if let Some((ref item, shown_at, _)) = self.active {
            let hold_s = f64::from(item.timeout_ms.max(1000)) / 1000.0;
            if now_s - shown_at >= FADE_IN_S + hold_s + FADE_OUT_S {
                self.active = None;
            }
        }
        if self.active.is_none() {
            if let Some(next) = overlay_ex.take_next_toast() {
                let id = next.id;
                self.active = Some((next, now_s, false));
                return Some(id);
            }
        }
        None
    }

    /// Synchronizes the fade-in start with the freshly uploaded toast texture so
    /// the first visible frame starts cleanly from zero opacity.
    pub(crate) fn on_image_arrived(&mut self, now_s: f64) {
        if let Some((_, shown_at, synced)) = &mut self.active {
            if !*synced {
                *shown_at = now_s;
                *synced = true;
            }
        }
    }

    pub(crate) fn active(&self) -> Option<&VrNotificationItem> {
        self.active.as_ref().map(|(item, _, _)| item)
    }

    /// Asymmetric Apple materialize transform (faster exit than enter, symmetric vertical path).
    pub(crate) fn motion(&self, now_s: f64, reduce_motion: bool) -> Option<ToastMotion> {
        let (item, shown_at, _) = self.active.as_ref()?;
        let t = (now_s - *shown_at).max(0.0);
        let hold_s = f64::from(item.timeout_ms.max(1000)) / 1000.0;
        let total_s = FADE_IN_S + hold_s + FADE_OUT_S;
        if t >= total_s {
            return None;
        }
        if t < FADE_IN_S {
            let p = ease_out_cubic((t / FADE_IN_S) as f32);
            Some(ToastMotion {
                opacity: p,
                slide_y_m: if reduce_motion {
                    0.0
                } else {
                    SLIDE_M * (1.0 - p)
                },
                scale: if reduce_motion { 1.0 } else { 0.95 + 0.05 * p },
            })
        } else if t < FADE_IN_S + hold_s {
            Some(ToastMotion {
                opacity: 1.0,
                slide_y_m: 0.0,
                scale: 1.0,
            })
        } else {
            let out_t = t - (FADE_IN_S + hold_s);
            let p = ease_out_cubic((out_t / FADE_OUT_S) as f32);
            Some(ToastMotion {
                opacity: (1.0 - p).clamp(0.0, 1.0),
                slide_y_m: if reduce_motion { 0.0 } else { SLIDE_M * p },
                scale: if reduce_motion { 1.0 } else { 1.0 - 0.04 * p },
            })
        }
    }

    /// Smooth fade-in / hold / fade-out opacity in `0.0..=1.0`.
    #[cfg(test)]
    pub(crate) fn opacity(&self, now_s: f64) -> f32 {
        self.motion(now_s, false).map_or(0.0, |m| m.opacity)
    }
}

/// Paints the notification toast banner in pure visionOS dark spatial glass.
pub(crate) fn paint_vision(
    fonts: &mut Fonts,
    item: &VrNotificationItem,
    glass_blur: bool,
    language: Language,
) -> Canvas {
    let mut canvas = Canvas::new(TOAST_WIDTH, TOAST_HEIGHT);
    let mode = vision::GlassMode::from(glass_blur);
    let card = Rect::new(
        10.0,
        10.0,
        TOAST_WIDTH as f32 - 20.0,
        TOAST_HEIGHT as f32 - 20.0,
    );
    vision::drop_shadow(&mut canvas, card, 28.0, 6.0);
    vision::glass_ornament_mode(&mut canvas, card, 28.0, mode);

    let urgent = item.urgency >= 2;
    let badge_bg = if urgent {
        vision::RED.with_alpha(48)
    } else {
        vision::CARD_HOVER
    };
    let badge_fg = if urgent { vision::RED } else { vision::INK_1 };
    let badge_center = Point::new(card.x + 48.0, card.center().y);
    canvas.fill_circle(badge_center, 24.0, badge_bg);
    if urgent {
        let rim = Rect::new(badge_center.x - 24.0, badge_center.y - 24.0, 48.0, 48.0);
        canvas.stroke_rounded_rect(rim, 24.0, 1.0, vision::RED.with_alpha(96));
    }
    draw_icon(&mut canvas, Icon::Bell, badge_center, 24.0, badge_fg);

    let app = drawable_text(&item.app_name);
    let title = drawable_text(&item.title);
    let body = drawable_text(&item.body);

    let header = match (app.is_empty(), title.is_empty()) {
        (false, false) => format!("{app} · {title}"),
        (true, false) => title,
        (false, true) => app,
        (true, true) => TextId::NotificationFallbackTitle.text(language).to_owned(),
    };

    let text_x = card.x + 88.0;
    let text_w = card.right() - text_x - 24.0;
    let title_style = TextStyle::new(22.0, Weight::Bold, vision::INK_1).tracked(-0.015);
    let (title_style, header_fit) = fonts.shrink_to_fit(title_style, &header, text_w);
    let title_rect = if body.is_empty() {
        Rect::new(text_x, card.y, text_w, card.h)
    } else {
        Rect::new(text_x, card.y + 22.0, text_w, 32.0)
    };
    fonts.draw_in(
        &mut canvas,
        title_style,
        title_rect,
        Align::Start,
        &header_fit,
    );

    if !body.is_empty() {
        let body_style = TextStyle::new(19.0, Weight::Medium, vision::INK_2);
        let body_fit = fonts.ellipsize(body_style, &body, text_w * 1.8);
        let lines = fonts.wrap(body_style, &body_fit, text_w);
        for (idx, line) in lines.into_iter().take(2).enumerate() {
            fonts.draw_in(
                &mut canvas,
                body_style,
                Rect::new(text_x, card.y + 62.0 + idx as f32 * 27.0, text_w, 27.0),
                Align::Start,
                &line,
            );
        }
    }

    canvas
}

/// Paints the notification toast banner (used by callers without explicit blur state).
#[allow(dead_code)]
pub(crate) fn paint(
    fonts: &mut Fonts,
    _appearance: Appearance,
    item: &VrNotificationItem,
) -> Canvas {
    paint_vision(fonts, item, false, Language::English)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_of_the_pc_keeps_what_the_fonts_have() {
        let cleaned = drawable_text("Canción 🎵 en vivo… “Hola”");
        assert_eq!(cleaned, "Canción en vivo… “Hola”");
        let fonts = Fonts::embedded().unwrap();
        assert!(fonts.covers(Weight::Medium, &cleaned));
        assert!(fonts.covers(Weight::Bold, &cleaned));
        for language in Language::ALL {
            let own = TextId::GamepadModeOnBody.text(language);
            assert_eq!(drawable_text(own), own, "{language:?}");
        }
        assert_eq!(drawable_text("Привет, Ωμέγα\n№ 5"), "Привет, Ωμέγα № 5");
        assert_eq!(drawable_text("魑魅の歌 (Live)"), "(Live)");
    }

    #[test]
    fn toast_fade_curve_and_expiration() {
        let handle = OverlayExHandle::default();
        handle.push_notification(VrNotificationItem {
            id: 42,
            timeout_ms: 2000,
            urgency: 1,
            app_name: "Discord".into(),
            title: "Zoink".into(),
            body: "¿Entras a VRChat en 5 mins?".into(),
            received_at: std::time::Instant::now(),
        });
        let mut ctrl = ToastController::default();
        assert_eq!(ctrl.update(&handle, 10.0), Some(42));
        let enter_mid = ctrl.motion(10.12, false).unwrap();
        assert!(enter_mid.opacity > 0.7 && enter_mid.opacity < 1.0);
        assert!(enter_mid.slide_y_m > 0.0 && enter_mid.scale < 1.0);
        assert_eq!(ctrl.opacity(11.0), 1.0);
        let reduced = ctrl.motion(10.12, true).unwrap();
        assert_eq!(reduced.slide_y_m, 0.0);
        assert_eq!(reduced.scale, 1.0);
        let out = ctrl.motion(12.33, false).unwrap();
        assert!(out.opacity > 0.0 && out.opacity < 1.0);
        assert!(out.slide_y_m > 0.0);
        assert_eq!(ctrl.opacity(12.5), 0.0);
        assert_eq!(ctrl.update(&handle, 12.5), None);
        assert!(ctrl.active().is_none());

        if let Ok(dir) = std::env::var("SNAIL_DUMP_VISION_RGBA_DIR") {
            let _ = std::fs::create_dir_all(&dir);
            let mut fonts = Fonts::with_set(Appearance::Nacar.font_category().set()).unwrap();
            let c = paint_vision(&mut fonts, handle_sample_item(), false, Language::Spanish);
            let _ = std::fs::write(
                format!("{dir}/toast_banner.rgba"),
                vision::encode_rgba_dump(&c),
            );
        }
    }

    fn handle_sample_item() -> &'static VrNotificationItem {
        static ITEM: std::sync::OnceLock<VrNotificationItem> = std::sync::OnceLock::new();
        ITEM.get_or_init(|| VrNotificationItem {
            id: 42,
            timeout_ms: 2000,
            urgency: 1,
            app_name: "Discord".into(),
            title: "Zoink te envió un mensaje".into(),
            body: "¿Entras a VRChat en 5 mins?".into(),
            received_at: std::time::Instant::now(),
        })
    }
}

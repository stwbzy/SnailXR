//! Non-blocking top-center VR notification toast banner (`OVERLAY_EX_V1`) in
//! the «Rocío / Nácar» frosted glass aesthetic.

use snail_ui::{
    draw_icon, Align, Appearance, Canvas, Color, Fonts, Icon, Point, Rect, TextStyle, Weight,
};

use crate::overlay_ex::{OverlayExHandle, VrNotificationItem};

pub(crate) const TOAST_WIDTH: u32 = 640;
pub(crate) const TOAST_HEIGHT: u32 = 160;
pub(crate) const TOAST_SIZE_M: [f32; 2] = [0.46, 0.115];

const FADE_IN_S: f64 = 0.20;
const FADE_OUT_S: f64 = 0.30;

/// Maps arbitrary UTF-8 strings into characters covered by the embedded Latin-1
/// fonts so notification/media strings from Linux apps never drop or panic.
pub(crate) fn sanitize_latin1(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\n' | '\r' | '\t' => out.push(' '),
            '…' => out.push_str("..."),
            '—' | '–' | '‐' => out.push('-'),
            '‘' | '’' => out.push('\''),
            '“' | '”' => out.push('"'),
            '•' => out.push('·'),
            c if ('\u{0020}'..='\u{00FF}').contains(&c) => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Lifecycle state for the active top-center HUD toast banner.
#[derive(Clone, Debug, Default)]
pub(crate) struct ToastController {
    active: Option<(VrNotificationItem, f64)>,
}

impl ToastController {
    /// Advances queue/expiration at `now_s`. Returns `Some(id)` when a new
    /// toast begins showing so the renderer can repaint the `TOAST` image.
    pub(crate) fn update(&mut self, overlay_ex: &OverlayExHandle, now_s: f64) -> Option<u32> {
        if let Some((ref item, shown_at)) = self.active {
            let hold_s = f64::from(item.timeout_ms.max(1000)) / 1000.0;
            if now_s - shown_at >= FADE_IN_S + hold_s + FADE_OUT_S {
                self.active = None;
            }
        }
        if self.active.is_none() {
            if let Some(next) = overlay_ex.take_next_toast() {
                let id = next.id;
                self.active = Some((next, now_s));
                return Some(id);
            }
        }
        None
    }

    pub(crate) fn active(&self) -> Option<&VrNotificationItem> {
        self.active.as_ref().map(|(item, _)| item)
    }

    /// Smooth fade-in / hold / fade-out opacity in `0.0..=1.0`.
    pub(crate) fn opacity(&self, now_s: f64) -> f32 {
        let Some((ref item, shown_at)) = self.active else {
            return 0.0;
        };
        let t = (now_s - shown_at).max(0.0);
        let hold_s = f64::from(item.timeout_ms.max(1000)) / 1000.0;
        if t < FADE_IN_S {
            (t / FADE_IN_S) as f32
        } else if t < FADE_IN_S + hold_s {
            1.0
        } else {
            let out_t = t - (FADE_IN_S + hold_s);
            (1.0 - (out_t / FADE_OUT_S) as f32).clamp(0.0, 1.0)
        }
    }
}

/// Paints the «Rocío» frosted glass toast banner.
pub(crate) fn paint(
    fonts: &mut Fonts,
    appearance: Appearance,
    item: &VrNotificationItem,
) -> Canvas {
    let mut canvas = Canvas::new(TOAST_WIDTH, TOAST_HEIGHT);
    let theme = appearance.theme();
    let card = Rect::new(
        10.0,
        10.0,
        TOAST_WIDTH as f32 - 20.0,
        TOAST_HEIGHT as f32 - 20.0,
    );
    canvas.fill_rounded_rect(card, 32.0, appearance.lens_plate());
    canvas.stroke_rounded_rect(card, 32.0, 2.0, theme.border);
    canvas.fill_rounded_rect(
        Rect::new(card.x + 28.0, card.y + 4.0, card.w - 56.0, 3.0),
        1.5,
        Color::WHITE.with_alpha(70),
    );

    let (stripe_color, badge_fg) = if item.urgency >= 2 {
        (theme.danger, theme.on_danger)
    } else {
        (theme.accent, theme.on_accent)
    };
    let badge_center = Point::new(card.x + 48.0, card.center().y);
    canvas.fill_circle(badge_center, 28.0, stripe_color);
    draw_icon(&mut canvas, Icon::Bell, badge_center, 28.0, badge_fg);

    let app = sanitize_latin1(&item.app_name);
    let title = sanitize_latin1(&item.title);
    let body = sanitize_latin1(&item.body);

    let header = match (app.is_empty(), title.is_empty()) {
        (false, false) => format!("{app} · {title}"),
        (true, false) => title,
        (false, true) => app,
        (true, true) => "Notification".to_owned(),
    };

    let text_x = card.x + 92.0;
    let text_w = card.right() - text_x - 24.0;
    let title_style = TextStyle::new(24.0, Weight::Bold, theme.text);
    let header_fit = fonts.ellipsize(title_style, &header, text_w);
    fonts.draw_in(
        &mut canvas,
        title_style,
        Rect::new(text_x, card.y + 20.0, text_w, 34.0),
        Align::Start,
        &header_fit,
    );

    if !body.is_empty() {
        let body_style = TextStyle::new(21.0, Weight::Medium, theme.text_dim);
        let body_fit = fonts.ellipsize(body_style, &body, text_w * 1.8);
        let lines = fonts.wrap(body_style, &body_fit, text_w);
        for (idx, line) in lines.into_iter().take(2).enumerate() {
            fonts.draw_in(
                &mut canvas,
                body_style,
                Rect::new(text_x, card.y + 62.0 + idx as f32 * 28.0, text_w, 28.0),
                Align::Start,
                &line,
            );
        }
    }

    canvas
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_latin1_strips_emoji_and_keeps_accents() {
        let cleaned = sanitize_latin1("Canción 🎵 en vivo… “Hola”");
        assert_eq!(cleaned, "Canción en vivo... \"Hola\"");
        let fonts = Fonts::embedded().unwrap();
        assert!(fonts.covers(Weight::Medium, &cleaned));
        assert!(fonts.covers(Weight::Bold, &cleaned));
    }

    #[test]
    fn toast_fade_curve_and_expiration() {
        let handle = OverlayExHandle::default();
        handle.push_notification(VrNotificationItem {
            id: 42,
            timeout_ms: 2000,
            urgency: 1,
            app_name: "Steam".into(),
            title: "Alex".into(),
            body: "Joined VRChat".into(),
            received_at: std::time::Instant::now(),
        });
        let mut ctrl = ToastController::default();
        assert_eq!(ctrl.update(&handle, 10.0), Some(42));
        assert!((ctrl.opacity(10.10) - 0.5).abs() < 0.05);
        assert_eq!(ctrl.opacity(11.0), 1.0);
        assert!(ctrl.opacity(12.35) > 0.0 && ctrl.opacity(12.35) < 1.0);
        assert_eq!(ctrl.opacity(12.6), 0.0);
        assert_eq!(ctrl.update(&handle, 12.6), None);
        assert!(ctrl.active().is_none());
    }
}

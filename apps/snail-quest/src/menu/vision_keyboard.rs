//! Pure visionOS dark-mode spatial glass painters for the adaptive virtual
//! keyboard (`KEYBOARD_V1`) and its floating launcher capsule, matching Prototype v2 1:1.
//!
//! Renders the 5-row Compact layout by default and switches smoothly to 6-row Full
//! (`F1–F14` + navigation), while preserving `Icon::Snail` on `KEY_LEFTMETA` and an
//! inline close (`×`) keycap at the bottom-right corner.

use snail_ui::vision::{self, KeyVisual};
use snail_ui::{
    draw_icon, Align, Canvas, Color, Fonts, Icon, Point, Rect, TextId, TextStyle, Weight,
};

use super::keyboard::{
    is_typing_island, localized_labels, top_bar_buttons, KeyKind, KeySpec,
    KeyboardBubbleVisualState, KeyboardMode, KeyboardTopAction, KeyboardVisualState,
    KEYBOARD_BUBBLE_HEIGHT, KEYBOARD_BUBBLE_MORPH_STEPS, KEYBOARD_BUBBLE_ORB_PX,
    KEYBOARD_BUBBLE_PILL_H_PX, KEYBOARD_BUBBLE_PILL_W_PX, KEYBOARD_BUBBLE_WIDTH, KEY_102ND,
    KEY_BACKSPACE, KEY_DOWN, KEY_F1, KEY_F12, KEY_F13, KEY_F14, KEY_LEFT, KEY_LEFTALT,
    KEY_LEFTMETA, KEY_RIGHT, KEY_RIGHTALT, KEY_SPACE, KEY_UP, MOD_ALT, MOD_ALTGR, MOD_CTRL,
    MOD_META, MOD_SHIFT, TOP_BAR_HEIGHT, WINDOW_RECT,
};
use super::toast::drawable_text;
use crate::settings::KeyboardLayout;

/// Master switch for the visionOS dark-mode keyboard aesthetic.
pub(crate) const ENABLED: bool = true;

fn modifier_summary(state: &KeyboardVisualState) -> String {
    let mut parts = Vec::with_capacity(5);
    if state.modifiers & MOD_CTRL != 0 {
        parts.push("CTRL");
    }
    if state.modifiers & MOD_ALTGR != 0 {
        parts.push("ALTGR");
    } else if state.modifiers & MOD_ALT != 0 {
        parts.push("ALT");
    }
    if state.modifiers & MOD_META != 0 {
        parts.push("SNAIL");
    }
    if state.modifiers & MOD_SHIFT != 0 {
        parts.push("SHIFT");
    }
    if state.caps_lock {
        parts.push("CAPS");
    }
    parts.join(" + ")
}

/// Dwell progress ring around a key or button: a clockwise arc that closes
/// when the rest time is over. `step` is 1..=`DWELL_RING_STEPS`.
fn paint_dwell_ring(canvas: &mut Canvas, rect: Rect, step: u8) {
    if step == 0 {
        return;
    }
    let t = f32::from(step) / f32::from(super::keyboard::DWELL_RING_STEPS);
    let radius = (rect.w.min(rect.h) * 0.5 - 4.0).max(6.0);
    let center = Point::new(rect.x + rect.w * 0.5, rect.y + rect.h * 0.5);
    canvas.stroke_arc(center, radius, 3.0, 0.0, 1.0, vision::INK_2.with_alpha(40));
    canvas.stroke_arc(center, radius, 3.0, 0.0, t, vision::BLUE);
}

pub(crate) fn paint_top_button(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    state: &KeyboardVisualState,
    rect: Rect,
    action: KeyboardTopAction,
) {
    paint_top_button_face(canvas, fonts, state, rect, action);
    let step = state
        .dwell_top
        .iter()
        .flatten()
        .filter(|(a, _)| *a == action)
        .map(|(_, s)| *s)
        .max()
        .unwrap_or(0);
    paint_dwell_ring(canvas, rect, step);
}

fn paint_top_button_face(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    state: &KeyboardVisualState,
    rect: Rect,
    action: KeyboardTopAction,
) {
    let active = matches!(
        (action, state.mode),
        (KeyboardTopAction::ModePc, KeyboardMode::Pc)
            | (KeyboardTopAction::ModeVrc, KeyboardMode::VrcChat)
    ) || (action == KeyboardTopAction::ToggleCompact && state.full_layout)
        || (action == KeyboardTopAction::ToggleDwell && state.dwell);
    let hovered = state.hovered_top.contains(&Some(action));
    let fg = match action {
        KeyboardTopAction::ModePc | KeyboardTopAction::ModeVrc => {
            if active {
                vision::pill(canvas, rect, true, hovered)
            } else if hovered {
                canvas.fill_rounded_rect(rect, rect.h * 0.5, vision::CARD_HOVER);
                vision::INK_1
            } else {
                vision::INK_2
            }
        }
        KeyboardTopAction::ToggleLayout | KeyboardTopAction::ChatClear => {
            let ink = vision::pill(canvas, rect, false, hovered);
            if hovered {
                ink
            } else {
                vision::INK_1
            }
        }
        KeyboardTopAction::ToggleCompact | KeyboardTopAction::ToggleDwell => {
            vision::pill(canvas, rect, active, hovered)
        }
        KeyboardTopAction::ChatSend => {
            if !state.chat_buffer.is_empty() {
                vision::accent_pill(canvas, rect, vision::BLUE, hovered)
            } else {
                vision::pill(canvas, rect, false, hovered)
            }
        }
    };

    let text = match action {
        KeyboardTopAction::ModePc => TextId::KeyboardModePc.text(state.language),
        KeyboardTopAction::ModeVrc => TextId::KeyboardModeVrc.text(state.language),
        KeyboardTopAction::ToggleLayout => match state.layout {
            KeyboardLayout::En => "EN",
            KeyboardLayout::Es => "ES",
            KeyboardLayout::Latam => "LATAM",
        },
        KeyboardTopAction::ToggleCompact => if state.full_layout {
            TextId::WatchLayoutCompact
        } else {
            TextId::KeyboardFullLayout
        }
        .text(state.language),
        KeyboardTopAction::ChatClear => TextId::ChatboxClear.text(state.language),
        KeyboardTopAction::ChatSend => TextId::ChatboxSend.text(state.language),
        KeyboardTopAction::ToggleDwell => {
            paint_pencil(canvas, rect, fg);
            return;
        }
    };
    let style = TextStyle::new(16.5, Weight::Bold, fg);
    let (style, fit) = fonts.shrink_to_fit(style, text, rect.w - 16.0);
    fonts.draw_in(canvas, style, rect, Align::Center, &fit);
}

/// Small diagonal pencil icon (tip down-left) centered in `rect`.
pub(crate) fn paint_pencil(canvas: &mut Canvas, rect: Rect, ink: Color) {
    use snail_ui::Point;
    let c = Point::new(rect.x + rect.w * 0.5, rect.y + rect.h * 0.5);
    // Axis from tip (down-left) to eraser (up-right), unit length.
    let k = std::f32::consts::FRAC_1_SQRT_2;
    let (ax, ay) = (k, -k);
    let (nx, ny) = (k, k);
    let at = |along: f32, across: f32| {
        Point::new(
            c.x + ax * along + nx * across,
            c.y + ay * along + ny * across,
        )
    };
    let half = 3.2;
    // Body, tip cone and eraser band.
    canvas.fill_polygon(
        &[
            at(-6.0, -half),
            at(9.0, -half),
            at(9.0, half),
            at(-6.0, half),
        ],
        ink,
    );
    canvas.fill_polygon(&[at(-6.0, -half), at(-6.0, half), at(-12.0, 0.0)], ink);
    canvas.fill_polygon(
        &[
            at(9.5, -half),
            at(13.0, -half),
            at(13.0, half),
            at(9.5, half),
        ],
        ink.with_alpha(150),
    );
}

pub(crate) fn paint_key(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    spec: &KeySpec,
    idx: usize,
    state: &KeyboardVisualState,
) {
    paint_key_face(canvas, fonts, spec, idx, state);
    let step = state
        .dwell_key
        .iter()
        .flatten()
        .filter(|(i, _)| *i == idx)
        .map(|(_, s)| *s)
        .max()
        .unwrap_or(0);
    paint_dwell_ring(canvas, spec.rect, step);
}

fn paint_key_face(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    spec: &KeySpec,
    idx: usize,
    state: &KeyboardVisualState,
) {
    let shift_active = state.modifiers & MOD_SHIFT != 0;
    let letters_upper = shift_active ^ state.caps_lock;
    let altgr = state.modifiers & MOD_ALTGR != 0;
    let kind = crate::menu::keyboard::effective_key_kind(spec, state.full_layout, state.layout);
    let is_pressed = state.pressed.contains(&Some(idx));
    let is_hovered = state.hovered.contains(&Some(idx));
    let is_latched = match kind {
        // AltGr and Left Alt share MOD_ALT; light only the one actually latched.
        KeyKind::StickyModifier {
            code: KEY_LEFTALT, ..
        } if state.modifiers & MOD_ALTGR != 0 => false,
        KeyKind::StickyModifier {
            code: KEY_RIGHTALT, ..
        } if state.layout != KeyboardLayout::En && state.modifiers & MOD_ALTGR == 0 => false,
        KeyKind::StickyModifier { mask, .. } => state.modifiers & mask != 0,
        KeyKind::CapsLock => state.caps_lock,
        _ => false,
    };
    let is_hide = matches!(kind, KeyKind::Hide);
    let is_island = is_typing_island(kind, spec.is_letter);

    let visual = if is_pressed {
        KeyVisual::Pressed
    } else if is_latched {
        if is_hovered {
            KeyVisual::LatchedHovered
        } else {
            KeyVisual::Latched
        }
    } else if is_hide {
        if is_hovered {
            KeyVisual::DangerHovered
        } else {
            KeyVisual::Danger
        }
    } else if is_hovered {
        if is_island {
            KeyVisual::Hovered
        } else {
            KeyVisual::ModifierHovered
        }
    } else if is_island {
        KeyVisual::Normal
    } else {
        KeyVisual::Modifier
    };

    let key_rect = vision::press_inset(spec.rect, is_pressed);
    let text_color = vision::keycap(canvas, key_rect, 14.0, visual);

    if matches!(
        spec.kind,
        KeyKind::StickyModifier {
            code: KEY_LEFTMETA,
            ..
        }
    ) {
        draw_icon(canvas, Icon::Snail, key_rect.center(), 42.0, text_color);
        return;
    }

    if spec.kind == KeyKind::Hide {
        draw_icon(canvas, Icon::Close, key_rect.center(), 24.0, text_color);
        return;
    }

    if spec.kind == KeyKind::Normal(KEY_BACKSPACE) {
        draw_icon(canvas, Icon::Backspace, key_rect.center(), 30.0, text_color);
        return;
    }

    if matches!(
        spec.kind,
        KeyKind::Normal(KEY_UP | KEY_DOWN | KEY_LEFT | KEY_RIGHT)
    ) {
        let c = key_rect.center();
        let col = if is_pressed || is_hovered {
            text_color
        } else {
            vision::INK_2
        };
        let s = 8.0_f32;
        let h = 5.0_f32;
        let th = 2.4_f32;
        match spec.kind {
            KeyKind::Normal(KEY_UP) => {
                let tip = Point::new(c.x, c.y - s);
                let tail = Point::new(c.x, c.y + s);
                canvas.line(tail, tip, th, col);
                canvas.line(tip, Point::new(c.x - h, c.y - s + h), th, col);
                canvas.line(tip, Point::new(c.x + h, c.y - s + h), th, col);
            }
            KeyKind::Normal(KEY_DOWN) => {
                let tip = Point::new(c.x, c.y + s);
                let tail = Point::new(c.x, c.y - s);
                canvas.line(tail, tip, th, col);
                canvas.line(tip, Point::new(c.x - h, c.y + s - h), th, col);
                canvas.line(tip, Point::new(c.x + h, c.y + s - h), th, col);
            }
            KeyKind::Normal(KEY_LEFT) => {
                let tip = Point::new(c.x - s, c.y);
                let tail = Point::new(c.x + s, c.y);
                canvas.line(tail, tip, th, col);
                canvas.line(tip, Point::new(c.x - s + h, c.y - h), th, col);
                canvas.line(tip, Point::new(c.x - s + h, c.y + h), th, col);
            }
            KeyKind::Normal(KEY_RIGHT) => {
                let tip = Point::new(c.x + s, c.y);
                let tail = Point::new(c.x - s, c.y);
                canvas.line(tail, tip, th, col);
                canvas.line(tip, Point::new(c.x + s - h, c.y - h), th, col);
                canvas.line(tip, Point::new(c.x + s - h, c.y + h), th, col);
            }
            _ => {}
        }
        return;
    }

    let is_fn_key = matches!(
        spec.kind,
        KeyKind::Normal(c) if (KEY_F1..=KEY_F12).contains(&c) || matches!(c, KEY_F13 | KEY_F14)
    );
    let label = match kind {
        KeyKind::Normal(KEY_SPACE) => TextId::KeyboardSpace.text(state.language),
        KeyKind::StickyModifier {
            code: KEY_RIGHTALT, ..
        } if state.layout == KeyboardLayout::En => "Alt",
        _ => {
            let raw = localized_labels(spec, state.layout, shift_active, letters_upper, altgr);
            match raw {
                "€" => "EUR",
                "<" if kind == KeyKind::Normal(KEY_102ND) => "< >",
                other => other,
            }
        }
    };

    let glyphs = label.chars().count();
    let font_size = if spec.kind == KeyKind::Normal(KEY_SPACE) {
        16.5
    } else if is_fn_key {
        17.0
    } else if glyphs <= 1 {
        27.0
    } else if glyphs <= 3 {
        19.5
    } else {
        15.5
    };
    let weight = if spec.kind == KeyKind::Normal(KEY_SPACE) {
        Weight::Medium
    } else if is_pressed || is_latched || glyphs == 1 {
        Weight::Bold
    } else {
        Weight::Medium
    };
    let draw_color = if spec.kind == KeyKind::Normal(KEY_SPACE) && !is_pressed && !is_hovered {
        vision::INK_2
    } else {
        text_color
    };
    fonts.draw_in(
        canvas,
        TextStyle::new(font_size, weight, draw_color),
        key_rect,
        Align::Center,
        label,
    );
}

/// Paints the full keyboard surface (`state` may have any hover/press or all-None for base caching).
pub(crate) fn paint_keyboard(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    layout: &[KeySpec],
    state: &KeyboardVisualState,
) {
    canvas.clear(Color::TRANSPARENT);
    let glass_mode = vision::GlassMode::from(state.glass_blur);
    vision::glass_window_mode(canvas, WINDOW_RECT, 32.0, glass_mode);

    // Unified sunken segmented track enclosing PC Keys / VRC Chat.
    let mode_pool = Rect::new(34.0, 26.0, 296.0, 48.0);
    canvas.fill_rounded_rect(mode_pool, mode_pool.h * 0.5, vision::PILL_TRACK);
    canvas.stroke_rounded_rect(
        mode_pool,
        mode_pool.h * 0.5,
        1.0,
        Color::rgba(255, 255, 255, 16),
    );

    for (rect, action) in top_bar_buttons(state.mode) {
        paint_top_button(canvas, fonts, state, rect, action);
    }

    if matches!(state.mode, KeyboardMode::VrcChat | KeyboardMode::AppText) {
        let box_rect = Rect::new(392.0, 28.0, 518.0, 44.0);
        canvas.fill_rounded_rect(box_rect, box_rect.h * 0.5, vision::PILL_TRACK);
        canvas.stroke_rounded_rect(
            box_rect,
            box_rect.h * 0.5,
            1.0,
            Color::rgba(255, 255, 255, 22),
        );

        let char_count = state.chat_buffer.chars().count();
        let count_str = if state.mode == KeyboardMode::AppText {
            "VR".to_owned()
        } else {
            format!("{char_count}/144")
        };
        let count_color = if state.mode == KeyboardMode::AppText {
            vision::BLUE
        } else if char_count >= 128 {
            vision::ORANGE
        } else {
            vision::INK_3
        };
        fonts.draw_in(
            canvas,
            TextStyle::new(14.5, Weight::Bold, count_color).tabular(),
            Rect::new(box_rect.right() - 88.0, box_rect.y, 74.0, box_rect.h),
            Align::End,
            &count_str,
        );

        let (display, color) = if state.chat_buffer.is_empty() {
            (
                TextId::ChatboxPlaceholder.text(state.language).to_owned(),
                vision::INK_3,
            )
        } else if state.password_masked {
            ("*".repeat(char_count), vision::INK_1)
        } else {
            (drawable_text(&state.chat_buffer), vision::INK_1)
        };
        let style = TextStyle::new(18.0, Weight::Medium, color);
        let text_w = box_rect.w - 110.0;
        let fit = fonts.ellipsize(style, &display, text_w);
        fonts.draw_in(
            canvas,
            style,
            Rect::new(box_rect.x + 16.0, box_rect.y, text_w, box_rect.h),
            Align::Start,
            &fit,
        );
    } else {
        let mods = modifier_summary(state);
        if !mods.is_empty() {
            let mod_r = Rect::new(860.0, 32.0, 268.0, 36.0);
            fonts.draw_in(
                canvas,
                TextStyle::new(15.5, Weight::Bold, vision::BLUE).tabular(),
                mod_r,
                Align::End,
                &mods,
            );
        }
    }

    vision::hairline_h(
        canvas,
        WINDOW_RECT.x + 18.0,
        WINDOW_RECT.right() - 18.0,
        TOP_BAR_HEIGHT,
    );

    for (idx, spec) in layout.iter().enumerate() {
        paint_key(canvas, fonts, spec, idx, state);
    }
}

/// Paints the floating keyboard orb/pill launcher in pure visionOS dark glass.
pub(crate) fn paint_bubble(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    state: KeyboardBubbleVisualState,
) {
    canvas.clear(Color::TRANSPARENT);
    let t = f32::from(state.morph_step.min(KEYBOARD_BUBBLE_MORPH_STEPS))
        / f32::from(KEYBOARD_BUBBLE_MORPH_STEPS);
    let cx = KEYBOARD_BUBBLE_WIDTH as f32 * 0.5;
    let cy = KEYBOARD_BUBBLE_HEIGHT as f32 * 0.5;
    let w = KEYBOARD_BUBBLE_ORB_PX + (KEYBOARD_BUBBLE_PILL_W_PX - KEYBOARD_BUBBLE_ORB_PX) * t;
    let h = KEYBOARD_BUBBLE_ORB_PX + (KEYBOARD_BUBBLE_PILL_H_PX - KEYBOARD_BUBBLE_ORB_PX) * t;
    let pill_rect = Rect::new(cx - w * 0.5, cy - h * 0.5, w, h).inset(8.0);
    let radius = pill_rect.h * 0.5;

    vision::glass_ornament_mode(
        canvas,
        pill_rect,
        radius,
        vision::GlassMode::from(state.glass_blur),
    );
    if state.hovered {
        canvas.fill_rounded_rect(pill_rect, radius, vision::CARD_HOVER);
    }

    let icon_x = cx + (116.0 - cx) * t;
    draw_icon(
        canvas,
        Icon::Keyboard,
        Point::new(icon_x, cy),
        48.0,
        vision::INK_1,
    );

    let label_alpha = ((t - 0.35) / 0.55).clamp(0.0, 1.0);
    if label_alpha > 0.04 {
        let prev_clip = canvas.set_clip(pill_rect.intersect(canvas.clip()));
        let alpha = (label_alpha * 255.0).round() as u8;
        let label_x = icon_x + 40.0;
        let label_rect = Rect::new(
            label_x,
            pill_rect.y,
            (pill_rect.right() - (icon_x + 54.0)).max(0.0),
            pill_rect.h,
        );
        fonts.draw_in(
            canvas,
            TextStyle::new(28.0, Weight::Bold, vision::INK_1.with_alpha(alpha)),
            label_rect,
            Align::Start,
            TextId::ToolbarKeyboard.text(state.language),
        );
        canvas.set_clip(prev_clip);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::menu::keyboard::{
        build_layout_for, KeyboardBubblePainter, KeyboardPainter, MOD_CTRL, MOD_META, MOD_SHIFT,
    };
    use snail_ui::{encode_ppm, Appearance, Language};

    #[test]
    fn vision_keyboard_renders_pc_vrc_and_snail_key() {
        let mut painter = KeyboardPainter::new(Appearance::Nacar).unwrap();
        let compact_canvas = painter.paint(KeyboardVisualState {
            modifiers: MOD_META | MOD_CTRL,
            hovered: [Some(18), None],
            pressed: [None, Some(22)],
            language: Language::Spanish,
            layout: KeyboardLayout::Es,
            full_layout: false,
            ..KeyboardVisualState::default()
        });
        let compact_hash = snail_ui::canvas_hash(compact_canvas);

        // Verify cached hover transition produces pixel-identical output to a fresh painter.
        let mut fresh = KeyboardPainter::new(Appearance::Nacar).unwrap();
        let next_state = KeyboardVisualState {
            modifiers: MOD_META | MOD_CTRL,
            hovered: [Some(19), None],
            pressed: [None, Some(22)],
            language: Language::Spanish,
            layout: KeyboardLayout::Es,
            full_layout: false,
            hovered_top: [Some(KeyboardTopAction::ToggleLayout), None],
            ..KeyboardVisualState::default()
        };
        let cached_hash = snail_ui::canvas_hash(painter.paint(next_state.clone()));
        let fresh_hash = snail_ui::canvas_hash(fresh.paint(next_state));
        assert_eq!(cached_hash, fresh_hash);

        let full_hash = snail_ui::canvas_hash(painter.paint(KeyboardVisualState {
            full_layout: true,
            language: Language::Spanish,
            layout: KeyboardLayout::Es,
            ..KeyboardVisualState::default()
        }));
        assert_ne!(compact_hash, full_hash);

        let vrc_canvas = painter.paint(KeyboardVisualState {
            mode: KeyboardMode::VrcChat,
            language: Language::Spanish,
            layout: KeyboardLayout::Es,
            modifiers: MOD_SHIFT,
            chat_buffer: "Hola desde visionOS oscuro".to_owned(),
            hovered_top: [Some(KeyboardTopAction::ChatSend), None],
            ..KeyboardVisualState::default()
        });
        let vrc_hash = snail_ui::canvas_hash(vrc_canvas);
        assert_ne!(compact_hash, vrc_hash);

        // Verify SnailXR key icon and inline Hide keycap pixels are painted.
        let win_key = build_layout_for(false)
            .into_iter()
            .find(|k| {
                matches!(
                    k.kind,
                    KeyKind::StickyModifier {
                        code: KEY_LEFTMETA,
                        ..
                    }
                )
            })
            .unwrap();
        assert!(
            vrc_canvas.pixel(
                win_key.rect.center().x as u32,
                win_key.rect.center().y as u32
            )[3] > 0
        );
        let hide_key = build_layout_for(false)
            .into_iter()
            .find(|k| k.kind == KeyKind::Hide)
            .unwrap();
        assert!(
            vrc_canvas.pixel(
                hide_key.rect.center().x as u32,
                hide_key.rect.center().y as u32
            )[3] > 0
        );

        if let Ok(dir) = std::env::var("SNAIL_DUMP_VISION_DIR") {
            let _ = std::fs::create_dir_all(&dir);
            let dark_bg = Color::rgb(12, 14, 18);
            let compact = painter.paint(KeyboardVisualState {
                modifiers: MOD_META,
                hovered: [Some(18), None],
                language: Language::Spanish,
                layout: KeyboardLayout::Es,
                full_layout: false,
                ..KeyboardVisualState::default()
            });
            let _ = std::fs::write(
                format!("{dir}/kb_compact.ppm"),
                encode_ppm(compact, dark_bg),
            );
            let full = painter.paint(KeyboardVisualState {
                modifiers: MOD_CTRL,
                language: Language::Spanish,
                layout: KeyboardLayout::Es,
                full_layout: true,
                ..KeyboardVisualState::default()
            });
            let _ = std::fs::write(format!("{dir}/kb_full.ppm"), encode_ppm(full, dark_bg));

            let vrc_fresh = painter.paint(KeyboardVisualState {
                mode: KeyboardMode::VrcChat,
                language: Language::Spanish,
                layout: KeyboardLayout::Es,
                chat_buffer: "Probando chat en VRChat".to_owned(),
                hovered_top: [Some(KeyboardTopAction::ChatSend), None],
                ..KeyboardVisualState::default()
            });
            let _ = std::fs::write(format!("{dir}/kb_vrc.ppm"), encode_ppm(vrc_fresh, dark_bg));

            let mut fonts = Fonts::with_set(Appearance::Nacar.font_category().set()).unwrap();
            let mut bp = KeyboardBubblePainter::new(Appearance::Nacar);
            let b_orb = bp.paint(&mut fonts, KeyboardBubbleVisualState::default());
            let _ = std::fs::write(
                format!("{dir}/kb_bubble_orb.ppm"),
                encode_ppm(b_orb, dark_bg),
            );
            let b_pill = bp.paint(
                &mut fonts,
                KeyboardBubbleVisualState {
                    hovered: true,
                    morph_step: KEYBOARD_BUBBLE_MORPH_STEPS,
                    language: Language::Spanish,
                    glass_blur: false,
                },
            );
            let _ = std::fs::write(
                format!("{dir}/kb_bubble_pill.ppm"),
                encode_ppm(b_pill, dark_bg),
            );
        }

        if let Ok(dir) = std::env::var("SNAIL_DUMP_VISION_RGBA_DIR") {
            let _ = std::fs::create_dir_all(&dir);
            let compact = painter.paint(KeyboardVisualState {
                modifiers: MOD_META,
                hovered: [Some(18), None],
                language: Language::Spanish,
                layout: KeyboardLayout::Es,
                full_layout: false,
                ..KeyboardVisualState::default()
            });
            let _ = std::fs::write(
                format!("{dir}/kb_compact.rgba"),
                vision::encode_rgba_dump(compact),
            );
            let compact_en = painter.paint(KeyboardVisualState {
                language: Language::English,
                layout: KeyboardLayout::En,
                full_layout: false,
                ..KeyboardVisualState::default()
            });
            let _ = std::fs::write(
                format!("{dir}/kb_compact_en.rgba"),
                vision::encode_rgba_dump(compact_en),
            );
            let full = painter.paint(KeyboardVisualState {
                modifiers: MOD_CTRL,
                language: Language::Spanish,
                layout: KeyboardLayout::Es,
                full_layout: true,
                ..KeyboardVisualState::default()
            });
            let _ = std::fs::write(
                format!("{dir}/kb_full.rgba"),
                vision::encode_rgba_dump(full),
            );
            let vrc = painter.paint(KeyboardVisualState {
                mode: KeyboardMode::VrcChat,
                language: Language::Spanish,
                layout: KeyboardLayout::Es,
                chat_buffer: "Probando chat en VRChat".to_owned(),
                hovered_top: [Some(KeyboardTopAction::ChatSend), None],
                ..KeyboardVisualState::default()
            });
            let _ = std::fs::write(format!("{dir}/kb_vrc.rgba"), vision::encode_rgba_dump(vrc));
        }
    }
}

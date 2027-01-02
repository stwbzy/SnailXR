//! Pure visionOS dark-mode spatial glass painters for the floating virtual
//! monitor bar (`OVERLAY_EX_V1`) matching Prototype v2 1:1.
//!
//! Layout:
//! - Left smoked-glass ornament pill: monitor chips (`1`, `2`, ...) + divider + `Teclado` button
//! - Center subtle grab capsule
//! - Right smoked-glass ornament pill: `Anclaje ▾` + `Pantalla ▾`
//! - Detached circular `(×)` glass close button
//! - Floating `Pantalla` popover (`416 × 118`) containing continuous `Opacidad` slider + `Curvar` / `Rotar` / `Bloquear`
//! - Floating `Anclaje` popover (`344 × 60`) containing `Mundo` / `Cabeza` / `Mano`

use snail_ui::vision;
use snail_ui::{
    draw_icon, Align, Canvas, Color, Fonts, GooField, GooScene, GooSprite, Icon, Point, Rect,
    TextId, TextStyle, Weight,
};

use super::desktop_toolbar::{
    geometry_for, geometry_for_floats, DesktopAnchorMode, ToolbarAction, ToolbarAtlasLayout,
    ToolbarAtlasState, ToolbarHover, ToolbarPresenceFrame, ToolbarState, ANCHOR_DRAWER_H, CLOSE_R,
    DRAWER_STEPS, FULL_AW, FULL_SW, REVEAL_STEPS, SCREEN_DRAWER_H, TOOLBAR_ATLAS_SIZE,
    TOOLBAR_HEIGHT, TOOLBAR_WIDTH,
};

/// Master switch for the visionOS dark-mode monitor toolbar aesthetic.
pub(crate) const ENABLED: bool = true;

/// Returns toolbar-space `(Rect, corner_radius_px)` panels for real GPU backdrop blur.
pub(crate) fn blur_rects(state: &ToolbarState, frame: ToolbarPresenceFrame) -> Vec<(Rect, f32)> {
    let mut out = Vec::with_capacity(6);
    if !frame.visible || frame.reveal <= 0.2 {
        return out;
    }
    let g = geometry_for_floats(
        state,
        frame.reveal.clamp(0.0, 1.0),
        frame.anchor.clamp(0.0, 1.0),
        frame.screen.clamp(0.0, 1.0),
    );
    out.push((g.left_pill, g.left_pill.h * 0.5));
    out.push((g.right_pill, g.right_pill.h * 0.5));
    out.push((
        Rect::new(
            g.close_center.x - CLOSE_R,
            g.close_center.y - CLOSE_R,
            CLOSE_R * 2.0,
            CLOSE_R * 2.0,
        ),
        CLOSE_R,
    ));
    if frame.anchor > 0.25 {
        out.push((g.anchor_drawer, 16.0));
    }
    if frame.screen > 0.25 {
        out.push((g.screen_drawer, 20.0));
    }
    out
}

fn fill_clipped_progress(canvas: &mut Canvas, rect: Rect, radius: f32, fill_w: f32, color: Color) {
    let fill_w = fill_w.clamp(0.0, rect.w);
    if fill_w <= 0.5 {
        return;
    }
    let prev = canvas.set_clip(Rect::new(rect.x, rect.y, fill_w, rect.h).intersect(canvas.clip()));
    canvas.fill_rounded_rect(rect, radius, color);
    canvas.set_clip(prev);
}

/// Paints Standable's iconic colored emblem (white figure with blue top-left and
/// green bottom-right edges) centered inside a circular monitor-bar chip.
fn draw_standable_logo(canvas: &mut Canvas, center: Point, size: f32) {
    let origin = Point::new(center.x - size * 0.5, center.y - size * 0.5);
    let draw_shape = |canvas: &mut Canvas, dx: f32, dy: f32, grow: f32, color: Color| {
        let pt =
            |nx: f32, ny: f32| Point::new(origin.x + nx * size + dx, origin.y + ny * size + dy);
        let limb_w = size * 0.215 + grow * 2.0;
        let head_r = size * 0.165 + grow;
        // Head circle (top-right)
        canvas.fill_circle(pt(0.755, 0.215), head_r, color);
        // Raised left arm (top-left -> chest)
        canvas.line(pt(0.325, 0.195), pt(0.575, 0.445), limb_w, color);
        // Left leg (chest -> bottom-left)
        canvas.line(pt(0.535, 0.465), pt(0.195, 0.785), limb_w, color);
        // Right leg (chest -> bottom-right)
        canvas.line(pt(0.560, 0.455), pt(0.805, 0.680), limb_w, color);
        // Vertical stand trunk (center -> flat bottom)
        let trunk_w = limb_w * 0.98;
        let trunk_x = origin.x + 0.525 * size + dx - trunk_w * 0.5;
        let trunk_y = origin.y + 0.535 * size + dy;
        let trunk_h = (0.395 * size + grow).max(1.0);
        canvas.fill_rect(Rect::new(trunk_x, trunk_y, trunk_w, trunk_h), color);
    };

    let border = (size * 0.042).max(1.0);
    let green = Color::rgb(35, 166, 14);
    let blue = Color::rgb(24, 126, 214);
    let body = Color::rgb(232, 235, 240);

    // Subtle bottom-right green edge, top-left blue edge, clean light figure on top.
    draw_shape(canvas, size * 0.036, size * 0.038, border, green);
    draw_shape(canvas, -size * 0.034, -size * 0.022, border, blue);
    draw_shape(canvas, 0.0, 0.0, 0.0, body);
}

#[allow(clippy::too_many_arguments)]
fn paint_rail_contents(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    state: &ToolbarState,
    left_pill: Rect,
    grab_pill: Rect,
    right_pill: Rect,
    divider: Option<Rect>,
    monitors: &[(Rect, u32, usize, bool)],
    standable_btn: Option<(Rect, u32, bool)>,
    keyboard_btn: Rect,
    gamepad_btn: Rect,
    anchor_valve: Rect,
    screen_valve: Rect,
    ao_open: bool,
    so_open: bool,
) {
    let mode = vision::GlassMode::from(state.glass_blur);
    // 1. Left smoked-glass ornament pill (Monitors + Divider + Teclado).
    vision::glass_ornament_mode(canvas, left_pill, left_pill.h * 0.5, mode);

    if let Some(div) = divider {
        canvas.fill_rounded_rect(div, 0.75, vision::HAIRLINE);
    }

    for (rect, id, num, active) in monitors {
        let act = ToolbarAction::SelectMonitor(*id);
        let hovered = state.hovered == Some(ToolbarHover::Action(act));
        let pressed = state.pressed == Some(act);
        let btn_r = vision::press_inset(*rect, pressed);
        let fg = vision::pill(canvas, btn_r, *active, hovered || pressed);
        let label = format!("{num}");
        fonts.draw_in(
            canvas,
            TextStyle::new(17.5, Weight::Bold, fg).tabular(),
            btn_r,
            Align::Center,
            &label,
        );
    }

    if let Some((rect, id, active)) = standable_btn {
        let act = ToolbarAction::SelectMonitor(id);
        let hovered = state.hovered == Some(ToolbarHover::Action(act));
        let pressed = state.pressed == Some(act);
        let btn_r = vision::press_inset(rect, pressed);
        let _ = vision::pill(canvas, btn_r, active, hovered || pressed);
        draw_standable_logo(canvas, btn_r.center(), 24.0);
    }

    if state.loading && monitors.is_empty() && standable_btn.is_none() {
        canvas.fill_circle(
            Point::new(left_pill.x + 20.0, left_pill.center().y),
            5.5,
            vision::BLUE,
        );
    }

    // Teclado pill
    {
        let pressed = state.pressed == Some(ToolbarAction::ToggleKeyboard);
        let r = vision::press_inset(keyboard_btn, pressed);
        let hovered = state.hovered == Some(ToolbarHover::Action(ToolbarAction::ToggleKeyboard));
        let fg = vision::pill(canvas, r, state.keyboard_visible, hovered || pressed);
        draw_icon(
            canvas,
            Icon::Keyboard,
            Point::new(r.x + 24.0, r.center().y),
            20.0,
            fg,
        );
        let style = TextStyle::new(16.5, Weight::Bold, fg);
        let text = TextId::ToolbarKeyboard.text(state.language);
        let text_rect = Rect::new(r.x + 40.0, r.y, r.w - 48.0, r.h);
        let (style, fit) = fonts.shrink_to_fit(style, text, text_rect.w);
        fonts.draw_in(canvas, style, text_rect, Align::Center, &fit);
    }

    // Mando (Gamepad Mode) pill
    {
        let pressed = state.pressed == Some(ToolbarAction::ToggleGamepad);
        let r = vision::press_inset(gamepad_btn, pressed);
        let hovered = state.gamepad_available
            && state.hovered == Some(ToolbarHover::Action(ToolbarAction::ToggleGamepad));
        let fg = if state.gamepad_available {
            vision::pill(canvas, r, state.gamepad_mode, hovered || pressed)
        } else {
            vision::pill(canvas, r, false, false);
            vision::INK_3
        };
        draw_icon(
            canvas,
            Icon::Controller,
            Point::new(r.x + 22.0, r.center().y),
            19.0,
            fg,
        );
        let style = TextStyle::new(16.0, Weight::Bold, fg);
        let text = TextId::ToolbarGamepad.text(state.language);
        let text_rect = Rect::new(r.x + 38.0, r.y, r.w - 44.0, r.h);
        let (style, fit) = fonts.shrink_to_fit(style, text, text_rect.w);
        fonts.draw_in(canvas, style, text_rect, Align::Center, &fit);
    }

    // 2. Center subtle visionOS grabber capsule.
    {
        let rad = grab_pill.h * 0.5;
        vision::drop_shadow(canvas, grab_pill, rad, 1.0);
        canvas.fill_rounded_rect(grab_pill, rad, Color::rgba(235, 238, 245, 132));
        canvas.stroke_rounded_rect(grab_pill, rad, 1.0, Color::rgba(255, 255, 255, 68));
    }

    // 3. Right smoked-glass ornament pill (Anclaje v + Pantalla v).
    vision::glass_ornament_mode(canvas, right_pill, right_pill.h * 0.5, mode);

    // Anchor pill ("Mundo v")
    {
        let r = anchor_valve;
        let hovered = matches!(
            state.hovered,
            Some(ToolbarHover::AnchorValve | ToolbarHover::AnchorBridge)
        ) || ao_open;
        let fg = vision::pill(canvas, r, ao_open, hovered);
        draw_icon(
            canvas,
            state.anchor.icon(),
            Point::new(r.x + 22.0, r.center().y),
            18.5,
            fg,
        );
        let style = TextStyle::new(16.5, Weight::Bold, fg);
        let text = state.anchor.label_id().text(state.language);
        let text_rect = Rect::new(r.x + 36.0, r.y, r.w - 60.0, r.h);
        let (style, fit) = fonts.shrink_to_fit(style, text, text_rect.w);
        fonts.draw_in(canvas, style, text_rect, Align::Center, &fit);
        let chev_x = r.right() - 16.0;
        let chev_y = r.center().y + 0.5;
        if ao_open {
            canvas.line(
                Point::new(chev_x - 4.0, chev_y + 2.0),
                Point::new(chev_x, chev_y - 2.0),
                1.8,
                fg.with_alpha(220),
            );
            canvas.line(
                Point::new(chev_x, chev_y - 2.0),
                Point::new(chev_x + 4.0, chev_y + 2.0),
                1.8,
                fg.with_alpha(220),
            );
        } else {
            draw_icon(
                canvas,
                Icon::ChevronDown,
                Point::new(chev_x, chev_y),
                14.0,
                fg.with_alpha(210),
            );
        }
    }

    // Screen popover pill ("Pantalla v")
    {
        let r = screen_valve;
        let hovered = matches!(
            state.hovered,
            Some(ToolbarHover::ScreenValve | ToolbarHover::ScreenBridge)
        ) || so_open;
        let fg = vision::pill(canvas, r, so_open, hovered);
        draw_icon(
            canvas,
            Icon::Sliders,
            Point::new(r.x + 22.0, r.center().y),
            18.5,
            fg,
        );
        let style = TextStyle::new(16.5, Weight::Bold, fg);
        let text = TextId::ToolbarScreen.text(state.language);
        let text_rect = Rect::new(r.x + 36.0, r.y, r.w - 60.0, r.h);
        let (style, fit) = fonts.shrink_to_fit(style, text, text_rect.w);
        fonts.draw_in(canvas, style, text_rect, Align::Center, &fit);
        let chev_x = r.right() - 16.0;
        let chev_y = r.center().y + 0.5;
        if so_open {
            canvas.line(
                Point::new(chev_x - 4.0, chev_y + 2.0),
                Point::new(chev_x, chev_y - 2.0),
                1.8,
                fg.with_alpha(220),
            );
            canvas.line(
                Point::new(chev_x, chev_y - 2.0),
                Point::new(chev_x + 4.0, chev_y + 2.0),
                1.8,
                fg.with_alpha(220),
            );
        } else {
            draw_icon(
                canvas,
                Icon::ChevronDown,
                Point::new(chev_x, chev_y),
                14.0,
                fg.with_alpha(210),
            );
        }
    }
}

fn paint_close_disc(canvas: &mut Canvas, state: &ToolbarState, center: Point) {
    let hovered = state.hovered == Some(ToolbarHover::Action(ToolbarAction::Close));
    let pressed = state.pressed == Some(ToolbarAction::Close);
    let r = CLOSE_R - 2.0 - if pressed { 1.5 } else { 0.0 };
    let rect = Rect::new(center.x - r, center.y - r, r * 2.0, r * 2.0);
    vision::glass_ornament_mode(canvas, rect, r, vision::GlassMode::from(state.glass_blur));
    if hovered || pressed {
        canvas.fill_circle(
            center,
            r - 1.0,
            vision::RED.with_alpha(if pressed { 76 } else { 52 }),
        );
        let ring = Rect::new(
            center.x - (r - 0.5),
            center.y - (r - 0.5),
            (r - 0.5) * 2.0,
            (r - 0.5) * 2.0,
        );
        canvas.stroke_rounded_rect(ring, r - 0.5, 1.0, vision::RED.with_alpha(120));
    }
    let icon_col = if hovered || pressed {
        vision::RED
    } else {
        vision::INK_1
    };
    draw_icon(canvas, Icon::Close, center, 22.0, icon_col);
}

fn paint_anchor_drawer_contents(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    state: &ToolbarState,
    a_plate: Rect,
    items: &[(Rect, DesktopAnchorMode); 3],
) {
    vision::glass_ornament_mode(
        canvas,
        a_plate,
        26.0,
        vision::GlassMode::from(state.glass_blur),
    );
    let prev_clip = canvas.set_clip(a_plate.intersect(canvas.clip()));
    for (rect, mode) in items {
        let on = state.anchor == *mode;
        let act = ToolbarAction::SetAnchor(*mode);
        let hovered = state.hovered == Some(ToolbarHover::Action(act));
        let pressed = state.pressed == Some(act);
        let btn_r = vision::press_inset(*rect, pressed);
        let fg = vision::pill(canvas, btn_r, on, hovered || pressed);
        draw_icon(
            canvas,
            mode.icon(),
            Point::new(btn_r.x + 20.0, btn_r.center().y),
            17.5,
            fg,
        );
        let style = TextStyle::new(15.0, Weight::Bold, fg);
        let text = mode.label_id().text(state.language);
        let text_rect = Rect::new(btn_r.x + 34.0, btn_r.y, btn_r.w - 40.0, btn_r.h);
        let (style, fit) = fonts.shrink_to_fit(style, text, text_rect.w);
        fonts.draw_in(canvas, style, text_rect, Align::Center, &fit);
    }
    canvas.set_clip(prev_clip);
}

fn paint_screen_drawer_contents(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    state: &ToolbarState,
    s_plate: Rect,
    opacity_slider: Rect,
    items: &[(Rect, ToolbarAction, Icon, TextId, bool); 3],
) {
    vision::glass_ornament_mode(
        canvas,
        s_plate,
        24.0,
        vision::GlassMode::from(state.glass_blur),
    );
    let prev_clip = canvas.set_clip(s_plate.intersect(canvas.clip()));

    // Row 1: "Opacidad" + horizontal progress pill + "100%"
    let label_r = Rect::new(s_plate.x + 16.0, opacity_slider.y, 86.0, opacity_slider.h);
    let style = TextStyle::new(16.0, Weight::Medium, vision::INK_1);
    let text = TextId::ToolbarOpacity.text(state.language);
    let (style, fit) = fonts.shrink_to_fit(style, text, label_r.w);
    fonts.draw_in(canvas, style, label_r, Align::Start, &fit);

    let track = Rect::new(
        opacity_slider.x,
        opacity_slider.center().y - 4.0,
        opacity_slider.w,
        8.0,
    );
    let hovered_op = matches!(
        state.hovered,
        Some(ToolbarHover::Action(ToolbarAction::SetOpacity(_)))
    ) || matches!(state.pressed, Some(ToolbarAction::SetOpacity(_)));
    let pct = state.opacity_pct.clamp(25, 100);
    let frac = f32::from(pct - 25) / 75.0;
    let fill_w = (track.w * frac).clamp(0.0, track.w);
    canvas.fill_rounded_rect(track, 4.0, Color::rgba(255, 255, 255, 34));
    fill_clipped_progress(
        canvas,
        track,
        4.0,
        fill_w.max(4.0),
        Color::rgba(248, 249, 252, 232),
    );
    canvas.stroke_rounded_rect(
        track,
        4.0,
        1.0,
        Color::rgba(255, 255, 255, if hovered_op { 96 } else { 26 }),
    );
    let thumb_x = track.x + fill_w;
    let thumb_y = track.center().y;
    canvas.fill_circle(
        Point::new(thumb_x, thumb_y + 1.5),
        11.0,
        Color::rgba(0, 0, 0, 72),
    );
    canvas.fill_circle(
        Point::new(thumb_x, thumb_y),
        if hovered_op { 10.0 } else { 9.0 },
        Color::WHITE,
    );

    let val_r = Rect::new(
        opacity_slider.right() + 10.0,
        opacity_slider.y,
        (s_plate.right() - 16.0 - (opacity_slider.right() + 10.0)).max(44.0),
        opacity_slider.h,
    );
    let val_str = format!("{pct}%");
    fonts.draw_in(
        canvas,
        TextStyle::new(16.0, Weight::Bold, vision::INK_1).tabular(),
        val_r,
        Align::End,
        &val_str,
    );

    // Row 2: Curvar / Rotar / Bloquear
    for (rect, action, icon, label_id, on) in items {
        let hovered = state.hovered == Some(ToolbarHover::Action(*action));
        let pressed = state.pressed == Some(*action);
        let btn_r = vision::press_inset(*rect, pressed);
        let fg = vision::pill(canvas, btn_r, *on, hovered || pressed);
        draw_icon(
            canvas,
            *icon,
            Point::new(btn_r.x + 20.0, btn_r.center().y),
            18.0,
            fg,
        );
        let style = TextStyle::new(15.0, Weight::Bold, fg);
        let text = label_id.text(state.language);
        let text_rect = Rect::new(btn_r.x + 34.0, btn_r.y, btn_r.w - 42.0, btn_r.h);
        let (style, fit) = fonts.shrink_to_fit(style, text, text_rect.w);
        fonts.draw_in(canvas, style, text_rect, Align::Center, &fit);
    }

    canvas.set_clip(prev_clip);
}

/// Paints the static sprite atlas (`1120 × 240`) in pure visionOS dark glass.
pub(crate) fn paint_atlas(
    fonts: &mut Fonts,
    atlas_state: &ToolbarAtlasState,
) -> (Canvas, ToolbarAtlasLayout) {
    let state = ToolbarState::from(atlas_state);
    let g = geometry_for_floats(&state, 1.0, 1.0, 1.0);
    let mut canvas = Canvas::new(TOOLBAR_ATLAS_SIZE.0, TOOLBAR_ATLAS_SIZE.1);

    let shift_rect = |r: Rect, dx: f32, dy: f32| Rect::new(r.x + dx, r.y + dy, r.w, r.h);
    let r_dx = 2.0 - g.lens.x;
    let r_dy = 2.0 - g.lens.y;
    let a_lens = shift_rect(g.lens, r_dx, r_dy);
    let a_left = shift_rect(g.left_pill, r_dx, r_dy);
    let a_grab = shift_rect(g.grab_pill, r_dx, r_dy);
    let a_right = shift_rect(g.right_pill, r_dx, r_dy);
    let a_div = g.divider.map(|d| shift_rect(d, r_dx, r_dy));
    let a_mons: Vec<(Rect, u32, usize, bool)> = g
        .monitors
        .iter()
        .map(|(r, id, n, on)| (shift_rect(*r, r_dx, r_dy), *id, *n, *on))
        .collect();
    let ao_open = matches!(
        state.hovered,
        Some(
            ToolbarHover::AnchorValve
                | ToolbarHover::AnchorBridge
                | ToolbarHover::Action(ToolbarAction::SetAnchor(_))
        )
    );
    let so_open = matches!(
        state.hovered,
        Some(
            ToolbarHover::ScreenValve
                | ToolbarHover::ScreenBridge
                | ToolbarHover::Action(
                    ToolbarAction::ToggleRotate
                        | ToolbarAction::ToggleLock
                        | ToolbarAction::ToggleCurve
                        | ToolbarAction::SetOpacity(_)
                )
        )
    );
    paint_rail_contents(
        &mut canvas,
        fonts,
        &state,
        a_left,
        a_grab,
        a_right,
        a_div,
        &a_mons,
        g.standable_btn
            .map(|(r, id, on)| (shift_rect(r, r_dx, r_dy), id, on)),
        shift_rect(g.keyboard_btn, r_dx, r_dy),
        shift_rect(g.gamepad_btn, r_dx, r_dy),
        shift_rect(g.anchor_valve, r_dx, r_dy),
        shift_rect(g.screen_valve, r_dx, r_dy),
        ao_open,
        so_open,
    );
    let rail_lens_sprite = Rect::new(0.0, 0.0, a_lens.w + 4.0, a_lens.h + 4.0);

    let close_c = Point::new(1074.0, 32.0);
    paint_close_disc(&mut canvas, &state, close_c);
    let close_disc_sprite = Rect::new(1042.0, 0.0, 64.0, 64.0);

    // Anclaje drawer sprite at (0..348, 72..136)
    let a_plate_orig = g.anchor_drawer;
    let adx = 2.0 - a_plate_orig.x;
    let ady = 74.0 - a_plate_orig.y;
    let a_plate = shift_rect(a_plate_orig, adx, ady);
    let a_items = g.anchor_items.map(|(r, m)| (shift_rect(r, adx, ady), m));
    paint_anchor_drawer_contents(&mut canvas, fonts, &state, a_plate, &a_items);
    let anchor_sprite = Rect::new(0.0, 72.0, FULL_AW + 4.0, ANCHOR_DRAWER_H + 4.0);

    // Pantalla unified popover sprite at (358..778, 72..194)
    let s_plate_orig = g.screen_drawer;
    let sdx = 360.0 - s_plate_orig.x;
    let sdy = 74.0 - s_plate_orig.y;
    let s_plate = shift_rect(s_plate_orig, sdx, sdy);
    let s_op = shift_rect(g.opacity_slider, sdx, sdy);
    let s_items = g
        .screen_items
        .map(|(r, a, ic, t, on)| (shift_rect(r, sdx, sdy), a, ic, t, on));
    paint_screen_drawer_contents(&mut canvas, fonts, &state, s_plate, s_op, &s_items);
    let screen_sprite = Rect::new(358.0, 72.0, FULL_SW + 4.0, SCREEN_DRAWER_H + 4.0);

    // Neutral visionOS retracted bottom grab hairline at (0..900, 222..231)
    let hairline_r = Rect::new(2.0, 224.0, 896.0, 5.0);
    canvas.fill_rounded_rect(hairline_r, 2.5, Color::rgba(255, 255, 255, 132));
    let hairline_sprite = Rect::new(0.0, 222.0, 900.0, 9.0);

    (
        canvas,
        ToolbarAtlasLayout {
            rail_lens: rail_lens_sprite,
            close_disc: close_disc_sprite,
            anchor_drawer: anchor_sprite,
            screen_drawer: screen_sprite,
            hairline: hairline_sprite,
        },
    )
}

/// Builds the 72–120 FPS GPU `GooScene` with an empty liquid field (sprites only).
pub(crate) fn scene(
    state: &ToolbarState,
    layout: &ToolbarAtlasLayout,
    frame: ToolbarPresenceFrame,
) -> GooScene {
    let r = frame.reveal.clamp(0.0, 1.04);
    let ao = frame.anchor.clamp(0.0, 1.04);
    let so = frame.screen.clamp(0.0, 1.04);
    let g = geometry_for_floats(state, r, ao, so);
    let mut scene = GooScene::new(GooField::new(0.0), state.appearance.liquid());

    let hairline_op = (1.0 - r * 1.4).clamp(0.0, 1.0);
    if hairline_op > 0.01 {
        scene.push_sprite(
            GooSprite::new(
                layout.hairline,
                Point::new(560.0, TOOLBAR_HEIGHT as f32 - 4.5),
            )
            .with_opacity(hairline_op),
        );
    }
    let full_g = geometry_for_floats(state, r, 1.0, 1.0);
    if r > 0.01 {
        let rail_op = (r / 0.28).clamp(0.0, 1.0);
        scene.push_sprite(GooSprite::new(layout.rail_lens, g.lens.center()).with_opacity(rail_op));
        let close_sc = 0.90 + 0.10 * r.clamp(0.0, 1.0);
        scene.push_sprite(
            GooSprite::new(layout.close_disc, g.close_center)
                .sized(
                    layout.close_disc.w * close_sc,
                    layout.close_disc.h * close_sc,
                )
                .with_opacity(rail_op),
        );
        if ao > 0.02 {
            let t = ao.clamp(0.0, 1.0);
            let a_op = ((t - 0.06) / 0.55).clamp(0.0, 1.0) * rail_op;
            if a_op > 0.01 {
                let sc = 0.92 + 0.08 * t;
                let lift_y = (1.0 - t) * 10.0;
                let center = Point::new(
                    full_g.anchor_drawer.center().x,
                    full_g.anchor_drawer.center().y + lift_y,
                );
                scene.push_sprite(
                    GooSprite::new(layout.anchor_drawer, center)
                        .sized(layout.anchor_drawer.w * sc, layout.anchor_drawer.h * sc)
                        .with_opacity(a_op),
                );
            }
        }
        if so > 0.02 {
            let t = so.clamp(0.0, 1.0);
            let s_op = ((t - 0.06) / 0.55).clamp(0.0, 1.0) * rail_op;
            if s_op > 0.01 {
                let sc = 0.92 + 0.08 * t;
                let lift_y = (1.0 - t) * 10.0;
                let center = Point::new(
                    full_g.screen_drawer.center().x,
                    full_g.screen_drawer.center().y + lift_y,
                );
                scene.push_sprite(
                    GooSprite::new(layout.screen_drawer, center)
                        .sized(layout.screen_drawer.w * sc, layout.screen_drawer.h * sc)
                        .with_opacity(s_op),
                );
            }
        }
    }
    scene
}

/// CPU fallback painter in pure visionOS dark glass.
pub(crate) fn paint(fonts: &mut Fonts, state: &ToolbarState) -> Canvas {
    let mut canvas = Canvas::new(TOOLBAR_WIDTH, TOOLBAR_HEIGHT);
    let reveal = f32::from(state.reveal_step.min(REVEAL_STEPS)) / f32::from(REVEAL_STEPS);
    let hairline = Rect::new(112.0, TOOLBAR_HEIGHT as f32 - 7.0, 896.0, 5.0);
    let hairline_alpha = ((1.0 - reveal * 1.4).clamp(0.0, 1.0) * 140.0).round() as u8;
    if hairline_alpha > 0 {
        canvas.fill_rounded_rect(hairline, 2.5, Color::rgba(255, 255, 255, hairline_alpha));
    }

    if state.reveal_step == 0 {
        return canvas;
    }

    let g = geometry_for(state);
    let ao = f32::from(state.anchor_step.min(DRAWER_STEPS)) / f32::from(DRAWER_STEPS);
    let so = f32::from(state.screen_step.min(DRAWER_STEPS)) / f32::from(DRAWER_STEPS);

    paint_rail_contents(
        &mut canvas,
        fonts,
        state,
        g.left_pill,
        g.grab_pill,
        g.right_pill,
        g.divider,
        &g.monitors,
        g.standable_btn,
        g.keyboard_btn,
        g.gamepad_btn,
        g.anchor_valve,
        g.screen_valve,
        state.anchor_step >= 4,
        state.screen_step >= 4,
    );
    paint_close_disc(&mut canvas, state, g.close_center);
    if state.anchor_step >= 4 && ((ao - 0.25) / 0.65).clamp(0.0, 1.0) > 0.05 {
        paint_anchor_drawer_contents(&mut canvas, fonts, state, g.anchor_drawer, &g.anchor_items);
    }
    if state.screen_step >= 4 && ((so - 0.25) / 0.65).clamp(0.0, 1.0) > 0.05 {
        paint_screen_drawer_contents(
            &mut canvas,
            fonts,
            state,
            g.screen_drawer,
            g.opacity_slider,
            &g.screen_items,
        );
    }

    canvas
}

#[cfg(test)]
mod tests {
    use super::*;
    use snail_ui::{encode_ppm, Appearance, Language};

    #[test]
    fn vision_toolbar_renders_open_and_drawers_cleanly() {
        let mut fonts = Fonts::with_set(Appearance::Nacar.font_category().set()).unwrap();

        let render_case = |fonts: &mut Fonts, state: ToolbarState, anchor_f: f32, screen_f: f32| {
            let (atlas, layout) = paint_atlas(fonts, &state.atlas_state());
            let s = scene(
                &state,
                &layout,
                ToolbarPresenceFrame {
                    reveal: 1.0,
                    anchor: anchor_f,
                    screen: screen_f,
                    reveal_step: REVEAL_STEPS,
                    anchor_step: state.anchor_step,
                    screen_step: state.screen_step,
                    visible: true,
                    accepts_input: true,
                },
            );
            let mut canvas = Canvas::new(TOOLBAR_WIDTH, TOOLBAR_HEIGHT);
            canvas.goo_scene(&s, &atlas);
            canvas
        };

        let base = ToolbarState {
            monitors: vec![(1, "HDMI-A-1".into()), (2, "DP-1".into())],
            active_source: Some(1),
            keyboard_visible: false,
            curved: true,
            opacity_pct: 80,
            reveal_step: REVEAL_STEPS,
            language: Language::Spanish,
            ..ToolbarState::default()
        };
        let open_canvas = render_case(&mut fonts, base.clone(), 0.0, 0.0);
        let g = geometry_for(&base);
        assert!(
            open_canvas.pixel(
                g.keyboard_btn.center().x as u32,
                g.keyboard_btn.center().y as u32
            )[3] > 0
        );
        assert!(open_canvas.pixel(g.close_center.x as u32, g.close_center.y as u32)[3] > 0);

        let scr_state = ToolbarState {
            screen_step: DRAWER_STEPS,
            hovered: Some(ToolbarHover::ScreenValve),
            ..base.clone()
        };
        let scr_canvas = render_case(&mut fonts, scr_state.clone(), 0.0, 1.0);
        let gs = geometry_for(&scr_state);
        assert!(
            scr_canvas.pixel(
                gs.screen_drawer.center().x as u32,
                gs.screen_drawer.center().y as u32
            )[3] > 0
        );

        let anc_state = ToolbarState {
            anchor_step: DRAWER_STEPS,
            hovered: Some(ToolbarHover::AnchorValve),
            ..base
        };
        let anc_canvas = render_case(&mut fonts, anc_state.clone(), 1.0, 0.0);
        let ga = geometry_for(&anc_state);
        assert!(
            anc_canvas.pixel(
                ga.anchor_drawer.center().x as u32,
                ga.anchor_drawer.center().y as u32
            )[3] > 0
        );

        if let Ok(dir) = std::env::var("SNAIL_DUMP_VISION_DIR") {
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::write(
                format!("{dir}/toolbar_open.ppm"),
                encode_ppm(&scr_canvas, Color::rgb(12, 14, 18)),
            );
        }
        let four_off = ToolbarState {
            monitors: vec![
                (1, "HDMI-A-1".into()),
                (2, "DP-1".into()),
                (3, "DP-2".into()),
                (4, "DP-3".into()),
            ],
            active_source: Some(1),
            gamepad_available: true,
            gamepad_mode: false,
            reveal_step: REVEAL_STEPS,
            language: Language::Spanish,
            ..ToolbarState::default()
        };
        let four_on = ToolbarState {
            gamepad_mode: true,
            ..four_off.clone()
        };
        let four_off_canvas = render_case(&mut fonts, four_off, 0.0, 0.0);
        let four_on_canvas = render_case(&mut fonts, four_on, 0.0, 0.0);

        if let Ok(dir) = std::env::var("SNAIL_DUMP_VISION_RGBA_DIR") {
            let _ = std::fs::create_dir_all(&dir);
            let standable_id = 0x5354_414E;
            let standable_idle = ToolbarState {
                monitors: vec![(1, "HDMI-A-1".into()), (2, "DP-1".into())],
                standable_source_id: Some(standable_id),
                active_source: Some(1),
                gamepad_available: true,
                reveal_step: REVEAL_STEPS,
                language: Language::Spanish,
                ..ToolbarState::default()
            };
            let standable_active = ToolbarState {
                active_source: Some(standable_id),
                ..standable_idle.clone()
            };
            let standable_hover = ToolbarState {
                hovered: Some(ToolbarHover::Action(ToolbarAction::SelectMonitor(
                    standable_id,
                ))),
                ..standable_idle.clone()
            };
            let st_idle_c = render_case(&mut fonts, standable_idle, 0.0, 0.0);
            let st_active_c = render_case(&mut fonts, standable_active, 0.0, 0.0);
            let st_hover_c = render_case(&mut fonts, standable_hover, 0.0, 0.0);
            let _ = std::fs::write(
                format!("{dir}/toolbar_standable_idle.rgba"),
                vision::encode_rgba_dump(&st_idle_c),
            );
            let _ = std::fs::write(
                format!("{dir}/toolbar_standable_hover.rgba"),
                vision::encode_rgba_dump(&st_hover_c),
            );
            let _ = std::fs::write(
                format!("{dir}/toolbar_standable_active.rgba"),
                vision::encode_rgba_dump(&st_active_c),
            );
            let _ = std::fs::write(
                format!("{dir}/toolbar_gp_off.rgba"),
                vision::encode_rgba_dump(&four_off_canvas),
            );
            let _ = std::fs::write(
                format!("{dir}/toolbar_gp_on.rgba"),
                vision::encode_rgba_dump(&four_on_canvas),
            );
            let _ = std::fs::write(
                format!("{dir}/toolbar_open.rgba"),
                vision::encode_rgba_dump(&open_canvas),
            );
            let _ = std::fs::write(
                format!("{dir}/toolbar_screen_pop.rgba"),
                vision::encode_rgba_dump(&scr_canvas),
            );
            let _ = std::fs::write(
                format!("{dir}/toolbar_anchor_pop.rgba"),
                vision::encode_rgba_dump(&anc_canvas),
            );
        }
    }
}

//! The same [`Scene`] without OpenGL: drops with `snail-ui`'s CPU liquid and flat gradients for
//! the plates. Plainer than the shader, with everything in the same place. It is for a PC whose
//! drivers fail and for the checks that run without a graphics card.

use snail_ui::{Canvas, Color, GooField, GooShape, Gradient, LiquidStyle, Paint, Point, Rect};

use crate::glyphs::Glyphs;
use crate::look::{mix, srgb, Inks, Look};
use crate::scene::{Drop, Finish, Item, Mood, Plate, Pool, Scene};

/// Distance at which drops melt together.
const FUSE: f32 = 26.0;

fn scaled(rect: Rect, s: f32) -> Rect {
    Rect::new(rect.x * s, rect.y * s, rect.w * s, rect.h * s)
}

fn faded(color: Color, alpha: f32) -> Color {
    color.with_alpha((f32::from(color.a) * alpha.clamp(0.0, 1.0) + 0.5) as u8)
}

/// Draws `scene` over the whole canvas, which ends up opaque.
pub fn draw(scene: &Scene, glyphs: &mut Glyphs, canvas: &mut Canvas) {
    let (w, h) = (canvas.width() as f32, canvas.height() as f32);
    canvas.reset_clip();
    let sky = scene.matter.sky.map(srgb);
    canvas.fill_rounded_rect_paint(
        Rect::new(0.0, 0.0, w, h),
        0.0,
        Gradient::linear(Point::new(0.0, 0.0), Point::new(0.0, h), &sky),
    );
    let flat = scene.pool.as_ref().map(Pool::flat);
    let drops = flat.as_deref().unwrap_or(&scene.drops);
    for layer in 0..3 {
        pour(scene, drops, canvas, layer);
    }
    for item in &scene.items {
        match item {
            Item::Plate(plate) if plate.alpha > 0.004 => lay(scene, canvas, plate),
            Item::Text(text) if text.alpha > 0.004 => {
                let mask = glyphs.mask(&text.run);
                canvas.set_clip(scaled(text.clip, scene.scale));
                canvas.blend_mask(
                    (text.at.x * scene.scale).round() as i32 + mask.left,
                    (text.at.y * scene.scale).round() as i32 + mask.top,
                    mask.width,
                    mask.height,
                    &mask.coverage,
                    faded(text.color, text.alpha),
                );
                canvas.reset_clip();
            }
            _ => {}
        }
    }
}

fn shape(drop: &Drop, s: f32) -> GooShape {
    let center = Point::new(drop.at.x * s, drop.at.y * s);
    let (rx, ry) = (drop.radii.0 * s, drop.radii.1 * s);
    match drop.lens {
        Some(corner) => GooShape::rounded_rect(
            Rect::new(center.x - rx, center.y - ry, rx * 2.0, ry * 2.0),
            corner * s,
        ),
        None if (rx - ry).abs() < 0.01 => GooShape::circle(center, rx),
        None => GooShape::Ellipse {
            center,
            along: rx,
            across: ry,
            axis: drop.axis,
        },
    }
}

fn pour(scene: &Scene, drops: &[Drop], canvas: &mut Canvas, layer: u8) {
    let s = scene.scale;
    let m = &scene.matter;
    let style = |body: [[f32; 3]; 3], sleep: f32, alpha: u8| {
        let grey = srgb(m.sky[1]);
        LiquidStyle {
            body: body.map(|c| mix(srgb(c), grey, sleep * 0.6).with_alpha(alpha)),
            core_opacity: 0.94,
            rim: m.rim.map(srgb),
            rim_width: 6.0 * s,
            rim_strength: 0.75 * (1.0 - sleep * 0.7),
            glare: Color::WHITE,
            glare_strength: 0.8 * (1.0 - sleep * 0.6),
            light: Point::new(-0.55, -0.85),
        }
    };
    // Liquid of one kind and mood melts; the CPU version does not blend two.
    let mut pools: Vec<(LiquidStyle, GooField)> = Vec::new();
    for drop in drops.iter().filter(|d| d.layer == layer) {
        let body = if drop.ssw > 0.5 { m.ssw } else { m.body };
        let look = match drop.mood {
            Mood::Awake => style(body, 0.0, 255),
            Mood::Asleep(depth) => style(body, depth, 255),
            Mood::Bubble => style(body, 0.0, 70),
        };
        let pool = match pools.iter().position(|(have, _)| *have == look) {
            Some(index) => index,
            None => {
                pools.push((look, GooField::new(FUSE * s)));
                pools.len() - 1
            }
        };
        pools[pool].1.push(shape(drop, s));
    }
    for (style, field) in &pools {
        canvas.goo(field, style);
    }
    for drop in drops.iter().filter(|d| d.layer == layer) {
        if let Some(corner) = drop.lens {
            let edge = drop.bevel.unwrap_or(24.0) * 0.8;
            let (rx, ry) = (drop.radii.0 - edge, drop.radii.1 - edge);
            let rect = Rect::new(drop.at.x - rx, drop.at.y - ry, rx * 2.0, ry * 2.0);
            let plate = srgb([m.plate[0], m.plate[1], m.plate[2]]);
            canvas.fill_rounded_rect(scaled(rect, s), (corner - edge) * s, plate);
        }
    }
}

fn down(rect: Rect, colors: &[Color], alpha: f32) -> Paint {
    let colors: Vec<Color> = colors.iter().map(|c| faded(*c, alpha)).collect();
    Gradient::linear(
        Point::new(rect.x, rect.y),
        Point::new(rect.x + rect.h * 0.25, rect.bottom()),
        &colors,
    )
    .into()
}

fn lay(scene: &Scene, canvas: &mut Canvas, plate: &Plate) {
    let s = scene.scale;
    let rect = scaled(plate.rect, s);
    let radius = (plate.radius * s).min(rect.w.min(rect.h) * 0.5);
    let alpha = plate.alpha;
    canvas.set_clip(scaled(plate.clip, s));
    let mut liquid = |inks: &Inks, body: &[Color; 3]| {
        if inks.glare < 0.35 {
            let shadow = faded(inks.shadow, alpha * 0.45);
            canvas.fill_rounded_rect(rect.translate(0.0, 2.0 * s), radius, shadow);
            canvas.fill_rounded_rect_paint(
                rect,
                radius,
                Gradient::linear(
                    Point::new(rect.x, rect.y),
                    Point::new(rect.x, rect.bottom()),
                    &[faded(body[0], alpha), faded(body[2], alpha)],
                ),
            );
            let rim = Gradient::linear(
                Point::new(rect.x, rect.y),
                Point::new(rect.x, rect.bottom()),
                &[
                    faded(Color::rgba(255, 255, 255, 76), alpha),
                    faded(Color::rgba(255, 255, 255, 18), alpha),
                ],
            );
            canvas.stroke_rounded_rect_paint(rect, radius, 1.2 * s, rim);
            return;
        }
        let shadow = faded(inks.shadow, alpha * 0.5);
        canvas.fill_rounded_rect(rect.translate(0.0, 3.0 * s), radius, shadow);
        canvas.fill_rounded_rect_paint(rect, radius, down(rect, body, alpha));
        let rim = inks.rim.map(|c| faded(c, alpha));
        let rim = Gradient::linear(
            Point::new(rect.x, rect.y),
            Point::new(rect.right(), rect.bottom()),
            &rim,
        );
        canvas.stroke_rounded_rect_paint(rect, radius, 1.6 * s, rim);
        let outline = faded(inks.liquid_rim, alpha * 0.5);
        canvas.stroke_rounded_rect(rect.inset(-s), radius + s, s, outline);
    };
    let inks = &scene.inks;
    match plate.finish {
        Finish::Flat(color) => canvas.fill_rounded_rect(rect, radius, faded(color, alpha)),
        Finish::GlassWindow => {
            canvas.fill_rounded_rect(
                rect.translate(0.0, 6.0 * s),
                radius,
                faded(Color::rgba(0, 0, 0, 96), alpha),
            );
            canvas.fill_rounded_rect(rect, radius, faded(Color::rgba(22, 25, 32, 224), alpha));
            let rim = Gradient::linear(
                Point::new(rect.x, rect.y),
                Point::new(rect.x, rect.bottom()),
                &[
                    faded(Color::rgba(255, 255, 255, 62), alpha),
                    faded(Color::rgba(255, 255, 255, 10), alpha),
                ],
            );
            canvas.stroke_rounded_rect_paint(rect, radius, 1.3 * s, rim);
        }
        Finish::GlassCard => {
            canvas.fill_rounded_rect(rect, radius, faded(Color::rgba(255, 255, 255, 13), alpha));
            let rim = Gradient::linear(
                Point::new(rect.x, rect.y),
                Point::new(rect.x, rect.bottom()),
                &[
                    faded(Color::rgba(255, 255, 255, 38), alpha),
                    faded(Color::rgba(255, 255, 255, 9), alpha),
                ],
            );
            canvas.stroke_rounded_rect_paint(rect, radius, 1.0 * s, rim);
        }
        Finish::Pool => {
            canvas.fill_rounded_rect(rect, radius, faded(scene.hollow(), alpha));
        }
        Finish::Liquid => liquid(inks, &inks.liquid),
        Finish::Go => liquid(inks, &inks.go),
        Finish::Sample(look) => {
            let inks = Look::of(snail_ui::Appearance::CLASSIC[look.min(3)]).inks;
            liquid(&inks, &inks.liquid);
        }
        Finish::Channel => canvas.fill_rounded_rect(rect, radius, faded(inks.accent, alpha)),
        Finish::Knob => {
            canvas.fill_rounded_rect(rect, radius, faded(Color::hex(0xF4F6FA), alpha));
        }
        Finish::Ring => {
            let around = rect.inset(-4.5 * s);
            let color = faded(inks.accent_ink, alpha);
            canvas.stroke_rounded_rect(around, radius + 4.5 * s, 3.0 * s, color);
        }
    }
    canvas.reset_clip();
}

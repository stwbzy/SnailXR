//! The same [`Scene`] without OpenGL. It is for a PC whose drivers fail and for the checks that
//! run without a graphics card.

use snail_ui::{Canvas, Color, Gradient, Paint, Point, Rect};

use crate::glyphs::Glyphs;
use crate::scene::{Finish, Item, Plate, Scene, Visor};

/// Steps a shadow is made of.
const STEPS: usize = 12;

fn scaled(rect: Rect, s: f32) -> Rect {
    Rect::new(rect.x * s, rect.y * s, rect.w * s, rect.h * s)
}

fn faded(color: Color, alpha: f32) -> Color {
    color.with_alpha((f32::from(color.a) * alpha.clamp(0.0, 1.0) + 0.5) as u8)
}

/// Draws `scene` over the whole canvas. What is not the panel or its shadow stays see-through.
/// The way in and out of the panel is not drawn: without OpenGL it is simply there.
pub fn draw(scene: &Scene, glyphs: &mut Glyphs, canvas: &mut Canvas) {
    canvas.reset_clip();
    canvas.clear(Color::rgba(0, 0, 0, 0));
    let shadow = |item: &&Item| matches!(item, Item::Plate(plate) if matches!(plate.finish, Finish::Shadow(..)));
    let under = scene.items.iter().take_while(shadow).count();
    items(scene, &scene.items[..under], glyphs, canvas);
    // What the page leaves outside the round corners is taken back.
    let corners = corners(scene).map(|(area, center)| (area, center, canvas.read_region(area)));
    items(scene, &scene.items[under..], glyphs, canvas);
    let radius = scene.round * scene.scale;
    for (area, center, before) in corners {
        let mut pixels = canvas.read_region(area);
        for ((pixel, before), i) in pixels.iter_mut().zip(before).zip(0_u32..) {
            let x = area.x + (i % area.w as u32) as f32 + 0.5;
            let y = area.y + (i / area.w as u32) as f32 + 0.5;
            let inside = (radius + 1.0 - (x - center.x).hypot(y - center.y)).clamp(0.0, 1.0);
            for (now, before) in pixel.iter_mut().zip(before) {
                let mixed = f32::from(before) * (1.0 - inside) + f32::from(*now) * inside;
                *now = (mixed + 0.5) as u8;
            }
        }
        canvas.write_region(area, &pixels);
    }
}

/// The squares that hold the corners of the panel, in whole pixels, and the center of each curve.
fn corners(scene: &Scene) -> [(Rect, Point); 4] {
    let panel = scaled(scene.panel, scene.scale);
    let r = scene.round * scene.scale;
    let side = r.ceil();
    [(0, 0), (1, 0), (0, 1), (1, 1)].map(|(right, below)| {
        let x = [panel.x.floor(), panel.right().ceil() - side][right];
        let y = [panel.y.floor(), panel.bottom().ceil() - side][below];
        let center = Point::new(
            [panel.x + r, panel.right() - r][right],
            [panel.y + r, panel.bottom() - r][below],
        );
        (Rect::new(x, y, side, side), center)
    })
}

fn items(scene: &Scene, items: &[Item], glyphs: &mut Glyphs, canvas: &mut Canvas) {
    for item in items {
        match item {
            Item::Plate(plate) if plate.alpha > 0.004 => lay(scene.scale, canvas, plate),
            Item::Visor(visor) if visor.alpha > 0.004 => {
                picture(scene.scale, scene.inks.night, canvas, visor);
            }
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

fn down(rect: Rect, top: Color, bottom: Color) -> Paint {
    Gradient::linear(
        Point::new(rect.x, rect.y),
        Point::new(rect.x, rect.bottom()),
        &[top, bottom],
    )
    .into()
}

fn lay(s: f32, canvas: &mut Canvas, plate: &Plate) {
    let rect = scaled(plate.rect, s);
    let radius = (plate.radius * s).min(rect.w.min(rect.h) * 0.5);
    let fade = |color| faded(color, plate.alpha);
    canvas.set_clip(scaled(plate.clip, s));
    match plate.finish {
        Finish::Fill(color) => canvas.fill_rounded_rect(rect, radius, fade(color)),
        Finish::Fade(top, bottom) => {
            canvas.fill_rounded_rect_paint(rect, radius, down(rect, fade(top), fade(bottom)));
        }
        Finish::Shadow(color, spread) => {
            let part = faded(color, plate.alpha * 1.6 / STEPS as f32);
            for i in 0..STEPS {
                let out = spread * s * (0.7 - 1.4 * i as f32 / STEPS as f32);
                canvas.fill_rounded_rect(rect.inset(-out), (radius + out).max(0.0), part);
            }
        }
        Finish::Edge(top, bottom) => {
            let paint = down(rect, fade(top), fade(bottom));
            canvas.stroke_rounded_rect_paint(rect, radius, s.max(1.0), paint);
        }
        Finish::Ring(color) => {
            let around = rect.inset(-4.0 * s);
            canvas.stroke_rounded_rect(around, radius + 4.0 * s, 2.0 * s, fade(color));
        }
    }
    canvas.reset_clip();
}

/// The headset, each pixel the average of those of the picture it covers.
fn picture(s: f32, night: f32, canvas: &mut Canvas, visor: &Visor) {
    let rect = scaled(visor.rect, s);
    let shown = rect
        .intersect(scaled(visor.clip, s))
        .intersect(canvas.bounds());
    let (x0, y0) = (shown.x.ceil() as u32, shown.y.ceil() as u32);
    let (x1, y1) = (shown.right().floor() as u32, shown.bottom().floor() as u32);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let (w, h) = Visor::SIZE;
    let area = Rect::new(x0 as f32, y0 as f32, (x1 - x0) as f32, (y1 - y0) as f32);
    let mut pixels = canvas.read_region(area);
    let span = |at: u32, start: f32, length: f32, most: u32| {
        let from = ((at as f32 - start) / length * most as f32).max(0.0) as u32;
        let to = ((at as f32 + 1.0 - start) / length * most as f32).ceil() as u32;
        (from.min(most - 1), to.clamp(from.min(most - 1) + 1, most))
    };
    for (pixel, at) in pixels.iter_mut().zip(0..) {
        let (x, y) = (x0 + at % (x1 - x0), y0 + at / (x1 - x0));
        let (left, right) = span(x, rect.x, rect.w, w);
        let (top, bottom) = span(y, rect.y, rect.h, h);
        let mut sum = [0.0_f32; 4];
        for row in top..bottom {
            for column in left..right {
                let i = ((row * w + column) * 4) as usize;
                for (c, sum) in sum.iter_mut().enumerate() {
                    let [day, dark] = Visor::PIXELS.map(|p| f32::from(p[i + c]));
                    *sum += day + (dark - day) * night;
                }
            }
        }
        let count = ((right - left) * (bottom - top)) as f32;
        let over = sum.map(|v| v / count * visor.alpha);
        let keep = 1.0 - over[3] / 255.0;
        for (under, over) in pixel.iter_mut().zip(over) {
            *under = (f32::from(*under) * keep + over + 0.5).min(255.0) as u8;
        }
    }
    canvas.write_region(area, &pixels);
}

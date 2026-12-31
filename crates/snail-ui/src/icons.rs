//! Own vector icons, drawn with canvas primitives (the fonts have no
//! symbols). Every icon fits a `size`-pixel square around its center, uses
//! the same stroke weight (`size / 10`, at least 2 px) and round caps, so a
//! set reads as one family at any scale. Shapes are pure geometry: they look
//! the same in every appearance, only the color changes.
//!
//! Menu «Rocío» drops (plan `BUBBLE_MENU_ROCIO_PLAN.md`, §3.1): PC core,
//! image, desktop, audio, pulse and settings. Controller watch (§5): monitor,
//! battery and bolt. Plus recenter, power, controller and the appearance drop.

use crate::canvas::Canvas;
use crate::color::Color;
use crate::geom::{Point, Rect};
use crate::math;
use crate::theme::Theme;

/// Icons drawn with canvas primitives.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Icon {
    /// Lag, the SnailXR snail: VR visor, eyes on stalks, spiral shell and
    /// foot. Used on the keyboard's Super key.
    Snail,
    Backspace,
    Close,
    ArrowLeft,
    Check,
    /// «Núcleo PC» drop: tower with drive slots and power light.
    Pc,
    /// «Imagen» drop: picture frame with sun and hills.
    Image,
    /// «Escritorio» drop: monitor on a stand with two windows.
    Desktop,
    /// «Audio» drop: speaker with two waves.
    Audio,
    /// «Pulso» drop: heartbeat line.
    Pulse,
    /// «Ajustes» drop: eight-tooth gear.
    Settings,
    /// Watch «Monitor» button: bare screen on a short stand.
    Monitor,
    /// Charging bolt.
    Bolt,
    /// Recenter: ring with center dot and four ticks.
    Recenter,
    /// Power: open ring with a bar.
    Power,
    /// Controller (controller batteries, watch hand): gamepad with a
    /// d-pad and two buttons.
    Controller,
    /// Appearance setting: a liquid drop.
    Drop,
    /// Virtual keyboard bubble: rounded keyboard body with key rows and spacebar.
    Keyboard,
    /// «Streamers» bubble (RFC-0010): a dot with two waves on each side.
    Broadcast,
    /// Save-clip button: a filled dot inside a ring (record).
    Clip,
    /// Padlock closed.
    Lock,
    /// Padlock opened.
    Unlock,
    /// Curved screen arc icon.
    Curve,
    /// Opacity checkerboard / drop transparency slider icon.
    Opacity,
    /// World-anchored pin/globe icon.
    PinWorld,
    /// Head-anchored headset icon.
    PinHead,
    /// Hand-anchored wrist/controller icon.
    PinHand,
    /// Media play triangle.
    Play,
    /// Media pause bars.
    Pause,
    /// Media next track.
    SkipNext,
    /// Media previous track.
    SkipPrev,
    /// Muted speaker with slash.
    VolumeMute,
    /// Language setting: a globe with its equator, two parallels and meridians.
    Globe,
    /// Notification bell.
    Bell,
    /// Chat bubble for VRChat OSC.
    Chat,
    /// Plus sign (`+`).
    Plus,
    /// Minus sign (`-`).
    Minus,
    /// Circular rotation arrow around a pivot.
    Rotate,
    /// Sun with eight rays (brightness slider).
    Sun,
    /// Three horizontal slider bars (display valve).
    Sliders,
    /// «Tracking» bubble: a standing figure with arms out.
    Body,
    /// The real room (passthrough): an open eye.
    Eye,
    /// Microphone active (outline capsule + cradle).
    Mic,
    /// Microphone muted (capsule + cradle + diagonal slash).
    MicOff,
    /// Crescent moon (sleep mode).
    Moon,
    /// Musical beamed notes (media artwork & now playing).
    Music,
    /// Downward disclosure chevron.
    ChevronDown,
    /// Leftward navigation chevron.
    ChevronLeft,
    /// Someone standing (solid, to be shown large).
    FigureStanding,
    /// Someone sitting up on a bed, legs out.
    FigureOnBed,
    /// The standing figure with its trunk, legs or arms lit.
    Torso,
    Leg,
    Arm,
}

impl Icon {
    pub const ALL: [Self; 52] = [
        Self::Globe,
        Self::Backspace,
        Self::Close,
        Self::ArrowLeft,
        Self::Check,
        Self::Pc,
        Self::Image,
        Self::Desktop,
        Self::Audio,
        Self::Pulse,
        Self::Settings,
        Self::Monitor,
        Self::Bolt,
        Self::Recenter,
        Self::Power,
        Self::Controller,
        Self::Drop,
        Self::Keyboard,
        Self::Broadcast,
        Self::Clip,
        Self::Lock,
        Self::Unlock,
        Self::Curve,
        Self::Opacity,
        Self::PinWorld,
        Self::PinHead,
        Self::PinHand,
        Self::Play,
        Self::Pause,
        Self::SkipNext,
        Self::SkipPrev,
        Self::VolumeMute,
        Self::Bell,
        Self::Chat,
        Self::Plus,
        Self::Minus,
        Self::Rotate,
        Self::Sun,
        Self::Sliders,
        Self::Body,
        Self::Eye,
        Self::Mic,
        Self::MicOff,
        Self::Moon,
        Self::Music,
        Self::ChevronDown,
        Self::ChevronLeft,
        Self::FigureStanding,
        Self::FigureOnBed,
        Self::Torso,
        Self::Leg,
        Self::Arm,
    ];
}

/// Stroke weight shared by every icon of `size` pixels.
pub fn icon_stroke(size: f32) -> f32 {
    (size * 0.1).max(2.0)
}

/// Draws `icon` centered at `center` within a `size`-pixel square.
pub fn draw_icon(canvas: &mut Canvas, icon: Icon, center: Point, size: f32, color: Color) {
    if size <= 0.0 || !size.is_finite() {
        return;
    }
    let s = size * 0.5;
    let stroke = icon_stroke(size);
    let p = |x: f32, y: f32| Point::new(center.x + x * s, center.y + y * s);
    // Rectangle from unit-space corners.
    let r = |x0: f32, y0: f32, x1: f32, y1: f32| {
        Rect::new(
            center.x + x0 * s,
            center.y + y0 * s,
            (x1 - x0) * s,
            (y1 - y0) * s,
        )
    };
    let polyline = |canvas: &mut Canvas, points: &[(f32, f32)]| {
        for pair in points.windows(2) {
            canvas.line(
                p(pair[0].0, pair[0].1),
                p(pair[1].0, pair[1].1),
                stroke,
                color,
            );
        }
    };
    match icon {
        Icon::Backspace => {
            // Key outline pointing left with an × inside.
            let outline = [
                p(-1.0, 0.0),
                p(-0.45, -0.7),
                p(1.0, -0.7),
                p(1.0, 0.7),
                p(-0.45, 0.7),
            ];
            for i in 0..outline.len() {
                canvas.line(outline[i], outline[(i + 1) % outline.len()], stroke, color);
            }
            canvas.line(p(0.05, -0.3), p(0.65, 0.3), stroke, color);
            canvas.line(p(0.05, 0.3), p(0.65, -0.3), stroke, color);
        }
        Icon::Close => {
            canvas.line(p(-0.7, -0.7), p(0.7, 0.7), stroke, color);
            canvas.line(p(-0.7, 0.7), p(0.7, -0.7), stroke, color);
        }
        Icon::ArrowLeft => {
            canvas.line(p(-0.8, 0.0), p(0.8, 0.0), stroke, color);
            canvas.line(p(-0.8, 0.0), p(-0.2, -0.6), stroke, color);
            canvas.line(p(-0.8, 0.0), p(-0.2, 0.6), stroke, color);
        }
        Icon::Check => {
            canvas.line(p(-0.75, 0.05), p(-0.2, 0.6), stroke, color);
            canvas.line(p(-0.2, 0.6), p(0.8, -0.55), stroke, color);
        }
        Icon::Pc => {
            canvas.stroke_rounded_rect(r(-0.58, -0.92, 0.58, 0.92), 0.2 * s, stroke, color);
            polyline(canvas, &[(-0.22, -0.48), (0.22, -0.48)]);
            polyline(canvas, &[(-0.22, -0.18), (0.22, -0.18)]);
            canvas.fill_circle(p(0.0, 0.46), stroke * 0.9, color);
        }
        Icon::Image => {
            canvas.stroke_rounded_rect(r(-0.92, -0.74, 0.92, 0.74), 0.2 * s, stroke, color);
            canvas.fill_circle(p(0.38, -0.24), 0.15 * s, color);
            polyline(
                canvas,
                &[
                    (-0.6, 0.42),
                    (-0.18, -0.06),
                    (0.14, 0.28),
                    (0.34, 0.1),
                    (0.6, 0.42),
                ],
            );
        }
        Icon::Desktop => {
            canvas.stroke_rounded_rect(r(-0.95, -0.82, 0.95, 0.46), 0.16 * s, stroke, color);
            canvas.fill_rounded_rect(r(-0.62, -0.5, -0.08, 0.14), 0.08 * s, color);
            canvas.fill_rounded_rect(r(0.06, -0.5, 0.62, -0.12), 0.08 * s, color);
            polyline(canvas, &[(0.0, 0.46), (0.0, 0.8)]);
            polyline(canvas, &[(-0.42, 0.84), (0.42, 0.84)]);
        }
        Icon::Audio => {
            let cone = [
                (-0.9, -0.28),
                (-0.5, -0.28),
                (-0.06, -0.72),
                (-0.06, 0.72),
                (-0.5, 0.28),
                (-0.9, 0.28),
            ];
            canvas.fill_polygon(&cone.map(|(x, y)| p(x, y)), color);
            let wave = p(0.0, 0.0);
            canvas.stroke_arc(wave, 0.42 * s, stroke, 0.16, 0.18, color);
            canvas.stroke_arc(wave, 0.78 * s, stroke, 0.14, 0.22, color);
        }
        Icon::Pulse => polyline(
            canvas,
            &[
                (-0.95, 0.06),
                (-0.48, 0.06),
                (-0.26, -0.56),
                (0.04, 0.66),
                (0.28, -0.22),
                (0.44, 0.06),
                (0.95, 0.06),
            ],
        ),
        Icon::Settings => {
            canvas.stroke_arc(center, 0.44 * s, stroke * 1.25, 0.0, 1.0, color);
            for tooth in 0..8 {
                let (sin, cos) = math::sin_cos_turns(tooth as f32 / 8.0);
                canvas.line(
                    p(0.6 * sin, -0.6 * cos),
                    p(0.84 * sin, -0.84 * cos),
                    stroke * 1.7,
                    color,
                );
            }
        }
        Icon::Monitor => {
            canvas.stroke_rounded_rect(r(-0.92, -0.72, 0.92, 0.5), 0.16 * s, stroke, color);
            polyline(canvas, &[(0.0, 0.5), (0.0, 0.78)]);
            polyline(canvas, &[(-0.36, 0.82), (0.36, 0.82)]);
        }
        Icon::Bolt => {
            let bolt = [
                (0.18, -0.95),
                (-0.56, 0.12),
                (-0.06, 0.12),
                (-0.2, 0.95),
                (0.56, -0.16),
                (0.06, -0.16),
            ];
            canvas.fill_polygon(&bolt.map(|(x, y)| p(x, y)), color);
        }
        Icon::Recenter => {
            canvas.stroke_arc(center, 0.5 * s, stroke, 0.0, 1.0, color);
            canvas.fill_circle(center, 0.14 * s, color);
            polyline(canvas, &[(0.0, -0.66), (0.0, -0.94)]);
            polyline(canvas, &[(0.0, 0.66), (0.0, 0.94)]);
            polyline(canvas, &[(-0.66, 0.0), (-0.94, 0.0)]);
            polyline(canvas, &[(0.66, 0.0), (0.94, 0.0)]);
        }
        Icon::Power => {
            canvas.stroke_arc(p(0.0, 0.08), 0.7 * s, stroke, 0.09, 0.82, color);
            polyline(canvas, &[(0.0, -0.94), (0.0, -0.12)]);
        }
        Icon::Controller => {
            canvas.stroke_rounded_rect(r(-0.95, -0.5, 0.95, 0.52), 0.42 * s, stroke, color);
            polyline(canvas, &[(-0.62, 0.0), (-0.22, 0.0)]);
            polyline(canvas, &[(-0.42, -0.2), (-0.42, 0.2)]);
            canvas.fill_circle(p(0.34, -0.1), stroke * 0.85, color);
            canvas.fill_circle(p(0.58, 0.14), stroke * 0.85, color);
        }
        Icon::Drop => canvas.fill_polygon(&drop_outline(center, s), color),
        Icon::Snail => {
            // Lag, the SnailXR snail: a VR visor for a face, eyes on
            // stalks, a big spiral shell and a long foot.
            // Shell: a crescent behind the visor, rolled into a spiral.
            canvas.stroke_arc(p(0.36, -0.14), 0.58 * s, stroke * 1.3, 0.95, 0.53, color);
            canvas.stroke_arc(p(0.54, -0.14), 0.2 * s, stroke, 0.85, 0.7, color);
            canvas.stroke_rounded_rect(r(-0.94, -0.28, 0.36, 0.46), 0.28 * s, stroke, color);
            for x in [-0.5_f32, -0.08] {
                canvas.fill_rounded_rect(r(x - 0.09, -0.04, x + 0.09, 0.2), 0.09 * s, color);
                canvas.line(p(x, -0.3), p(x, -0.52), stroke, color);
                canvas.fill_circle(p(x, -0.64), 0.17 * s, color);
            }
            // Foot under the visor, thinning toward the tail.
            canvas.fill_polygon(
                &[
                    p(-0.82, 0.6),
                    p(0.3, 0.6),
                    p(0.94, 0.72),
                    p(0.94, 0.84),
                    p(-0.82, 0.84),
                ],
                color,
            );
            canvas.fill_circle(p(-0.82, 0.72), 0.12 * s, color);
        }
        Icon::Keyboard => {
            canvas.stroke_rounded_rect(r(-0.92, -0.62, 0.92, 0.62), 0.18 * s, stroke, color);
            let key_r = 0.05 * s;
            for row_y in [-0.28_f32, 0.0] {
                for col_x in [-0.52_f32, -0.175, 0.175, 0.52] {
                    canvas.fill_rounded_rect(
                        r(col_x - 0.10, row_y - 0.08, col_x + 0.10, row_y + 0.08),
                        key_r,
                        color,
                    );
                }
            }
            // Spacebar row.
            canvas.fill_rounded_rect(r(-0.48, 0.20, 0.48, 0.36), key_r, color);
        }
        Icon::Broadcast => {
            canvas.fill_circle(p(0.0, 0.0), 0.2 * s, color);
            for (radius, sweep) in [(0.5_f32, 0.2_f32), (0.86, 0.22)] {
                // Right waves around 3 o'clock, left around 9 o'clock.
                canvas.stroke_arc(
                    p(0.0, 0.0),
                    radius * s,
                    stroke,
                    0.25 - sweep * 0.5,
                    sweep,
                    color,
                );
                canvas.stroke_arc(
                    p(0.0, 0.0),
                    radius * s,
                    stroke,
                    0.75 - sweep * 0.5,
                    sweep,
                    color,
                );
            }
        }
        Icon::Body => {
            canvas.fill_circle(p(0.0, -0.72), 0.2 * s, color);
            canvas.line(p(0.0, -0.44), p(0.0, 0.22), stroke, color);
            canvas.line(p(-0.62, -0.30), p(0.62, -0.30), stroke, color);
            canvas.line(p(0.0, 0.22), p(-0.36, 0.88), stroke, color);
            canvas.line(p(0.0, 0.22), p(0.36, 0.88), stroke, color);
        }
        Icon::Clip => {
            canvas.stroke_arc(p(0.0, 0.0), 0.82 * s, stroke, 0.0, 1.0, color);
            canvas.fill_circle(p(0.0, 0.0), 0.46 * s, color);
        }
        Icon::Lock => {
            canvas.stroke_rounded_rect(r(-0.66, -0.1, 0.66, 0.88), 0.18 * s, stroke, color);
            canvas.stroke_arc(p(0.0, -0.35), 0.40 * s, stroke, 0.75, 0.50, color);
            canvas.line(p(-0.40, -0.35), p(-0.40, -0.10), stroke, color);
            canvas.line(p(0.40, -0.35), p(0.40, -0.10), stroke, color);
            canvas.fill_circle(p(0.0, 0.36), 0.14 * s, color);
        }
        Icon::Unlock => {
            canvas.stroke_rounded_rect(r(-0.66, -0.1, 0.66, 0.88), 0.18 * s, stroke, color);
            canvas.stroke_arc(p(0.18, -0.38), 0.40 * s, stroke, 0.75, 0.42, color);
            canvas.line(p(-0.22, -0.38), p(-0.22, -0.10), stroke, color);
            canvas.fill_circle(p(0.0, 0.36), 0.14 * s, color);
        }
        Icon::Curve => {
            // Concave curved horizon frame.
            canvas.stroke_arc(p(0.0, 0.72), 1.18 * s, stroke, 0.895, 0.21, color);
            canvas.stroke_arc(p(0.0, 1.32), 1.18 * s, stroke, 0.895, 0.21, color);
            canvas.line(p(-0.74, -0.22), p(-0.74, 0.38), stroke, color);
            canvas.line(p(0.74, -0.22), p(0.74, 0.38), stroke, color);
        }
        Icon::Eye => {
            // Two lids (arcs of two circles meeting at the corners) and a pupil.
            canvas.stroke_arc(p(0.0, 0.66), 1.125 * s, stroke, 0.85, 0.3, color);
            canvas.stroke_arc(p(0.0, -0.66), 1.125 * s, stroke, 0.35, 0.3, color);
            canvas.fill_circle(p(0.0, 0.0), 0.24 * s, color);
        }
        Icon::Opacity => {
            // Half-filled circle ring.
            canvas.stroke_arc(center, 0.78 * s, stroke, 0.0, 1.0, color);
            canvas.fill_circle(p(-0.24, 0.0), 0.36 * s, color);
            canvas.fill_circle(p(0.26, -0.24), 0.14 * s, color);
            canvas.fill_circle(p(0.26, 0.24), 0.14 * s, color);
        }
        Icon::PinWorld => {
            canvas.stroke_arc(center, 0.78 * s, stroke, 0.0, 1.0, color);
            canvas.line(p(-0.78, 0.0), p(0.78, 0.0), stroke, color);
            canvas.line(p(0.0, -0.78), p(0.0, 0.78), stroke, color);
            canvas.stroke_arc(p(-0.42, 0.0), 0.68 * s, stroke, 0.12, 0.26, color);
            canvas.stroke_arc(p(0.42, 0.0), 0.68 * s, stroke, 0.62, 0.26, color);
        }
        Icon::PinHead => {
            canvas.stroke_arc(p(0.0, 0.06), 0.62 * s, stroke, 0.68, 0.64, color);
            canvas.stroke_rounded_rect(r(-0.78, -0.32, 0.78, 0.28), 0.16 * s, stroke, color);
        }
        Icon::PinHand => {
            canvas.stroke_rounded_rect(r(-0.62, -0.22, 0.62, 0.82), 0.22 * s, stroke, color);
            for fx in [-0.42_f32, -0.14, 0.14, 0.42] {
                canvas.line(p(fx, -0.22), p(fx, -0.78), stroke, color);
            }
        }
        Icon::Play => {
            let tri = [p(-0.54, -0.76), p(0.76, 0.0), p(-0.54, 0.76)];
            canvas.fill_polygon(&tri, color);
        }
        Icon::Pause => {
            canvas.fill_rounded_rect(r(-0.62, -0.72, -0.16, 0.72), 0.12 * s, color);
            canvas.fill_rounded_rect(r(0.16, -0.72, 0.62, 0.72), 0.12 * s, color);
        }
        Icon::SkipNext => {
            let tri = [p(-0.68, -0.66), p(0.32, 0.0), p(-0.68, 0.66)];
            canvas.fill_polygon(&tri, color);
            canvas.fill_rounded_rect(r(0.44, -0.66, 0.72, 0.66), 0.08 * s, color);
        }
        Icon::SkipPrev => {
            let tri = [p(0.68, -0.66), p(-0.32, 0.0), p(0.68, 0.66)];
            canvas.fill_polygon(&tri, color);
            canvas.fill_rounded_rect(r(-0.72, -0.66, -0.44, 0.66), 0.08 * s, color);
        }
        Icon::VolumeMute => {
            let cone = [
                (-0.9, -0.28),
                (-0.5, -0.28),
                (-0.06, -0.72),
                (-0.06, 0.72),
                (-0.5, 0.28),
                (-0.9, 0.28),
            ];
            canvas.fill_polygon(&cone.map(|(x, y)| p(x, y)), color);
            canvas.line(p(0.22, -0.34), p(0.84, 0.34), stroke, color);
            canvas.line(p(0.22, 0.34), p(0.84, -0.34), stroke, color);
        }
        Icon::Bell => {
            canvas.stroke_arc(p(0.0, -0.1), 0.56 * s, stroke, 0.75, 0.50, color);
            canvas.line(p(-0.56, -0.1), p(-0.74, 0.52), stroke, color);
            canvas.line(p(0.56, -0.1), p(0.74, 0.52), stroke, color);
            canvas.line(p(-0.74, 0.52), p(0.74, 0.52), stroke, color);
            canvas.fill_circle(p(0.0, 0.78), 0.16 * s, color);
        }
        Icon::Chat => {
            canvas.stroke_rounded_rect(r(-0.84, -0.68, 0.84, 0.44), 0.24 * s, stroke, color);
            polyline(canvas, &[(-0.4, 0.44), (-0.52, 0.84), (0.04, 0.44)]);
            for dx in [-0.36_f32, 0.0, 0.36] {
                canvas.fill_circle(p(dx, -0.12), 0.10 * s, color);
            }
        }
        Icon::Plus => {
            canvas.line(p(-0.68, 0.0), p(0.68, 0.0), stroke * 1.15, color);
            canvas.line(p(0.0, -0.68), p(0.0, 0.68), stroke * 1.15, color);
        }
        Icon::Minus => {
            canvas.line(p(-0.68, 0.0), p(0.68, 0.0), stroke * 1.15, color);
        }
        Icon::Globe => {
            let around = |x: f32, y: f32, turns: f32| {
                let (sin, cos) = math::sin_cos_turns(turns);
                (x * cos, y * sin)
            };
            canvas.stroke_arc(center, 0.9 * s, stroke, 0.0, 1.0, color);
            // The meridian that shows the sphere, and the straight one.
            for step in 0..24 {
                let (from, to) = (step as f32 / 24.0, (step + 1) as f32 / 24.0);
                polyline(canvas, &[around(0.42, 0.9, from), around(0.42, 0.9, to)]);
            }
            polyline(canvas, &[(-0.9, 0.0), (0.9, 0.0)]);
            polyline(canvas, &[(-0.78, -0.45), (0.78, -0.45)]);
            polyline(canvas, &[(-0.78, 0.45), (0.78, 0.45)]);
        }
        Icon::Rotate => {
            canvas.stroke_arc(center, 0.70 * s, stroke, 0.22, 0.78, color);
            let tip = [p(0.22, -0.70), p(-0.10, -0.94), p(-0.10, -0.46)];
            canvas.fill_polygon(&tip, color);
            canvas.fill_circle(center, 0.14 * s, color);
        }
        Icon::Sun => {
            canvas.stroke_arc(center, 0.36 * s, stroke, 0.0, 1.0, color);
            for ray in 0..8 {
                let (sin, cos) = math::sin_cos_turns(ray as f32 / 8.0);
                canvas.line(
                    p(0.60 * sin, -0.60 * cos),
                    p(0.86 * sin, -0.86 * cos),
                    stroke,
                    color,
                );
            }
        }
        Icon::Sliders => {
            for (y, knob_x) in [(-0.52_f32, -0.32_f32), (0.0, 0.36), (0.52, -0.10)] {
                canvas.line(p(-0.82, y), p(0.82, y), stroke, color);
                canvas.fill_circle(p(knob_x, y), stroke * 0.95, color);
            }
        }
        Icon::Mic => {
            canvas.stroke_rounded_rect(r(-0.30, -0.86, 0.30, 0.16), 0.30 * s, stroke, color);
            canvas.stroke_arc(p(0.0, -0.14), 0.56 * s, stroke, 0.25, 0.50, color);
            canvas.line(p(0.0, 0.42), p(0.0, 0.80), stroke, color);
            canvas.line(p(-0.34, 0.80), p(0.34, 0.80), stroke, color);
        }
        Icon::MicOff => {
            canvas.stroke_rounded_rect(r(-0.30, -0.86, 0.30, 0.16), 0.30 * s, stroke, color);
            canvas.stroke_arc(p(0.0, -0.14), 0.56 * s, stroke, 0.25, 0.50, color);
            canvas.line(p(0.0, 0.42), p(0.0, 0.80), stroke, color);
            canvas.line(p(-0.34, 0.80), p(0.34, 0.80), stroke, color);
            canvas.line(p(-0.74, -0.74), p(0.74, 0.74), stroke * 1.15, color);
        }
        Icon::Moon => {
            // Smooth Apple crescent moon via exact outer/inner circle intersection arcs.
            let r1 = 0.80_f32;
            let cx2 = 0.36_f32;
            let cy2 = -0.34_f32;
            let r2 = 0.66_f32;
            let t0 = 0.275_f32;
            let t1 = 0.965_f32;
            let mut pts = Vec::with_capacity(32);
            for i in 0..=18 {
                let t = t0 + (t1 - t0) * (i as f32 / 18.0);
                let (sin, cos) = math::sin_cos_turns(t);
                pts.push(p(r1 * sin, -r1 * cos));
            }
            let (s_end, c_end) = math::sin_cos_turns(t1);
            let (s_start, c_start) = math::sin_cos_turns(t0);
            let inner_a = math::atan2(-(r1 * c_end + cy2), r1 * s_end - cx2);
            let inner_b = math::atan2(-(r1 * c_start + cy2), r1 * s_start - cx2);
            let tau = core::f32::consts::TAU;
            let mut b = inner_b;
            while b > inner_a {
                b -= tau;
            }
            if (inner_a - b) > core::f32::consts::PI {
                b += tau;
            }
            for i in 1..13 {
                let ang = inner_a + (b - inner_a) * (i as f32 / 13.0);
                let (sin, cos) = math::sin_cos_turns(ang / tau + 0.25);
                pts.push(p(cx2 + r2 * sin, cy2 - r2 * cos));
            }
            canvas.fill_polygon(&pts, color);
        }
        Icon::Music => {
            canvas.fill_circle(p(-0.42, 0.54), 0.25 * s, color);
            canvas.fill_circle(p(0.42, 0.38), 0.25 * s, color);
            canvas.line(p(-0.22, 0.50), p(-0.22, -0.56), stroke, color);
            canvas.line(p(0.62, 0.34), p(0.62, -0.72), stroke, color);
            canvas.line(p(-0.24, -0.56), p(0.64, -0.72), stroke * 1.35, color);
        }
        Icon::ChevronDown => {
            polyline(canvas, &[(-0.56, -0.22), (0.0, 0.34), (0.56, -0.22)]);
        }
        Icon::ChevronLeft => {
            polyline(canvas, &[(0.26, -0.56), (-0.30, 0.0), (0.26, 0.56)]);
        }
        Icon::FigureStanding => {
            canvas.fill_circle(p(0.0, -0.80), 0.19 * s, color);
            canvas.fill_rounded_rect(r(-0.25, -0.54, 0.25, 0.20), 0.15 * s, color);
            for side in [-1.0, 1.0] {
                canvas.line(p(side * 0.36, -0.40), p(side * 0.42, 0.14), 0.15 * s, color);
                canvas.line(p(side * 0.135, 0.08), p(side * 0.15, 0.88), 0.21 * s, color);
            }
        }
        Icon::FigureOnBed => {
            canvas.fill_circle(p(-0.34, -0.66), 0.19 * s, color);
            canvas.line(p(-0.40, -0.28), p(-0.44, 0.14), 0.30 * s, color);
            canvas.line(p(-0.42, 0.18), p(0.52, 0.20), 0.21 * s, color);
            canvas.line(p(0.56, 0.18), p(0.60, 0.04), 0.16 * s, color);
            canvas.line(p(-0.24, -0.26), p(0.06, -0.02), 0.13 * s, color);
            canvas.fill_rounded_rect(r(-0.94, 0.38, 0.94, 0.62), 0.09 * s, color);
            canvas.line(p(-0.90, -0.16), p(-0.90, 0.88), 0.10 * s, color);
            canvas.line(p(0.90, 0.52), p(0.90, 0.88), 0.10 * s, color);
        }
        // The standing figure with one part lit. The parts do not touch, so
        // the dim ones are even.
        Icon::Torso | Icon::Leg | Icon::Arm => {
            let ink = |part: Icon| {
                if part == icon {
                    color
                } else {
                    color.with_alpha((u16::from(color.a) * 7 / 25) as u8)
                }
            };
            canvas.fill_circle(p(0.0, -0.80), 0.18 * s, ink(Icon::Snail));
            let trunk = r(-0.27, -0.55, 0.27, 0.17);
            canvas.fill_rounded_rect(trunk, 0.13 * s, ink(Icon::Torso));
            for side in [-1.0, 1.0] {
                let (from, to) = (p(side * 0.43, -0.43), p(side * 0.50, 0.14));
                canvas.line(from, to, 0.19 * s, ink(Icon::Arm));
                let (from, to) = (p(side * 0.15, 0.36), p(side * 0.165, 0.85));
                canvas.line(from, to, 0.25 * s, ink(Icon::Leg));
            }
        }
    }
}

/// Teardrop pointing up: a circle and its two tangents to the tip.
fn drop_outline(center: Point, s: f32) -> [Point; 34] {
    const STEPS: usize = 32;
    let (cx, cy, radius, tip) = (center.x, center.y + 0.24 * s, 0.62 * s, center.y - 0.95 * s);
    let distance = cy - tip;
    let cos = radius / distance;
    let sin = (1.0 - cos * cos).sqrt();
    // Tangent points sit at ±φ from 12 o'clock; the arc goes clockwise
    // around the bottom from +φ to −φ.
    let phi = math::atan2(sin, cos) / core::f32::consts::TAU;
    let mut points = [Point::default(); STEPS + 2];
    points[0] = Point::new(cx, tip);
    for step in 0..=STEPS {
        let turns = phi + (1.0 - 2.0 * phi) * step as f32 / STEPS as f32;
        let (sin, cos) = math::sin_cos_turns(turns);
        points[step + 1] = Point::new(cx + radius * sin, cy - radius * cos);
    }
    points
}

/// Battery level color: theme accent above 30 %, warning from 15 % to
/// 30 %, danger below 15 % (plan §5.1).
pub fn battery_color(theme: &Theme, level: f32) -> Color {
    if level > 0.30 {
        theme.accent
    } else if level >= 0.15 {
        theme.warning
    } else {
        theme.danger
    }
}

/// Horizontal battery: outline and terminal in `color`, the charge (`level`
/// in `0..=1`) in `fill`, and a bolt cut-out when `charging`.
pub fn draw_battery(
    canvas: &mut Canvas,
    center: Point,
    size: f32,
    level: f32,
    charging: bool,
    color: Color,
    fill: Color,
) {
    if size <= 0.0 || !size.is_finite() {
        return;
    }
    let s = size * 0.5;
    let stroke = icon_stroke(size);
    let body = Rect::new(center.x - 0.92 * s, center.y - 0.5 * s, 1.72 * s, s);
    canvas.stroke_rounded_rect(body, 0.2 * s, stroke, color);
    canvas.fill_rounded_rect(
        Rect::new(
            body.right() + stroke * 0.4,
            center.y - 0.2 * s,
            0.14 * s,
            0.4 * s,
        ),
        0.07 * s,
        color,
    );
    let inner = body.inset(stroke * 1.6);
    let level = level.clamp(0.0, 1.0);
    if level > 0.0 {
        let charge = Rect::new(inner.x, inner.y, inner.w * level, inner.h);
        canvas.fill_rounded_rect(charge, 0.08 * s, fill);
    }
    if charging {
        draw_icon(
            canvas,
            Icon::Bolt,
            Point::new(body.center().x, center.y),
            s * 0.9,
            color,
        );
    }
}

/// Level ring for the watch battery bubble: a full `track` ring, the level
/// arc clockwise from 12 o'clock in `fill`, and a bolt in the middle when
/// charging.
#[allow(clippy::too_many_arguments)]
pub fn draw_battery_ring(
    canvas: &mut Canvas,
    center: Point,
    radius: f32,
    thickness: f32,
    level: f32,
    charging: bool,
    track: Color,
    fill: Color,
) {
    if radius <= 0.0 || thickness <= 0.0 || !radius.is_finite() || !thickness.is_finite() {
        return;
    }
    canvas.stroke_arc(center, radius, thickness, 0.0, 1.0, track);
    let level = level.clamp(0.0, 1.0);
    if level > 0.0 {
        canvas.stroke_arc(center, radius, thickness, 0.0, level, fill);
    }
    if charging {
        draw_icon(canvas, Icon::Bolt, center, radius * 0.9, fill);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::fnv1a64;

    fn ink_bounds(canvas: &Canvas) -> Option<(u32, u32, u32, u32)> {
        let mut bounds: Option<(u32, u32, u32, u32)> = None;
        for y in 0..canvas.height() {
            for x in 0..canvas.width() {
                if canvas.pixel(x, y)[3] > 0 {
                    let b = bounds.get_or_insert((x, y, x, y));
                    *b = (b.0.min(x), b.1.min(y), b.2.max(x), b.3.max(y));
                }
            }
        }
        bounds
    }

    #[test]
    fn every_icon_stays_in_its_square_and_has_enough_ink() {
        for icon in Icon::ALL {
            let mut canvas = Canvas::new(128, 128);
            draw_icon(
                &mut canvas,
                icon,
                Point::new(64.0, 64.0),
                64.0,
                Color::WHITE,
            );
            let (x0, y0, x1, y1) = ink_bounds(&canvas).expect("icon draws something");
            // Square 32..96 plus half a stroke and one antialiasing pixel.
            let (low, high) = (32 - 4, 96 + 4);
            assert!(
                x0 >= low && y0 >= low && x1 < high && y1 < high,
                "{icon:?} spills: {x0},{y0}..{x1},{y1}"
            );
            let ink: u32 = canvas.pixels().iter().map(|p| u32::from(p[3])).sum::<u32>() / 255;
            assert!(ink > 150, "{icon:?} too faint: {ink} px");
        }
    }

    #[test]
    fn icons_are_all_different() {
        let hashes: Vec<u64> = Icon::ALL
            .iter()
            .map(|&icon| {
                let mut canvas = Canvas::new(64, 64);
                draw_icon(
                    &mut canvas,
                    icon,
                    Point::new(32.0, 32.0),
                    48.0,
                    Color::WHITE,
                );
                fnv1a64(canvas.as_bytes())
            })
            .collect();
        for (i, a) in hashes.iter().enumerate() {
            for (j, b) in hashes.iter().enumerate().skip(i + 1) {
                assert_ne!(a, b, "{:?} == {:?}", Icon::ALL[i], Icon::ALL[j]);
            }
        }
    }

    #[test]
    fn drop_points_up_and_is_symmetric() {
        let mut canvas = Canvas::new(100, 100);
        draw_icon(
            &mut canvas,
            Icon::Drop,
            Point::new(50.0, 50.0),
            80.0,
            Color::WHITE,
        );
        let (x0, y0, x1, y1) = ink_bounds(&canvas).unwrap();
        assert_eq!(x0 + x1, 99, "symmetric about x = 50");
        assert!(y0 <= 13 && y1 >= 83, "{y0}..{y1}");
        // Narrow tip, wide bottom.
        let width = |y: u32| (0..100).filter(|&x| canvas.pixel(x, y)[3] > 128).count();
        assert!(width(20) < width(65) / 3, "{} vs {}", width(20), width(65));
    }

    #[test]
    fn battery_level_and_colors() {
        let theme = Theme::default();
        assert_eq!(battery_color(&theme, 0.82), theme.accent);
        assert_eq!(battery_color(&theme, 0.30), theme.warning);
        assert_eq!(battery_color(&theme, 0.15), theme.warning);
        assert_eq!(battery_color(&theme, 0.1), theme.danger);

        let draw = |level: f32| {
            let mut canvas = Canvas::new(120, 80);
            draw_battery(
                &mut canvas,
                Point::new(60.0, 40.0),
                100.0,
                level,
                false,
                Color::WHITE,
                Color::rgb(0, 255, 0),
            );
            canvas
        };
        let green = |canvas: &Canvas| {
            canvas
                .pixels()
                .iter()
                .filter(|p| p[1] > 200 && p[0] < 50)
                .count()
        };
        let (empty, half, full) = (draw(0.0), draw(0.5), draw(1.0));
        assert_eq!(green(&empty), 0);
        assert!(green(&half) > 0 && green(&full) > green(&half) * 3 / 2);

        let mut ring = Canvas::new(100, 100);
        draw_battery_ring(
            &mut ring,
            Point::new(50.0, 50.0),
            40.0,
            6.0,
            0.25,
            true,
            Color::rgb(60, 60, 60),
            Color::rgb(0, 255, 0),
        );
        // 45° clockwise from 12 o'clock on the ring: (50 + 28.3, 50 − 28.3).
        assert!(ring.pixel(78, 21)[1] > 200, "first quarter filled");
        assert!(ring.pixel(78, 78)[1] < 100, "second quarter is track");
        assert!(ring.pixel(12, 50)[1] < 100, "left side is track");
        assert!(ring.pixel(50, 50)[3] > 0, "bolt in the middle");
    }
}

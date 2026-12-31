//! The art of zen mode, painted on the CPU once per scene and appearance and
//! then left to the compositor: the sky cube, the capsule (its floor and its
//! window frame), the ribbons of light over the sea, the shooting star and
//! the bubble. It ports the approved WebGL preview (`SnailXR_disenos/zen`,
//! scenes «Cielo pintado» and «Mar pintado») in the colours of the menu skin.
//!
//! Everything is computed in linear light and stored sRGB-encoded with
//! premultiplied alpha, like every overlay image. Angles go round the user
//! the way the preview's `azi` does: 0 straight ahead (-Z), growing to the
//! right (+X). Anything drawn with that angle repeats seamlessly behind the
//! user, so a layer can turn without showing a seam.

use std::f32::consts::{PI, TAU};
use std::ops::{Add, AddAssign, Mul, Sub};
use std::sync::OnceLock;

use snail_openxr_client::{OverlayImage, SkyCube};
use snail_ui::{Appearance, Color};

use crate::settings::ZenScene;

/// Picture sizes of a whole scene.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ArtSizes {
    /// Side of one face of the sky cube.
    pub sky_face: u32,
    pub floor: u32,
    pub windows: [u32; 2],
    pub ribbons: [u32; 2],
}

impl ArtSizes {
    /// On the headset: about 11 px per degree at a cube face centre (the
    /// strokes are soft and the stars are drops of paint, so this is plenty)
    /// and a few millimetres per pixel on the capsule.
    pub(crate) const FULL: Self = Self {
        sky_face: 1024,
        floor: 1024,
        windows: [2048, 448],
        ribbons: [2048, 256],
    };
    /// Unit tests paint small: a full scene takes seconds unoptimised.
    const SMALL: Self = Self {
        sky_face: 48,
        floor: 64,
        windows: [256, 56],
        ribbons: [256, 32],
    };
}

/// The sizes [`paint_scenery`] paints at.
pub(crate) const ART: ArtSizes = if cfg!(test) {
    ArtSizes::SMALL
} else {
    ArtSizes::FULL
};

/// The capsule: floor disk and window ring, metres from the user.
pub(crate) const CAPSULE_RADIUS_M: f32 = 2.2;
/// The floor lies this far under the eyes at entry.
pub(crate) const FLOOR_DROP_M: f32 = 1.3;
/// The window ring runs from the floor up to this height over the eyes.
pub(crate) const WINDOW_TOP_M: f32 = 1.7;

/// The two layers of ribbons (`RIBBONS[0]` nearer), each a full turn of
/// cylinder around the user.
pub(crate) const RIBBONS: [RibbonLayer; 2] = [
    RibbonLayer {
        radius: 5.0,
        bottom: -0.95,
        top: 1.25,
        ribbons: &[0],
        speed: 0.05,
    },
    RibbonLayer {
        radius: 6.8,
        bottom: -1.95,
        top: 0.85,
        ribbons: &[1, 2],
        speed: 0.032,
    },
];

/// The shooting star's picture: a streak with its head on the right.
pub(crate) const METEOR_PX: [u32; 2] = [512, 32];

/// Side of the bubble's picture.
pub(crate) const BUBBLE_PX: u32 = 192;

/// One layer of ribbons: a cylinder of `radius` metres from `bottom` to `top`
/// (metres over the eyes), turning at `speed` rad/s.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RibbonLayer {
    pub radius: f32,
    pub bottom: f32,
    pub top: f32,
    /// Which of the three ribbons of the preview it carries.
    ribbons: &'static [usize],
    pub speed: f32,
}

impl RibbonLayer {
    pub(crate) fn height(&self) -> f32 {
        self.top - self.bottom
    }
}

// ---- Colour ---------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Rgb(f32, f32, f32);

impl Rgb {
    const WHITE: Self = Self(1.0, 1.0, 1.0);

    fn of(color: Color) -> Self {
        let lin = |v: u8| {
            let x = f32::from(v) / 255.0;
            if x <= 0.040_45 {
                x / 12.92
            } else {
                ((x + 0.055) / 1.055).powf(2.4)
            }
        };
        Self(lin(color.r), lin(color.g), lin(color.b))
    }

    fn mix(self, other: Self, t: f32) -> Self {
        self + (other - self) * t
    }

    fn luma(self) -> f32 {
        0.2126 * self.0 + 0.7152 * self.1 + 0.0722 * self.2
    }
}

impl Add for Rgb {
    type Output = Self;
    fn add(self, o: Self) -> Self {
        Self(self.0 + o.0, self.1 + o.1, self.2 + o.2)
    }
}

impl AddAssign for Rgb {
    fn add_assign(&mut self, o: Self) {
        *self = *self + o;
    }
}

impl Sub for Rgb {
    type Output = Self;
    fn sub(self, o: Self) -> Self {
        Self(self.0 - o.0, self.1 - o.1, self.2 - o.2)
    }
}

impl Mul<f32> for Rgb {
    type Output = Self;
    fn mul(self, k: f32) -> Self {
        Self(self.0 * k, self.1 * k, self.2 * k)
    }
}

/// The paints of the menu skin, in linear light.
#[derive(Clone, Copy, Debug)]
struct Inks {
    deep: Rgb,
    mid: Rgb,
    wave: Rgb,
    edge: Rgb,
    liquid: Rgb,
    ink: Rgb,
    ink_dark: Rgb,
}

impl Inks {
    fn of(appearance: Appearance) -> Self {
        let skin = appearance.skin();
        Self {
            deep: Rgb::of(skin.deep),
            mid: Rgb::of(skin.mid),
            wave: Rgb::of(skin.wave),
            edge: Rgb::of(skin.edge),
            liquid: Rgb::of(skin.liquid),
            ink: Rgb::of(skin.ink),
            ink_dark: Rgb::of(skin.ink_dark),
        }
    }
}

/// Linear light to sRGB in 1/16 steps of a byte, so that the dither below
/// can fall between two bytes.
fn srgb_lut() -> &'static [f32; 4096] {
    static LUT: OnceLock<[f32; 4096]> = OnceLock::new();
    LUT.get_or_init(|| {
        std::array::from_fn(|i| {
            let x = i as f32 / 4095.0;
            let s = if x <= 0.003_130_8 {
                12.92 * x
            } else {
                1.055 * x.powf(1.0 / 2.4) - 0.055
            };
            s * 255.0
        })
    })
}

/// One pixel: `color` in linear light covering `alpha` of it, dithered by
/// `noise` (0..1) so dark gradients do not band. Premultiplied on the encoded
/// value, like [`Color::premultiplied`] and the rest of the overlay images.
fn encode(color: Rgb, alpha: f32, noise: f32) -> [u8; 4] {
    let lut = srgb_lut();
    let alpha = alpha.clamp(0.0, 1.0);
    let channel = |v: f32| {
        let s = lut[(sat(v) * 4095.0) as usize] + noise - 0.5;
        (s.clamp(0.0, 255.0) * alpha).round() as u8
    };
    [
        channel(color.0),
        channel(color.1),
        channel(color.2),
        (alpha * 255.0).round() as u8,
    ]
}

// ---- Noise (the preview's hashes, so the pictures match it) ----------------

fn fract(x: f32) -> f32 {
    x - x.floor()
}

fn sat(x: f32) -> f32 {
    x.clamp(0.0, 1.0)
}

/// GLSL `smoothstep`, also with `e0 > e1` (a falling edge).
fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = sat((x - e0) / (e1 - e0));
    t * t * (3.0 - 2.0 * t)
}

fn h3(p: [f32; 3]) -> f32 {
    let q = [
        fract(p[0] * 0.1031),
        fract(p[1] * 0.1030),
        fract(p[2] * 0.0973),
    ];
    let d = q[0] * (q[1] + 33.33) + q[1] * (q[0] + 33.33) + q[2] * (q[2] + 33.33);
    let q = q.map(|v| v + d);
    fract((q[0] + q[1]) * q[2])
}

fn h2(x: f32, y: f32) -> f32 {
    let q = [fract(x * 0.1031), fract(y * 0.1031), fract(x * 0.1031)];
    let d = q[0] * (q[1] + 33.33) + q[1] * (q[2] + 33.33) + q[2] * (q[0] + 33.33);
    let q = q.map(|v| v + d);
    fract((q[0] + q[1]) * q[2])
}

fn n2(x: f32, y: f32) -> f32 {
    let (ix, iy) = (x.floor(), y.floor());
    let (fx, fy) = (x - ix, y - iy);
    let (ux, uy) = (fx * fx * (3.0 - 2.0 * fx), fy * fy * (3.0 - 2.0 * fy));
    let a = h2(ix, iy);
    let b = h2(ix + 1.0, iy);
    let c = h2(ix, iy + 1.0);
    let d = h2(ix + 1.0, iy + 1.0);
    let lo = a + (b - a) * ux;
    let hi = c + (d - c) * ux;
    lo + (hi - lo) * uy
}

/// The bristles of a dry brush: long along the stroke (`along`), fine
/// across it (`across`).
fn hairs(along: f32, across: f32) -> f32 {
    0.55 * n2(along * 0.0035, across * 0.16)
        + 0.30 * n2(along * 0.006 + 9.0, across * 0.42)
        + 0.15 * n2(along * 0.012, across * 1.05 + 4.0)
}

/// `f` of an angle round the user, blended across the back (±π) so that
/// what it paints closes into a ring without a seam.
fn round_the_back(angle: f32, f: impl Fn(f32) -> f32) -> f32 {
    const BAND: f32 = 0.35;
    let here = f(angle);
    if angle > PI - BAND {
        let w = 0.5 * smoothstep(PI - BAND, PI, angle);
        here + (f(angle - TAU) - here) * w
    } else if angle < -PI + BAND {
        let w = 0.5 * smoothstep(-PI + BAND, -PI, angle);
        here + (f(angle + TAU) - here) * w
    } else {
        here
    }
}

/// Angle round the user: 0 ahead (-Z), positive to the right (+X).
fn azimuth(d: [f32; 3]) -> f32 {
    d[0].atan2(-d[2])
}

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let len = dot3(v, v).sqrt().max(1e-9);
    v.map(|x| x / len)
}

// ---- Stars -----------------------------------------------------------------

/// Stars in 3D cells of the unit sphere, `scale` cells across; `density` of
/// the cells hold one. `px` is the angular size of one texel: no star is
/// smaller.
fn star_layer(d: [f32; 3], scale: f32, density: f32, big: f32, px: f32) -> f32 {
    let p = d.map(|v| v * scale);
    let c = p.map(f32::floor);
    let h = h3(c);
    if h > density {
        return 0.0;
    }
    let off = [
        0.2 + 0.6 * h3(c.map(|v| v + 11.1)),
        0.2 + 0.6 * h3(c.map(|v| v + 23.7)),
        0.2 + 0.6 * h3(c.map(|v| v + 37.3)),
    ];
    let f = [
        p[0] - c[0] - off[0],
        p[1] - c[1] - off[1],
        p[2] - c[2] - off[2],
    ];
    let r = dot3(f, f).sqrt();
    let b = h3(c.map(|v| v + 5.3)).powi(4);
    let s = px * scale * 0.85 + big * b * 0.05;
    smoothstep(s, s * 0.15, r) * (0.12 + 1.5 * b)
}

fn stars(d: [f32; 3], band: f32, big: f32, px: f32) -> f32 {
    star_layer(d, 55.0, 0.06, big, px) * 1.3
        + star_layer(d, 110.0, 0.04 + 0.08 * band, big, px) * 0.8
        + star_layer(d, 210.0, 0.018 + 0.16 * band, 0.0, px) * 0.5
}

// ---- The scenes --------------------------------------------------------------

/// «Cielo pintado»: night painted with the menu's dry strokes, stars as
/// drops of paint all around (the capsule floats in space).
fn painted_sky(inks: &Inks, d: [f32; 3], px: f32) -> Rgb {
    let az = azimuth(d);
    let el = d[1].clamp(-1.0, 1.0).asin();
    let mut c = (inks.deep * 1.35).mix(inks.deep * 0.6, smoothstep(-0.6, 1.3, el));
    for k in 0..4 {
        let fk = k as f32;
        // Whole turns only, so each stroke closes behind the user.
        let turns = [1.0, 1.0, 2.0, 2.0][k];
        let yk =
            -0.45 + 0.36 * fk + 0.18 * (az * turns + fk * 1.7).sin() + 0.05 * (az * 3.0 - fk).sin();
        let dd = el - yk;
        let w = 0.10 + 0.05 * (az * 2.0 + fk * 2.0).sin();
        let hs = round_the_back(az, |a| hairs(a * 700.0 + fk * 300.0, dd * 820.0));
        let m = smoothstep(w, w * 0.2, dd.abs() + 0.05 * (hs - 0.5))
            * smoothstep(0.18, 0.62, hs + 0.25 * (az + fk).sin());
        let col = match k {
            0 => inks.mid,
            1 => inks.mid.mix(inks.wave, 0.6),
            2 => inks.mid.mix(inks.edge, 0.35),
            _ => inks.wave.mix(inks.liquid, 0.25),
        };
        c = c.mix(col * (0.42 + 0.55 * hs), m * (0.30 + 0.25 * hs));
        c += inks.edge * 0.10 * smoothstep(1.5 * px + 0.004, 0.0, (dd.abs() - w * 0.85).abs()) * m;
    }
    let s = stars(d, 0.35, 2.2, px);
    c.mix(inks.ink.mix(inks.liquid, 0.35), sat(s))
}

/// The sun of «Mar pintado»: low, ahead and to the left of the screen.
fn sun() -> [f32; 3] {
    normalize3([-0.52, 0.075, -0.85])
}

fn dusk_sky(inks: &Inks, d: [f32; 3]) -> Rgb {
    let s = sun();
    let el = d[1];
    let az = azimuth(d);
    let flat = normalize3([d[0], 0.0, d[2]]);
    let toward_sun = sat(dot3(flat, normalize3([s[0], 0.0, s[2]])));
    let horizon = inks
        .mid
        .mix(inks.wave, 0.55)
        .mix(inks.edge, 0.25 + 0.55 * toward_sun.powi(3));
    let mut sky = horizon.mix(inks.mid * 0.75, smoothstep(0.0, 0.22, el));
    sky = sky.mix(inks.deep, smoothstep(0.18, 0.75, el));
    let sd = dot3(d, s);
    sky +=
        inks.edge * sat(sd).powi(24) * 0.55 + inks.liquid * smoothstep(0.999_55, 0.9997, sd) * 1.3;
    // Three long strokes of cloud low over the sea.
    for k in 0..3 {
        let fk = k as f32;
        let yk = 0.06 + 0.07 * fk + 0.03 * (az * 2.0 + fk).sin();
        let dd = el - yk;
        let hs = round_the_back(az, |a| hairs(a * 1500.0 + fk * 500.0, dd * 2400.0));
        let m = smoothstep(0.022 + 0.01 * fk, 0.0, dd.abs() + 0.02 * (hs - 0.5))
            * smoothstep(0.25, 0.7, hs + 0.3 * (az * 2.0 + fk * 2.0).sin());
        sky = sky.mix(
            inks.mid.mix(inks.edge, 0.45 - 0.12 * fk) * (0.7 + 0.5 * hs),
            m * 0.55,
        );
    }
    sky
}

/// The sea: horizontal dabs that shrink towards the horizon and a road of
/// light under the sun. It stays still; the ribbons above it move.
fn painted_sea(inks: &Inks, d: [f32; 3]) -> Rgb {
    if d[1] >= 0.0 {
        return dusk_sky(inks, d);
    }
    let t = 2.4 / (-d[1]).max(1e-4);
    let az = azimuth(d);
    let dist = t.ln();
    // Near the capsule the dabs are large: calm them so they do not blot.
    let calm = smoothstep(2.4, 14.0, t);
    let hs = 0.5
        + (round_the_back(az, |a| hairs(a * 1700.0, dist * 300.0)) - 0.5) * (0.25 + 0.75 * calm);
    let base = inks
        .mid
        .mix(inks.wave, 0.7)
        .mix(inks.deep * 0.8, smoothstep(0.0, 0.30, -d[1]));
    let dab = smoothstep(
        0.35,
        0.75,
        round_the_back(az, |a| hairs(a * 900.0 + 40.0, dist * 140.0)),
    );
    let mut c = base * (0.38 + 0.95 * hs)
        + inks.wave.mix(inks.edge, 0.3) * (0.16 * dab * (-t * 0.02).exp());
    let s = sun();
    let sun_az = azimuth(s);
    let glints = smoothstep(
        0.35,
        0.8,
        round_the_back(az, |a| hairs(a * 2400.0, dist * 900.0)),
    );
    let road = (-((az - sun_az) * (3.0 + 1.4 * t)).powi(2)).exp() * glints;
    c += inks.edge.mix(inks.liquid, 0.5) * (road * 0.95 * (-t * 0.04).exp());
    // The far sea melts into the haze of the horizon.
    c.mix(
        dusk_sky(inks, [d[0], 0.002, d[2]]),
        smoothstep(-0.03, 0.0, d[1]) * 0.6,
    )
}

fn scene_color(scene: ZenScene, inks: &Inks, d: [f32; 3], px: f32) -> Rgb {
    match scene {
        ZenScene::PaintedSky => painted_sky(inks, d, px),
        ZenScene::PaintedSea => painted_sea(inks, d),
        // Never painted: the cameras show it.
        ZenScene::RealRoom => Rgb(0.0, 0.0, 0.0),
    }
}

// ---- Sky cube --------------------------------------------------------------

/// Direction of the pixel `(x, y)` of cube face `face`, in the face order of
/// `XR_KHR_composition_layer_cube` (+X, -X, +Y, -Y, +Z, -Z) with row 0 on top
/// (the Vulkan cube map convention).
pub(crate) fn face_direction(face: usize, x: f32, y: f32, size: u32) -> [f32; 3] {
    let sc = 2.0 * x / size as f32 - 1.0;
    let tc = 2.0 * y / size as f32 - 1.0;
    let d = match face {
        0 => [1.0, -tc, -sc],
        1 => [-1.0, -tc, sc],
        2 => [sc, 1.0, tc],
        3 => [sc, -1.0, -tc],
        4 => [sc, -tc, 1.0],
        _ => [-sc, -tc, -1.0],
    };
    normalize3(d)
}

/// The face and pixel coordinates (0..size) a direction falls on: the
/// inverse of [`face_direction`] (the preview samples the cube with it).
#[cfg(test)]
pub(crate) fn cube_lookup(d: [f32; 3], size: u32) -> (usize, f32, f32) {
    let [x, y, z] = d;
    let (ax, ay, az) = (x.abs(), y.abs(), z.abs());
    let (face, sc, tc) = if ax >= ay && ax >= az {
        if x > 0.0 {
            (0, -z / ax, -y / ax)
        } else {
            (1, z / ax, -y / ax)
        }
    } else if ay >= az {
        if y > 0.0 {
            (2, x / ay, z / ay)
        } else {
            (3, x / ay, -z / ay)
        }
    } else if z > 0.0 {
        (4, x / az, -y / az)
    } else {
        (5, -x / az, -y / az)
    };
    let s = size as f32;
    (face, (sc + 1.0) * 0.5 * s, (tc + 1.0) * 0.5 * s)
}

pub(crate) fn pixel_noise(face: usize, x: u32, y: u32) -> f32 {
    h2(x as f32 + face as f32 * 1031.0, y as f32 + 0.5)
}

/// Paints the whole cube of `scene` in the colours of `appearance`, one
/// thread per face.
pub(crate) fn paint_sky(
    scene: ZenScene,
    appearance: Appearance,
    face: u32,
    revision: u64,
) -> SkyCube {
    let inks = Inks::of(appearance);
    // Angular size of one texel at a face centre.
    let px = 2.0 / face as f32;
    let face_bytes = SkyCube::byte_len(face) / SkyCube::FACES;
    let mut rgba = vec![0_u8; SkyCube::byte_len(face)];
    std::thread::scope(|threads| {
        for (index, chunk) in rgba.chunks_mut(face_bytes).enumerate() {
            let inks = &inks;
            threads.spawn(move || {
                let (pixels, _) = chunk.as_chunks_mut::<4>();
                for (i, out) in pixels.iter_mut().enumerate() {
                    let (x, y) = (i as u32 % face, i as u32 / face);
                    let d = face_direction(index, x as f32 + 0.5, y as f32 + 0.5, face);
                    let c = scene_color(scene, inks, d, px);
                    *out = encode(c, 1.0, pixel_noise(index, x, y));
                }
            });
        }
    });
    SkyCube {
        face,
        revision,
        rgba,
    }
}

// ---- Capsule -----------------------------------------------------------------

fn image(
    width: u32,
    height: u32,
    revision: u64,
    paint: impl Fn(u32, u32) -> [u8; 4],
) -> OverlayImage {
    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height {
        for x in 0..width {
            rgba.extend_from_slice(&paint(x, y));
        }
    }
    OverlayImage {
        width,
        height,
        revision,
        rgba,
    }
}

/// The capsule floor seen from above: a dark disk brushed in rings, with a
/// light rim at its edge and a fainter ring half way in. Row 0 is the far
/// side (the quad lies with its top towards -Z).
pub(crate) fn paint_floor(appearance: Appearance, side_px: u32, revision: u64) -> OverlayImage {
    let inks = Inks::of(appearance);
    let side = side_px as f32;
    let metres = 2.0 * CAPSULE_RADIUS_M / side;
    image(side_px, side_px, revision, |x, y| {
        let p = [
            (x as f32 + 0.5 - side * 0.5) * metres,
            (y as f32 + 0.5 - side * 0.5) * metres,
        ];
        let r = (p[0] * p[0] + p[1] * p[1]).sqrt();
        let alpha = 0.94 * smoothstep(CAPSULE_RADIUS_M, CAPSULE_RADIUS_M - 0.03, r);
        if alpha <= 0.0 {
            return [0; 4];
        }
        let angle = p[0].atan2(-p[1]);
        let mut f = (inks.deep * 1.15).mix(inks.mid * 0.42, smoothstep(CAPSULE_RADIUS_M, 0.0, r));
        f += inks.edge * (0.30 * smoothstep(metres + 0.02, 0.0, (r - 2.12).abs()));
        f += inks.wave * (0.08 * smoothstep(metres + 0.01, 0.0, (r - 1.2).abs()));
        let hs = round_the_back(angle, |a| hairs(a * 900.0, r * 700.0));
        f = f * (0.85 + 0.3 * hs);
        encode(f, alpha, h2(x as f32, y as f32))
    })
}

/// The window frame of the capsule unrolled: `size[0]` columns for a
/// whole turn (column 0 behind the user's left, the middle column ahead) and
/// rows from [`WINDOW_TOP_M`] down to the floor. Ten ribs, a sill under the
/// screen, a beam overhead and a faint sheen of glass between them.
pub(crate) fn paint_windows(appearance: Appearance, size: [u32; 2], revision: u64) -> OverlayImage {
    let inks = Inks::of(appearance);
    let [w, h] = size;
    let height = WINDOW_TOP_M + FLOOR_DROP_M;
    let metres = height / h as f32;
    image(w, h, revision, |x, y| {
        let a = ((x as f32 + 0.5) / w as f32 - 0.5) * TAU;
        let py = WINDOW_TOP_M - (y as f32 + 0.5) * metres;
        let seg = TAU / 10.0;
        // Arc length to the nearest rib, in metres. The ribs sit half a pane
        // off: a window is straight ahead and another straight behind.
        let s = (fract(a / seg) - 0.5) * seg * CAPSULE_RADIUS_M;
        let rib = smoothstep(0.016 + metres, 0.016, s.abs());
        let sill = smoothstep(0.012 + metres, 0.012, (py + 0.55).abs());
        let top = smoothstep(0.03 + metres, 0.03, (py - 1.55).abs());
        let m = rib.max(sill).max(top);
        let metal = inks.deep.mix(inks.mid, 0.22) * 0.8
            + inks.edge * (0.22 * smoothstep(metres * 1.5 + 0.004, 0.0, (s + 0.008).abs()) * rib)
            + inks.edge * (0.18 * smoothstep(metres * 1.5 + 0.003, 0.0, (py + 0.545).abs()) * sill);
        let glass = 0.035
            * smoothstep(0.0, 1.0, (a * 3.0 + py * 1.5).sin() * 0.5 + 0.5)
            * smoothstep(WINDOW_TOP_M, 0.0, py);
        let alpha = (m * 0.96).max(glass);
        if alpha <= 0.0 {
            return [0; 4];
        }
        encode(inks.ink.mix(metal, m), alpha, h2(x as f32, y as f32 + 7.0))
    })
}

// ---- Ribbons -----------------------------------------------------------------

/// The line of ribbon `i` at angle `a`, metres over the eyes on the cylinder
/// of the preview (radius `5 + 1.8 i`). Whole turns only, so a layer can spin.
fn ribbon_line(i: usize, a: f32) -> f32 {
    let fi = i as f32;
    0.55 - 0.42 * fi
        + 0.34 * (a * 2.0 + fi * 1.9).sin()
        + 0.17 * (a * 3.0 - fi * 2.3).sin()
        + 0.06 * (a * 7.0 + fi).sin()
}

/// Light of the ribbons of `layer`, unrolled like [`paint_windows`]: a thin
/// bright line with a glow that falls away under it, like the waves of the
/// PSP menu. The light adds to what is behind (alpha stays low).
pub(crate) fn paint_ribbons(
    appearance: Appearance,
    layer: RibbonLayer,
    size: [u32; 2],
    revision: u64,
) -> OverlayImage {
    let inks = Inks::of(appearance);
    let [w, h] = size;
    let metres = layer.height() / h as f32;
    image(w, h, revision, |x, y| {
        let a = ((x as f32 + 0.5) / w as f32 - 0.5) * TAU;
        let py = layer.top - (y as f32 + 0.5) * metres;
        let mut light = Rgb::default();
        for &i in layer.ribbons {
            let fi = i as f32;
            // Keep the ribbon's angle when it is carried by another cylinder.
            let k = layer.radius / (5.0 + 1.8 * fi);
            let dd = ribbon_line(i, a) * k - py;
            let px = metres;
            let line = smoothstep(px * 1.6 + 0.02 * k, 0.0, dd.abs());
            let halo = (-(dd / (0.09 * k)).powi(2)).exp();
            let body = smoothstep(-px, px, dd) * (-dd / k * 2.2 / (0.55 + 0.25 * fi)).exp();
            let fade = 0.55 + 0.45 * (a + fi * 2.0).sin();
            light += inks.edge.mix(inks.liquid, fi * 0.45)
                * ((line * 0.9 + halo * 0.22 + body * 0.42) * fade);
        }
        let alpha = sat(light.luma() * 0.35);
        if light.luma() <= 1e-4 {
            return [0; 4];
        }
        // Premultiplied: colour is `light`, alpha only darkens a little.
        let lut = srgb_lut();
        let n = h2(x as f32 + 3.0, y as f32) - 0.5;
        let ch = |v: f32| {
            (lut[(sat(v) * 4095.0) as usize] + n)
                .round()
                .clamp(0.0, 255.0) as u8
        };
        [
            ch(light.0),
            ch(light.1),
            ch(light.2),
            (alpha * 255.0).round() as u8,
        ]
    })
}

// ---- Shooting star -----------------------------------------------------------

/// A streak of warm light, tail on the left, head on the right.
pub(crate) fn paint_meteor(revision: u64) -> OverlayImage {
    let [w, h] = METEOR_PX;
    let warm = Rgb(1.0, 0.94, 0.82);
    image(w, h, revision, |x, y| {
        let u = (x as f32 + 0.5) / w as f32;
        let v = ((y as f32 + 0.5) / h as f32 - 0.5) * 2.0;
        let width = 0.12 + 0.55 * u * u;
        let across = (-(v / width).powi(2) * 3.0).exp();
        let along = u.powf(2.5) * smoothstep(1.0, 0.97, u);
        let head = (-((u - 0.965) * 40.0).powi(2) - (v * 2.2).powi(2)).exp();
        let light = warm * (along * across * 1.1 + head * 1.6);
        let lut = srgb_lut();
        let ch = |v: f32| lut[(sat(v) * 4095.0) as usize].round() as u8;
        [
            ch(light.0),
            ch(light.1),
            ch(light.2),
            (sat(head * 0.6 + along * across * 0.2) * 255.0) as u8,
        ]
    })
}

// ---- A whole scene -------------------------------------------------------------

/// Which picture of [`ZenScenery::images`] holds what.
pub(crate) const FLOOR: usize = 0;
pub(crate) const WINDOWS: usize = 1;
/// «Mar pintado»: the nearer and the farther ribbons.
pub(crate) const RIBBON_NEAR: usize = 2;
pub(crate) const RIBBON_FAR: usize = 3;
/// «Cielo pintado»: the shooting star.
pub(crate) const METEOR: usize = 2;

/// Everything one scene shows, painted for one appearance.
#[derive(Debug)]
pub(crate) struct ZenScenery {
    pub scene: ZenScene,
    pub sky: std::sync::Arc<SkyCube>,
    /// Indexed by [`FLOOR`], [`WINDOWS`], then the scene's own pictures.
    pub images: Vec<std::sync::Arc<OverlayImage>>,
}

/// Paints a whole scene, its pieces side by side on their own threads
/// (about half a second on a PC; this runs off the XR and menu threads).
pub(crate) fn paint_scenery(scene: ZenScene, appearance: Appearance, revision: u64) -> ZenScenery {
    use std::sync::Arc;
    std::thread::scope(|threads| {
        let sky = threads.spawn(move || paint_sky(scene, appearance, ART.sky_face, revision));
        let floor = threads.spawn(move || paint_floor(appearance, ART.floor, revision));
        let windows = threads.spawn(move || paint_windows(appearance, ART.windows, revision));
        let extra: Vec<_> = match scene {
            ZenScene::PaintedSea => RIBBONS
                .iter()
                .map(|&layer| {
                    threads.spawn(move || paint_ribbons(appearance, layer, ART.ribbons, revision))
                })
                .collect(),
            ZenScene::PaintedSky => vec![threads.spawn(move || paint_meteor(revision))],
            ZenScene::RealRoom => Vec::new(),
        };
        let join = |handle: std::thread::ScopedJoinHandle<'_, OverlayImage>| {
            Arc::new(handle.join().expect("zen painter panicked"))
        };
        let mut images = vec![join(floor), join(windows)];
        images.extend(extra.into_iter().map(join));
        ZenScenery {
            scene,
            sky: Arc::new(sky.join().expect("zen sky painter panicked")),
            images,
        }
    })
}

// ---- Bubble ------------------------------------------------------------------

/// The look of the bubble.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct BubbleState {
    pub hovered: bool,
    /// The scene a tap leads to: its sign is drawn on the bubble.
    pub leads_to: ZenScene,
}

/// A liquid orb in the menu paint, lit from the top left, with the sign of
/// the scene it leads to: a crescent moon for the sky, two waves for the sea,
/// an eye for the room.
/// At rest the orb is a little smaller than its picture; under a laser it
/// swells and fills with the skin's liquid.
pub(crate) fn paint_bubble(
    appearance: Appearance,
    state: BubbleState,
    revision: u64,
) -> OverlayImage {
    let inks = Inks::of(appearance);
    let side = BUBBLE_PX as f32;
    let hover = if state.hovered { 1.0 } else { 0.0 };
    let radius = side * 0.5 * (0.88 + 0.12 * hover) - 1.0;
    let px = 1.0 / radius;
    image(BUBBLE_PX, BUBBLE_PX, revision, |x, y| {
        let u = [
            (x as f32 + 0.5 - side * 0.5) / radius,
            (side * 0.5 - y as f32 - 0.5) / radius,
        ];
        let l = (u[0] * u[0] + u[1] * u[1]).sqrt();
        let cover = smoothstep(1.0 + px, 1.0 - px, l);
        if cover <= 0.0 {
            return [0; 4];
        }
        let z = sat(1.0 - l * l).sqrt();
        let mut fill = inks.deep.mix(inks.mid, 0.75).mix(inks.liquid, hover * 0.85);
        fill = fill * (0.75 + 0.35 * z);
        // A thin lit rim, like the menu's liquid against the dark.
        fill += inks.edge * (0.6 * smoothstep(0.84, 1.0, l).powi(2));
        let glint = ((u[0] + 0.33).powi(2) + (u[1] - 0.42).powi(2)).sqrt();
        fill += Rgb::WHITE * (0.55 * smoothstep(0.22, 0.0, glint));
        let sign = match state.leads_to {
            ZenScene::PaintedSky => moon(u, px * 1.5),
            ZenScene::PaintedSea => waves(u, px * 1.5),
            ZenScene::RealRoom => eye(u, px * 1.5),
        };
        let ink = inks.ink.mix(inks.ink_dark, hover);
        encode(fill.mix(ink, sign), cover, h2(x as f32, y as f32))
    })
}

fn moon(u: [f32; 2], aa: f32) -> f32 {
    let c1 = ((u[0] + 0.04).powi(2) + u[1].powi(2)).sqrt() - 0.48;
    let c2 = ((u[0] - 0.20).powi(2) + (u[1] - 0.17).powi(2)).sqrt() - 0.42;
    smoothstep(aa, -aa, c1.max(-c2))
}

/// An open eye: two lids (arcs of two circles) round a pupil.
fn eye(u: [f32; 2], aa: f32) -> f32 {
    let lid = |centre_y: f32| (u[0] * u[0] + (u[1] - centre_y).powi(2)).sqrt() - 0.66;
    // Negative inside the almond both circles share.
    let almond = lid(-0.34).max(lid(0.34));
    let outline = almond.abs() - 0.065;
    let pupil = (u[0] * u[0] + u[1] * u[1]).sqrt() - 0.14;
    smoothstep(aa, -aa, outline.min(pupil))
}

fn waves(u: [f32; 2], aa: f32) -> f32 {
    let mut ink: f32 = 0.0;
    for (row, phase) in [(0.14_f32, 0.0_f32), (-0.16, 1.2)] {
        let k = 5.2;
        let amp = 0.09;
        let x = u[0].clamp(-0.46, 0.46);
        let wave = row + amp * (x * k + phase).sin();
        let slope = amp * k * (x * k + phase).cos();
        let dy = (u[1] - wave) / (1.0 + slope * slope).sqrt();
        let dx = u[0] - x;
        let dist = (dx * dx + dy * dy).sqrt() - 0.075;
        ink = ink.max(smoothstep(aa, -aa, dist));
    }
    ink
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cube_lookup_inverts_face_direction() {
        for face in 0..6 {
            for (x, y) in [(3.5, 60.5), (32.0, 32.0), (63.5, 0.5), (10.25, 40.75)] {
                let d = face_direction(face, x, y, 64);
                let (f, lx, ly) = cube_lookup(d, 64);
                assert_eq!(f, face);
                assert!(
                    (lx - x).abs() < 1e-3 && (ly - y).abs() < 1e-3,
                    "{face} {x} {y} -> {lx} {ly}"
                );
            }
        }
    }

    #[test]
    fn face_directions_match_the_cube_order() {
        let near = |a: [f32; 3], b: [f32; 3]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 0.1);
        let mid = |face| face_direction(face, 32.0, 32.0, 64);
        assert!(near(mid(0), [1.0, 0.0, 0.0]));
        assert!(near(mid(1), [-1.0, 0.0, 0.0]));
        assert!(near(mid(2), [0.0, 1.0, 0.0]));
        assert!(near(mid(3), [0.0, -1.0, 0.0]));
        assert!(near(mid(4), [0.0, 0.0, 1.0]));
        assert!(near(mid(5), [0.0, 0.0, -1.0]));
        // Row 0 is the top of a side face. Seen from outside like a cube map,
        // the front (-Z) face's column 0 meets the right (+X) face's last.
        assert!(face_direction(0, 32.0, 0.0, 64)[1] > 0.5);
        assert!(near(
            face_direction(5, 0.0, 32.0, 64),
            face_direction(0, 64.0, 32.0, 64)
        ));
    }

    #[test]
    fn sky_cube_is_valid_and_opaque() {
        let cube = paint_sky(ZenScene::PaintedSky, Appearance::Rocio, 64, 3);
        assert!(cube.is_valid());
        assert_eq!(cube.revision, 3);
        assert!(cube.rgba.chunks(4).all(|px| px[3] == 255));
    }

    #[test]
    fn scenes_differ_and_follow_the_appearance() {
        let sky = paint_sky(ZenScene::PaintedSky, Appearance::Azul, 32, 1);
        let sea = paint_sky(ZenScene::PaintedSea, Appearance::Azul, 32, 1);
        let red = paint_sky(ZenScene::PaintedSea, Appearance::Rojo, 32, 1);
        assert_ne!(sky.rgba, sea.rgba);
        assert_ne!(sea.rgba, red.rgba);
    }

    #[test]
    fn the_strokes_close_behind_the_user() {
        let inks = Inks::of(Appearance::Rocio);
        for scene in ZenScene::ALL.into_iter().filter(|scene| scene.is_painted()) {
            for el in [-0.3_f32, 0.05, 0.3] {
                let at = |az: f32| {
                    let d = [az.sin() * el.cos(), el.sin(), -az.cos() * el.cos()];
                    scene_color(scene, &inks, d, 0.002)
                };
                let (a, b) = (at(PI - 1e-4), at(-PI + 1e-4));
                let gap = (a.0 - b.0).abs() + (a.1 - b.1).abs() + (a.2 - b.2).abs();
                assert!(gap < 0.02, "{scene:?} at {el}: {a:?} vs {b:?}");
            }
        }
    }

    #[test]
    fn ribbons_and_windows_wrap_round() {
        for image in [
            paint_ribbons(Appearance::Rocio, RIBBONS[0], [512, 64], 1),
            paint_ribbons(Appearance::Rocio, RIBBONS[1], [512, 64], 1),
            paint_windows(Appearance::Rocio, [512, 112], 1),
        ] {
            let w = image.width as usize;
            let row_px = |y: usize, x: usize| &image.rgba[(y * w + x) * 4..(y * w + x) * 4 + 4];
            let mut lit = false;
            for y in 0..image.height as usize {
                let (first, last) = (row_px(y, 0), row_px(y, w - 1));
                lit |= first[3] > 0;
                let gap: i32 = first
                    .iter()
                    .zip(last)
                    .map(|(a, b)| (i32::from(*a) - i32::from(*b)).abs())
                    .sum();
                assert!(gap < 40, "row {y}: {first:?} vs {last:?}");
            }
            assert!(lit || image.rgba.chunks(4).any(|p| p[3] > 0));
        }
    }

    #[test]
    fn floor_is_a_disk() {
        let side = 128;
        let floor = paint_floor(Appearance::Plata, side, 1);
        let at = |x: u32, y: u32| floor.rgba[((y * side + x) * 4 + 3) as usize];
        assert!(at(side / 2, side / 2) > 200);
        assert_eq!(at(0, 0), 0);
        assert_eq!(at(side - 1, side - 1), 0);
    }

    #[test]
    fn bubble_shows_where_it_leads_and_swells_under_a_laser() {
        let paint = |hovered, leads_to| {
            paint_bubble(Appearance::Rocio, BubbleState { hovered, leads_to }, 1).rgba
        };
        let rest = paint(false, ZenScene::PaintedSky);
        assert_ne!(rest, paint(false, ZenScene::PaintedSea));
        let room = paint(false, ZenScene::RealRoom);
        assert_ne!(rest, room);
        assert_ne!(room, paint(false, ZenScene::PaintedSea));
        let hover = paint(true, ZenScene::PaintedSky);
        let covered = |rgba: &[u8]| rgba.chunks(4).filter(|p| p[3] > 0).count();
        assert!(covered(&hover) > covered(&rest));
        // Premultiplied: no channel exceeds alpha.
        assert!(rest
            .chunks(4)
            .all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]));
    }

    /// Composes the layers the way the compositor would (sky, far ribbons,
    /// near ribbons, windows, floor; premultiplied over, in linear light)
    /// and writes pictures to look at:
    /// `ZEN_PREVIEW_DIR=/tmp/zen cargo test -p snail-quest --release preview -- --ignored`
    #[test]
    #[ignore = "writes preview pictures"]
    fn preview() {
        let Ok(dir) = std::env::var("ZEN_PREVIEW_DIR") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        let decode = |b: u8| Rgb::of(Color::rgb(b, 0, 0)).0;
        let sample = |img: &OverlayImage, u: f32, v: f32| -> (Rgb, f32) {
            let x = ((fract(u) * img.width as f32) as usize).min(img.width as usize - 1);
            let y =
                ((v.clamp(0.0, 0.9999) * img.height as f32) as usize).min(img.height as usize - 1);
            let p = &img.rgba[(y * img.width as usize + x) * 4..][..4];
            (
                Rgb(decode(p[0]), decode(p[1]), decode(p[2])),
                f32::from(p[3]) / 255.0,
            )
        };
        let over = |dst: Rgb, (src, a): (Rgb, f32)| src + dst * (1.0 - a);
        let appearances: Vec<Appearance> = match std::env::var("ZEN_PREVIEW_ALL") {
            Ok(_) => vec![
                Appearance::Rocio,
                Appearance::Azul,
                Appearance::Rojo,
                Appearance::Plata,
            ],
            Err(_) => vec![Appearance::Rocio],
        };
        for appearance in appearances {
            let full = ArtSizes::FULL;
            let windows = paint_windows(appearance, full.windows, 1);
            let floor = paint_floor(appearance, full.floor, 1);
            let ribbons = RIBBONS.map(|layer| paint_ribbons(appearance, layer, full.ribbons, 1));
            for scene in ZenScene::ALL.into_iter().filter(|scene| scene.is_painted()) {
                let started = std::time::Instant::now();
                let cube = paint_sky(scene, appearance, full.sky_face, 1);
                eprintln!("{scene:?} {appearance:?}: cube in {:?}", started.elapsed());
                let look = |d: [f32; 3]| -> Rgb {
                    let (face, x, y) = cube_lookup(d, cube.face);
                    let (x, y) = ((x as u32).min(cube.face - 1), (y as u32).min(cube.face - 1));
                    let p = &cube.rgba
                        [((face as u32 * cube.face + y) * cube.face + x) as usize * 4..][..4];
                    let mut c = Rgb(decode(p[0]), decode(p[1]), decode(p[2]));
                    let flat = (d[0] * d[0] + d[2] * d[2]).sqrt().max(1e-6);
                    let u = 0.5 + azimuth(d) / TAU;
                    if scene == ZenScene::PaintedSea {
                        for (layer, img) in RIBBONS.iter().zip(&ribbons).rev() {
                            let y = d[1] * layer.radius / flat;
                            if (layer.bottom..layer.top).contains(&y) {
                                c = over(c, sample(img, u, (layer.top - y) / layer.height()));
                            }
                        }
                    }
                    let y = d[1] * CAPSULE_RADIUS_M / flat;
                    if (-FLOOR_DROP_M..WINDOW_TOP_M).contains(&y) {
                        c = over(
                            c,
                            sample(
                                &windows,
                                u,
                                (WINDOW_TOP_M - y) / (WINDOW_TOP_M + FLOOR_DROP_M),
                            ),
                        );
                    }
                    if d[1] < 0.0 {
                        let t = FLOOR_DROP_M / -d[1];
                        let (px, pz) = (d[0] * t, d[2] * t);
                        let span = 2.0 * CAPSULE_RADIUS_M;
                        if px.abs() < CAPSULE_RADIUS_M && pz.abs() < CAPSULE_RADIUS_M {
                            c = over(
                                c,
                                sample(
                                    &floor,
                                    (px + CAPSULE_RADIUS_M) / span,
                                    (pz + CAPSULE_RADIUS_M) / span,
                                ),
                            );
                        }
                    }
                    c
                };
                let write = |name: &str, w: u32, h: u32, dir_of: &dyn Fn(f32, f32) -> [f32; 3]| {
                    let lut = srgb_lut();
                    let mut ppm = format!("P6 {w} {h} 255\n").into_bytes();
                    for y in 0..h {
                        for x in 0..w {
                            let c = look(dir_of(
                                (x as f32 + 0.5) / w as f32,
                                (y as f32 + 0.5) / h as f32,
                            ));
                            for v in [c.0, c.1, c.2] {
                                ppm.push(lut[(sat(v) * 4095.0) as usize].round() as u8);
                            }
                        }
                    }
                    let file = dir.join(format!("{}-{appearance:?}-{name}.ppm", scene.name()));
                    std::fs::write(file, ppm).unwrap();
                };
                write("panorama", 2048, 1024, &|u, v| {
                    let (az, el) = ((u - 0.5) * TAU, (0.5 - v) * PI);
                    [az.sin() * el.cos(), el.sin(), -az.cos() * el.cos()]
                });
                for (name, yaw, pitch) in [
                    ("ahead", 0.0_f32, 0.05_f32),
                    ("down", 0.4, -0.75),
                    ("behind", PI, 0.1),
                ] {
                    write(name, 1600, 1000, &|u, v| {
                        let (tx, ty) = (1.15, 1.15 * 1000.0 / 1600.0);
                        let q = [(u * 2.0 - 1.0) * tx, (1.0 - v * 2.0) * ty, -1.0];
                        let (cp, sp) = (pitch.cos(), pitch.sin());
                        let q = [q[0], q[1] * cp - q[2] * sp, q[1] * sp + q[2] * cp];
                        let (cy, sy) = (yaw.cos(), yaw.sin());
                        normalize3([q[0] * cy - q[2] * sy, q[1], q[0] * sy + q[2] * cy])
                    });
                }
            }
        }
        let bubble_dir = dir.clone();
        for (i, state) in [
            BubbleState {
                hovered: false,
                leads_to: ZenScene::PaintedSky,
            },
            BubbleState {
                hovered: true,
                leads_to: ZenScene::PaintedSky,
            },
            BubbleState {
                hovered: false,
                leads_to: ZenScene::PaintedSea,
            },
        ]
        .into_iter()
        .enumerate()
        {
            let img = paint_bubble(Appearance::Rocio, state, 1);
            let mut pam = format!(
                "P7\nWIDTH {0}\nHEIGHT {0}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n",
                BUBBLE_PX
            )
            .into_bytes();
            pam.extend_from_slice(&img.rgba);
            std::fs::write(bubble_dir.join(format!("bubble-{i}.pam")), pam).unwrap();
        }
    }

    #[test]
    fn scenery_holds_each_scene_pieces() {
        let sea = paint_scenery(ZenScene::PaintedSea, Appearance::Azul, 4);
        assert_eq!(sea.images.len(), 4);
        assert_eq!(sea.images[RIBBON_FAR].width, ART.ribbons[0]);
        let sky = paint_scenery(ZenScene::PaintedSky, Appearance::Azul, 5);
        assert_eq!(sky.images.len(), 3);
        assert_eq!(sky.images[METEOR].width, METEOR_PX[0]);
        assert!(sky.sky.is_valid() && sky.images.iter().all(|image| image.revision == 5));
    }

    #[test]
    fn meteor_is_brightest_at_its_head() {
        let meteor = paint_meteor(1);
        let [w, h] = METEOR_PX;
        let at = |x: u32| meteor.rgba[(((h / 2) * w + x) * 4) as usize];
        assert!(at(w * 96 / 100) > at(w / 2));
        assert!(at(w / 2) > at(w / 10));
    }
}

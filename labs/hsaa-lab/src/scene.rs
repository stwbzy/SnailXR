//! Synthetic world for the bench: an "eye chart" wall one unit in front of
//! the viewer (rows of glyphs from 5 to 28 output pixels, 1–2 px lines, a
//! 2 px checker and a diagonal fence), plus an optional moving disc. Every
//! value is a continuous function of the view direction, so any pose and
//! jitter is rendered exactly.

use snail_hsaa::{EyeIntrinsics, Image, Quat, Rgb};

/// What moves in the scene.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SceneKind {
    /// Static wall, standing head sway (±0.15°).
    Text,
    /// Static wall, steady head turn (20°/s yaw).
    Turn,
    /// Disc crossing the wall, head still-ish.
    Object,
    /// Bright pale hand + dark sleeve moving fast over a dark linear room (Clip 1).
    DarkHand,
    /// Bouncing avatar over a dark linear room with a flashing UI panel (Clip 2).
    UiFlash,
}

impl SceneKind {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "texto" | "text" => Some(Self::Text),
            "giro" | "turn" => Some(Self::Turn),
            "objeto" | "object" => Some(Self::Object),
            "mano_oscura" | "dark-hand" => Some(Self::DarkHand),
            "ui_flash" | "ui-flash" => Some(Self::UiFlash),
            _ => None,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Text => "texto",
            Self::Turn => "giro",
            Self::Object => "objeto",
            Self::DarkHand => "mano_oscura",
            Self::UiFlash => "ui_flash",
        }
    }

    /// True when the scene renders in linear light (needs perceptual HSAA & sRGB wake metrics).
    pub const fn is_linear(self) -> bool {
        matches!(self, Self::DarkHand | Self::UiFlash)
    }

    /// True when the scene produces a moving/disoccluded wake worth scoring separately.
    pub const fn has_wake(self) -> bool {
        matches!(self, Self::Object | Self::DarkHand | Self::UiFlash)
    }
}

/// Scene at one instant.
#[derive(Clone, Copy, Debug)]
pub struct World {
    pub kind: SceneKind,
    /// Wall units per output pixel at the image center (sets glyph sizes).
    pub unit_per_px: f32,
    /// Disc center on the wall, in wall units, if any.
    pub disc: Option<[f32; 2]>,
    /// Disc radius in wall units.
    pub disc_radius: f32,
    /// Hand center for `DarkHand`, in wall units.
    pub hand_center: Option<[f32; 2]>,
    /// Avatar center for `UiFlash`, in wall units.
    pub dancer_center: Option<[f32; 2]>,
    /// Whether the translucent UI panel is visible in `UiFlash`.
    pub ui_on: bool,
}

/// Head orientation at frame `f` (72 Hz).
pub fn head(kind: SceneKind, f: u32) -> Quat {
    let t = f as f32 / 72.0;
    let (yaw, pitch) = match kind {
        SceneKind::Text | SceneKind::Object | SceneKind::DarkHand | SceneKind::UiFlash => (
            0.15f32.to_radians() * (t * 0.45 * std::f32::consts::TAU).sin(),
            0.10f32.to_radians() * (t * 0.7 * std::f32::consts::TAU + 1.0).sin(),
        ),
        SceneKind::Turn => (20f32.to_radians() * t - 0.3, 0.0),
    };
    Quat::from_axis_angle([0.0, 1.0, 0.0], yaw) * Quat::from_axis_angle([1.0, 0.0, 0.0], pitch)
}

impl World {
    pub fn at_frame(kind: SceneKind, f: u32, unit_per_px: f32) -> Self {
        let disc = (kind == SceneKind::Object).then(|| {
            // Crosses 60 % of the view in ~1.3 s: 3 output px per frame.
            let x = -0.6 + 3.0 * unit_per_px * f as f32;
            [x, -0.05]
        });
        let hand_center = (kind == SceneKind::DarkHand).then(|| {
            // Sweeps back and forth at ~8 output px per frame.
            let phase = (f as f32 * 8.0 * unit_per_px).rem_euclid(1.4);
            let x = if phase < 0.7 {
                -0.35 + phase
            } else {
                0.35 - (phase - 0.7)
            };
            [x, -0.06 + 0.04 * (f as f32 * 0.11).sin()]
        });
        let dancer_center = (kind == SceneKind::UiFlash).then(|| {
            // Bounces at ~4 output px per frame.
            let t = f as f32;
            [0.08 * (t * 0.14).sin(), -0.03 + 0.06 * (t * 0.22).cos()]
        });
        let ui_on = kind == SceneKind::UiFlash && (f / 18).is_multiple_of(2);
        Self {
            kind,
            unit_per_px,
            disc,
            disc_radius: 45.0 * unit_per_px,
            hand_center,
            dancer_center,
            ui_on,
        }
    }

    /// Colour seen along a tracking-space direction.
    pub fn shade(&self, d: [f32; 3]) -> Rgb {
        if d[2] > -1e-3 {
            return [0.05, 0.05, 0.08];
        }
        let u = d[0] / -d[2];
        let v = d[1] / -d[2];
        match self.kind {
            SceneKind::DarkHand => {
                return shade_dark_hand(u, v, self.unit_per_px, self.hand_center)
            }
            SceneKind::UiFlash => {
                return shade_ui_flash(u, v, self.unit_per_px, self.dancer_center, self.ui_on);
            }
            _ => {}
        }
        if let Some([cx, cy]) = self.disc {
            let r2 = (u - cx).powi(2) + (v - cy).powi(2);
            if r2 < self.disc_radius * self.disc_radius {
                // Textured disc so its motion is visible to the clamp.
                let s = (((u - cx) / self.unit_per_px * 0.7).sin() * 0.5 + 0.5) * 0.4;
                return [0.9, 0.35 + s, 0.25];
            }
        }
        wall(u / self.unit_per_px, -v / self.unit_per_px)
    }
}

/// Clip 1 stress scene in linear light: dark room with subtle blue vertical
/// accent + fast pale hand/fingers and black wrist cuff.
fn shade_dark_hand(u: f32, v: f32, unit_per_px: f32, hand: Option<[f32; 2]>) -> Rgb {
    // Subtle dark wall gradient + faint blue vertical strip on the right.
    let grad = 0.85 + 0.15 * (u * 2.5).sin() * (v * 3.0).cos();
    let mut rgb = [0.018 * grad, 0.019 * grad, 0.024 * grad];
    if (u - 0.32).abs() < 0.015 && v > -0.35 && v < 0.35 {
        rgb = [0.03, 0.09, 0.28];
    }
    let Some([hx, hy]) = hand else {
        return rgb;
    };
    let dx = (u - hx) / unit_per_px;
    let dy = (v - hy) / unit_per_px;
    // Black wrist strap over pale hand + white sleeve cuff below.
    let in_palm = dx.abs() < 26.0 && dy > -35.0 && dy < 18.0;
    let in_finger = (-24..=24)
        .step_by(12)
        .any(|fx| (dx - fx as f32).abs() < 4.2 && (18.0..48.0).contains(&dy));
    let in_thumb = (dx + 30.0).abs() < 5.0 && dy > -10.0 && dy < 20.0;
    let in_cuff = dx.abs() < 34.0 && dy <= -35.0 && dy > -75.0;
    let in_strap = dx.abs() < 27.0 && dy > -34.0 && dy < -18.0;
    if in_strap {
        [0.015, 0.015, 0.018]
    } else if in_cuff {
        [0.86, 0.86, 0.88]
    } else if in_palm || in_finger || in_thumb {
        [0.78, 0.72, 0.72]
    } else {
        rgb
    }
}

/// Clip 2 stress scene in linear light: dark brownish room, bouncing anime-like
/// foreground + red-haired background figure, and a flashing translucent UI panel.
fn shade_ui_flash(u: f32, v: f32, unit_per_px: f32, dancer: Option<[f32; 2]>, ui_on: bool) -> Rgb {
    let wall_grad = 0.8 + 0.2 * (u * 3.0 + v * 2.0).sin();
    let mut rgb = [0.018 * wall_grad, 0.016 * wall_grad, 0.018 * wall_grad];
    if let Some([ax, ay]) = dancer {
        let dx = (u - ax) / unit_per_px;
        let dy = (v - ay) / unit_per_px;
        // Background red figure (head + hair) behind foreground silhouette.
        if (dx - 8.0).hypot(dy - 26.0) < 34.0 {
            rgb = [0.68, 0.05, 0.04];
        }
        // Foreground white/pink anime outfit, hair, and sleeves.
        let in_torso = dx.abs() < 28.0 && dy > -45.0 && dy < 12.0;
        let in_head = dx.hypot(dy - 14.0) < 22.0;
        let in_skirt = dx.abs() < 38.0 + (-dy - 35.0).max(0.0) * 0.4 && dy <= -35.0 && dy > -72.0;
        if in_head {
            rgb = [0.85, 0.72, 0.76];
        } else if in_torso || in_skirt {
            rgb = [0.84, 0.80, 0.84];
        }
    }
    if ui_on {
        let px = u / unit_per_px;
        let py = v / unit_per_px;
        // Translucent dark-cyan panel with bright orange header and cyan button.
        if px > -55.0 && px < 85.0 && py > -65.0 && py < 55.0 {
            let panel = if py > 25.0 && py < 46.0 && px > -45.0 && px < 75.0 {
                [0.78, 0.36, 0.06]
            } else if py > -50.0 && py < -34.0 && px > 20.0 && px < 68.0 {
                [0.08, 0.65, 0.72]
            } else if px.rem_euclid(18.0) < 3.0 && py > -25.0 && py < 15.0 {
                [0.72, 0.78, 0.80]
            } else {
                [0.03, 0.14, 0.18]
            };
            let alpha = 0.85f32;
            rgb = [
                rgb[0] * (1.0 - alpha) + panel[0] * alpha,
                rgb[1] * (1.0 - alpha) + panel[1] * alpha,
                rgb[2] * (1.0 - alpha) + panel[2] * alpha,
            ];
        }
    }
    rgb
}

/// The wall in output-pixel units (`x` right, `y` down, origin at center).
fn wall(x: f32, y: f32) -> Rgb {
    let paper = [0.93, 0.91, 0.86];
    let ink = [0.08, 0.08, 0.12];
    // Glyph rows: sizes (glyph height in px) stacked from the top.
    const ROWS: [f32; 6] = [5.0, 7.0, 10.0, 14.0, 20.0, 28.0];
    let mut top = -230.0f32;
    for (row, h) in ROWS.iter().enumerate() {
        let gap = h * 0.6;
        if y >= top && y < top + h {
            let cell_w = h * 5.0 / 7.0 + h * 0.3;
            let cx = ((x + 1000.0) / cell_w).floor();
            let lx = (x + 1000.0) - cx * cell_w;
            let gx = (lx / (h / 7.0)).floor() as i32;
            let gy = ((y - top) / (h / 7.0)).floor() as i32;
            if (0..5).contains(&gx)
                && (0..7).contains(&gy)
                && glyph_bit(row as u32, cx as i32, gx, gy)
            {
                return ink;
            }
            return paper;
        }
        top += h + gap;
    }
    // Lower band: 1 px and 2 px lines, checker, diagonal fence.
    if (0.0..40.0).contains(&y) {
        let fx = x.rem_euclid(8.0);
        let w = if x < 0.0 { 1.0 } else { 2.0 };
        return if fx < w { ink } else { paper };
    }
    if (50.0..90.0).contains(&y) {
        let c = ((x / 2.0).floor() + (y / 2.0).floor()) as i32;
        return if c.rem_euclid(2) == 0 {
            ink
        } else {
            [0.85, 0.2, 0.2]
        };
    }
    if (100.0..160.0).contains(&y) {
        let fence = (x + y * 0.35).rem_euclid(6.0);
        return if fence < 1.4 { [0.1, 0.25, 0.6] } else { paper };
    }
    // Soft background with a colour gradient.
    let g = 0.55 + 0.25 * (x * 0.004).sin() * (y * 0.006).cos();
    [g * 0.7, g * 0.8, g]
}

/// Deterministic 5×7 "letters": a hashed bitmap with a frame-ish structure so
/// it reads like text strokes rather than noise.
fn glyph_bit(row: u32, cell: i32, gx: i32, gy: i32) -> bool {
    let mut h = (row as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ (cell as i64 as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    h ^= h >> 29;
    h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= h >> 32;
    if h.is_multiple_of(7) {
        return false; // a space
    }
    let vertical_l = gx == 0 && (h >> 3) & 1 == 1;
    let vertical_r = gx == 4 && (h >> 4) & 1 == 1;
    let vertical_m = gx == 2 && (h >> 5) & 1 == 1;
    let top = gy == 0 && (h >> 6) & 1 == 1;
    let mid = gy == 3 && (h >> 7) & 1 == 1;
    let bottom = gy == 6 && (h >> 8) & 1 == 1;
    let diag = (h >> 9) & 1 == 1 && (gx * 7 / 5 - gy).abs() == 0;
    vertical_l || vertical_r || vertical_m || top || mid || bottom || diag
}

/// Renders `k` seen with orientation `q`, box-filtering `aa × aa` samples
/// per pixel (`aa = 1` is an aliased game, more is in-game MSAA/SSAA).
pub fn render(world: &World, k: EyeIntrinsics, q: Quat, aa: u32) -> Image {
    let aa = aa.max(1);
    let n = (aa * aa) as f32;
    let m = q.matrix();
    let rows: Vec<Vec<Rgb>> = parallel_rows(k.height, |y| {
        (0..k.width)
            .map(|x| {
                let mut acc = [0.0f32; 3];
                for sy in 0..aa {
                    for sx in 0..aa {
                        let r = k.ray(
                            x as f32 + (sx as f32 + 0.5) / aa as f32,
                            y as f32 + (sy as f32 + 0.5) / aa as f32,
                        );
                        let d = [
                            m[0][0] * r[0] + m[0][1] * r[1] + m[0][2] * r[2],
                            m[1][0] * r[0] + m[1][1] * r[1] + m[1][2] * r[2],
                            m[2][0] * r[0] + m[2][1] * r[1] + m[2][2] * r[2],
                        ];
                        let c = world.shade(d);
                        for i in 0..3 {
                            acc[i] += c[i] / n;
                        }
                    }
                }
                acc
            })
            .collect()
    });
    Image::from_vec(k.width, k.height, rows.into_iter().flatten().collect()).expect("valid size")
}

/// Runs `f(row)` for every row on all cores, in order.
pub fn parallel_rows<T: Send>(height: usize, f: impl Fn(usize) -> T + Sync) -> Vec<T> {
    let threads = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(height.max(1));
    let chunk = height.div_ceil(threads);
    std::thread::scope(|s| {
        let handles: Vec<_> = (0..threads)
            .map(|t| {
                let f = &f;
                s.spawn(move || {
                    (t * chunk..((t + 1) * chunk).min(height))
                        .map(f)
                        .collect::<Vec<T>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().expect("render thread"))
            .collect()
    })
}

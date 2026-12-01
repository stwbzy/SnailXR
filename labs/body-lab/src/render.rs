//! PPM filmstrips: side and top view of the trackers every N seconds.
//!
//! Each cell is centred on the waist; floor ticks every 0.5 m are drawn in
//! world space, so walking shows as the ground sliding under the body.

use snail_body::math::Vec3;
use snail_body::{BodyFrame, BodyInput, Posture, TrackerRole};

const CELL_W: usize = 180;
const SIDE_H: usize = 260;
const TOP_H: usize = 180;
const CELL_H: usize = SIDE_H + TOP_H;
const PX_PER_M: f32 = 110.0;
const COLUMNS: usize = 8;

type Rgb = [u8; 3];
const BG: Rgb = [250, 250, 248];
const GRID: Rgb = [210, 210, 205];
const BONE: Rgb = [70, 70, 80];
const HEAD: Rgb = [40, 40, 40];
const HAND: Rgb = [120, 120, 120];
const PLANTED: Rgb = [30, 150, 60];
const AIRBORNE: Rgb = [220, 120, 20];
const SEPARATOR: Rgb = [160, 160, 160];

struct Canvas {
    w: usize,
    h: usize,
    px: Vec<u8>,
}

impl Canvas {
    fn new(w: usize, h: usize) -> Self {
        let mut px = Vec::with_capacity(w * h * 3);
        for _ in 0..w * h {
            px.extend_from_slice(&BG);
        }
        Self { w, h, px }
    }

    fn dot(&mut self, x: f32, y: f32, r: f32, c: Rgb) {
        let (x0, x1) = ((x - r).floor() as i64, (x + r).ceil() as i64);
        let (y0, y1) = ((y - r).floor() as i64, (y + r).ceil() as i64);
        for py in y0..=y1 {
            for px in x0..=x1 {
                if px < 0 || py < 0 || px as usize >= self.w || py as usize >= self.h {
                    continue;
                }
                let (dx, dy) = (px as f32 + 0.5 - x, py as f32 + 0.5 - y);
                if dx * dx + dy * dy <= r * r {
                    let i = (py as usize * self.w + px as usize) * 3;
                    self.px[i..i + 3].copy_from_slice(&c);
                }
            }
        }
    }

    fn line(&mut self, a: (f32, f32), b: (f32, f32), r: f32, c: Rgb) {
        let len = ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt();
        let n = (len / 0.7).ceil().max(1.0) as usize;
        for i in 0..=n {
            let t = i as f32 / n as f32;
            self.dot(a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t, r, c);
        }
    }

    fn rect(&mut self, x: usize, y: usize, w: usize, h: usize, c: Rgb) {
        for py in y..(y + h).min(self.h) {
            for px in x..(x + w).min(self.w) {
                let i = (py * self.w + px) * 3;
                self.px[i..i + 3].copy_from_slice(&c);
            }
        }
    }

    fn ppm(&self) -> Vec<u8> {
        let mut out = format!("P6\n{} {}\n255\n", self.w, self.h).into_bytes();
        out.extend_from_slice(&self.px);
        out
    }
}

/// One view of a cell: maps world points to pixels.
struct View {
    ox: usize,
    oy: usize,
    h: usize,
    centre: Vec3,
    floor_y: f32,
    top: bool,
}

impl View {
    fn map(&self, p: Vec3) -> (f32, f32) {
        let cx = self.ox as f32 + CELL_W as f32 * 0.5;
        if self.top {
            let cy = self.oy as f32 + self.h as f32 * 0.5;
            (
                cx + (p.x - self.centre.x) * PX_PER_M,
                cy + (p.z - self.centre.z) * PX_PER_M,
            )
        } else {
            // Side view from the right: forward (-Z) is to the right.
            let floor = (self.oy + self.h) as f32 - 12.0;
            (
                cx - (p.z - self.centre.z) * PX_PER_M,
                floor - (p.y - self.floor_y) * PX_PER_M,
            )
        }
    }
}

/// Filmstrip of frames every `every_s` seconds, assuming floor at `y = 0`.
pub fn filmstrip(inputs: &[BodyInput], frames: &[Option<BodyFrame>], every_s: f64) -> Vec<u8> {
    filmstrip_with_floor(inputs, frames, every_s, 0.0)
}

/// Filmstrip of frames every `every_s` seconds with an explicit calibrated `floor_y`.
pub fn filmstrip_with_floor(
    inputs: &[BodyInput],
    frames: &[Option<BodyFrame>],
    every_s: f64,
    floor_y: f32,
) -> Vec<u8> {
    let mut picks = Vec::new();
    let mut next = inputs.first().map_or(0.0, |i| i.time_s);
    for (i, input) in inputs.iter().enumerate() {
        if input.time_s + 1e-9 >= next {
            picks.push(i);
            next = input.time_s + every_s;
        }
    }
    let cols = COLUMNS.min(picks.len().max(1));
    let rows = picks.len().div_ceil(cols).max(1);
    let mut c = Canvas::new(cols * CELL_W, rows * CELL_H);
    for (k, &i) in picks.iter().enumerate() {
        let (ox, oy) = ((k % cols) * CELL_W, (k / cols) * CELL_H);
        draw_cell(&mut c, ox, oy, &inputs[i], frames[i].as_ref(), floor_y);
    }
    c.ppm()
}

fn draw_cell(
    c: &mut Canvas,
    ox: usize,
    oy: usize,
    input: &BodyInput,
    frame: Option<&BodyFrame>,
    floor_y: f32,
) {
    c.rect(ox, oy, 1, CELL_H, SEPARATOR);
    c.rect(ox, oy, CELL_W, 1, SEPARATOR);
    c.rect(ox, oy + SIDE_H, CELL_W, 1, GRID);
    let centre = frame
        .and_then(|f| f.tracker(TrackerRole::Waist))
        .map(|t| t.pose.position)
        .or_else(|| input.head.map(|h| h.position))
        .unwrap_or(Vec3::ZERO);
    let side = View {
        ox,
        oy,
        h: SIDE_H,
        centre,
        floor_y,
        top: false,
    };
    let top = View {
        ox,
        oy: oy + SIDE_H,
        h: TOP_H,
        centre,
        floor_y,
        top: true,
    };

    // Floor ticks every 0.5 m (world-fixed).
    for v in [&side, &top] {
        let base = (centre.z / 0.5).round() * 0.5;
        for k in -4..=4 {
            let z = base + k as f32 * 0.5;
            if v.top {
                let basex = (centre.x / 0.5).round() * 0.5;
                for j in -4..=4 {
                    let p = v.map(Vec3::new(basex + j as f32 * 0.5, floor_y, z));
                    c.dot(p.0, p.1, 1.2, GRID);
                }
            } else {
                let p = v.map(Vec3::new(0.0, floor_y, z));
                c.line((p.0, p.1), (p.0, p.1 + 5.0), 0.6, GRID);
            }
        }
        if !v.top {
            let a = v.map(Vec3::new(0.0, floor_y, centre.z + 1.0));
            let b = v.map(Vec3::new(0.0, floor_y, centre.z - 1.0));
            c.line(a, b, 0.6, GRID);
        }
    }

    let Some(f) = frame else {
        return;
    };
    let get = |r| f.tracker(r).map(|t| t.pose.position);
    let head = input.head.map(|h| h.position);
    let hands = [input.left_hand, input.right_hand].map(|h| h.map(|h| h.position));
    for v in [&side, &top] {
        let mut bone = |a: Option<Vec3>, b: Option<Vec3>| {
            if let (Some(a), Some(b)) = (a, b) {
                c.line(v.map(a), v.map(b), 1.6, BONE);
            }
        };
        let chest = get(TrackerRole::Chest).or(get(TrackerRole::Waist));
        bone(head, chest);
        bone(chest, get(TrackerRole::Waist));
        for (knee, foot) in [
            (TrackerRole::LeftKnee, TrackerRole::LeftFoot),
            (TrackerRole::RightKnee, TrackerRole::RightFoot),
        ] {
            let k = get(knee);
            if k.is_some() {
                bone(get(TrackerRole::Waist), k);
                bone(k, get(foot));
            } else {
                bone(get(TrackerRole::Waist), get(foot));
            }
        }
        for (i, elbow) in [TrackerRole::LeftElbow, TrackerRole::RightElbow]
            .into_iter()
            .enumerate()
        {
            if get(elbow).is_some() {
                bone(chest, get(elbow));
                bone(get(elbow), hands[i]);
            }
        }
        if let Some(h) = head {
            let p = v.map(h);
            c.dot(p.0, p.1, 6.0, HEAD);
        }
        for h in hands.iter().flatten() {
            let p = v.map(*h);
            c.dot(p.0, p.1, 3.0, HAND);
        }
        for t in &f.trackers {
            let p = v.map(t.pose.position);
            let color = match t.role {
                TrackerRole::LeftFoot | TrackerRole::RightFoot if t.planted => PLANTED,
                TrackerRole::LeftFoot | TrackerRole::RightFoot => AIRBORNE,
                _ => BONE,
            };
            c.dot(p.0, p.1, 3.5, color);
            if v.top {
                // Facing tick.
                let d = t.pose.rotation.forward().horizontal();
                let q = v.map(t.pose.position + d * 0.08);
                c.line(p, q, 1.0, color);
            }
        }
    }
    // Posture marker: a coloured bar at the top of the cell.
    let bar: Rgb = match f.posture.current {
        Posture::Standing => [90, 140, 220],
        Posture::Crouching => [220, 170, 40],
        Posture::Sitting => [150, 90, 200],
        Posture::Lying => [200, 70, 70],
    };
    c.rect(ox + 1, oy + 1, CELL_W - 1, 4, bar);
}

//! The parts of the «Wireframe» room that need no headset: which way the
//! walls run, where its flat surfaces are, and the bones of the hands as screen quads.

/// Two ends, in metres, in the tracking space.
pub(crate) type Segment = [[f32; 3]; 2];

/// Floats of a vertex: clip position, then across the line and its cover.
pub(crate) const VERTEX: usize = 6;

/// Joints of `XR_EXT_hand_tracking`, in its order.
pub(crate) const HAND_JOINTS: usize = 26;

/// One eye: orientation (xyzw), place, and the tangents of its left, right,
/// up and down angles.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Eye {
    pub(crate) turn: [f32; 4],
    pub(crate) at: [f32; 3],
    pub(crate) tans: [f32; 4],
}

/// Which way the walls run, from how the surfaces in sight face.
#[derive(Debug, Default)]
pub(crate) struct Walls {
    pub(crate) turn: f32,
    /// As `turn`, but still until it is clearly off: the squares hang from it.
    pub(crate) steady: f32,
    sum: [f32; 2],
    count: f32,
}

impl Walls {
    /// Adds horizontal parts (x, z) of surface normals. Four times the angle is
    /// the same for all four walls, so they agree instead of cancelling out.
    pub(crate) fn take(&mut self, normals: impl Iterator<Item = [f32; 2]>) {
        const KEEP: f32 = 0.98;
        self.sum = self.sum.map(|part| part * KEEP);
        self.count *= KEEP;
        for [x, z] in normals.filter(|[x, z]| x.hypot(*z) > 0.9) {
            let (sin, cos) = (4.0 * z.atan2(x)).sin_cos();
            self.sum = [self.sum[0] + cos, self.sum[1] + sin];
            self.count += 1.0;
        }
        if self.count > 100.0 && self.agreement() > 0.2 {
            // Of the four equal answers, the closest: walls must not swap tones.
            let quarter = std::f32::consts::FRAC_PI_2;
            let turn = self.sum[1].atan2(self.sum[0]) / 4.0;
            self.turn = turn + ((self.turn - turn) / quarter).round() * quarter;
            if (self.turn - self.steady).abs() > 0.5_f32.to_radians() {
                self.steady = self.turn;
            }
        }
    }

    /// From 0, facing anywhere, to 1, all square to each other.
    fn agreement(&self) -> f32 {
        self.sum[0].hypot(self.sum[1]) / self.count.max(1.0)
    }
}

/// As `middle` in `room_common.glsl`: the volume's corner to the floor under
/// its middle.
pub(crate) const MIDDLE: [f32; 3] = [3.2, 0.16, 3.2];

/// As `squared` in `room_common.glsl`.
pub(crate) fn squared([x, y, z]: [f32; 3], turn: f32) -> [f32; 3] {
    let (sin, cos) = turn.sin_cos();
    [x * cos + z * sin, y, z * cos - x * sin]
}

/// A point on a surface square to the room, in the room's own frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Spot {
    pub(crate) axis: usize,
    /// Along that axis.
    pub(crate) place: f32,
    /// Square metres it stands for.
    pub(crate) area: f32,
}

impl Spot {
    /// What the point `at` (0 to 1 across and down) of the map of `eye` met:
    /// one over its distance, then how the surface faces. `patch` is the share
    /// of the map it stands for.
    pub(crate) fn seen(
        [inv, nx, ny, nz]: [f32; 4],
        at: [f32; 2],
        patch: f32,
        eye: &Eye,
        origin: [f32; 3],
        walls: f32,
    ) -> Option<Self> {
        if inv.is_nan() || inv <= 0.0 {
            return None;
        }
        let [l, r, u, d] = eye.tans;
        let way = turn(eye.turn, [l + (r - l) * at[0], u + (d - u) * at[1], -1.0]);
        let world = [0, 1, 2].map(|i| eye.at[i] + way[i] / inv - origin[i] - MIDDLE[i]);
        let facing = squared([nx, ny, nz], walls);
        let axis = (0..3).find(|&axis| facing[axis].abs() > 0.94)?;
        let slant = (way[0] * nx + way[1] * ny + way[2] * nz).abs().max(0.2);
        Some(Self {
            axis,
            place: squared(world, walls)[axis],
            area: ((r - l) * (u - d)).abs() * patch / (inv * inv * slant),
        })
    }
}

#[derive(Clone, Copy, Debug)]
struct Plane {
    axis: usize,
    place: f32,
    /// Looks it was seen in, and looks since the last one.
    looks: u32,
    unseen: u32,
}

/// The flat surfaces of the room: walls, floor, ceiling, furniture tops.
#[derive(Debug, Default)]
pub(crate) struct Planes {
    list: Vec<Plane>,
}

impl Planes {
    /// As in `room_common.glsl`.
    pub(crate) const MAX: usize = 16;
    /// Half the thickness a bumpy surface is measured with.
    const REACH: f32 = 0.06;
    const MIN_AREA: f32 = 0.2;
    /// Closer than this, two are one: lines would jump from one to the other.
    const APART: f32 = 0.13;
    /// Looks before a surface counts.
    const SURE: u32 = 3;

    /// One look at the room.
    pub(crate) fn take(&mut self, mut spots: Vec<Spot>) {
        for plane in &mut self.list {
            plane.unseen = plane.unseen.saturating_add(1);
            if let Some(place) = Self::gather(&mut spots, plane.axis, plane.place) {
                // Quick while new, then steady: the lines must not wander.
                let share = (1.0 / (plane.looks + 1) as f32).max(0.05);
                plane.place += (place - plane.place) * share;
                plane.looks = plane.looks.saturating_add(1);
                plane.unseen = 0;
            }
        }
        // Not seen again soon after it was first seen: it was nothing.
        self.list
            .retain(|plane| plane.looks >= Self::SURE || plane.unseen < 3);
        for axis in 0..3 {
            while let Some(around) = Self::densest(&spots, axis) {
                let Some(place) = Self::gather(&mut spots, axis, around) else {
                    break;
                };
                let near =
                    |plane: &Plane| plane.axis == axis && (plane.place - place).abs() < Self::APART;
                if self.list.iter().any(near) {
                    continue;
                }
                if self.list.len() == Self::MAX {
                    let longest = (0..Self::MAX).max_by_key(|&i| self.list[i].unseen);
                    match longest.filter(|&i| self.list[i].unseen > 0) {
                        Some(i) => self.list.swap_remove(i),
                        None => return,
                    };
                }
                self.list.push(Plane {
                    axis,
                    place,
                    looks: 1,
                    unseen: 0,
                });
            }
        }
    }

    /// Takes out the spots of a surface around `place`, and says where it is.
    fn gather(spots: &mut Vec<Spot>, axis: usize, place: f32) -> Option<f32> {
        let (mut area, mut sum) = (0.0, 0.0);
        spots.retain(|spot| {
            let on = spot.axis == axis && (spot.place - place).abs() < Self::REACH;
            if on {
                area += spot.area;
                sum += spot.area * spot.place;
            }
            !on
        });
        (area > Self::MIN_AREA).then(|| sum / area)
    }

    /// Where the most surface is, in steps of a third of the reach.
    fn densest(spots: &[Spot], axis: usize) -> Option<f32> {
        const STEP: f32 = Planes::REACH / 3.0;
        const HALF: i32 = 300;
        let mut areas = [0.0_f32; 2 * HALF as usize];
        for spot in spots.iter().filter(|spot| spot.axis == axis) {
            let at = (spot.place / STEP).floor() as i32 + HALF;
            if let Some(area) = usize::try_from(at).ok().and_then(|at| areas.get_mut(at)) {
                *area += spot.area;
            }
        }
        let (at, area) = areas
            .windows(6)
            .map(|near| near.iter().sum::<f32>())
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(&b.1))?;
        (area > Self::MIN_AREA).then(|| (at as i32 + 3 - HALF) as f32 * STEP)
    }

    /// Axis and place of each surface that was seen enough.
    pub(crate) fn sure(&self) -> impl Iterator<Item = [f32; 2]> + '_ {
        self.list
            .iter()
            .filter(|plane| plane.looks >= Self::SURE)
            .map(|plane| [plane.axis as f32, plane.place])
    }
}

/// The bones of one hand, from the wrist to each finger tip.
pub(crate) fn bones(joints: &[Option<[f32; 3]>; HAND_JOINTS]) -> Vec<Segment> {
    // First joint of each finger, then one past its tip; the wrist is joint 1.
    const FINGERS: [(usize, usize); 5] = [(2, 6), (6, 11), (11, 16), (16, 21), (21, 26)];
    FINGERS
        .into_iter()
        .flat_map(|(from, to)| {
            std::iter::once((1, from)).chain((from + 1..to).map(|at| (at - 1, at)))
        })
        .filter_map(|(a, b)| Some([joints[a]?, joints[b]?]))
        .collect()
}

/// The box with everything `eye` sees up to `reach` metres ahead: its lowest
/// and its highest corner.
pub(crate) fn in_sight(eye: &Eye, reach: f32) -> [[f32; 3]; 2] {
    let mut corners = [eye.at; 2];
    for x in &eye.tans[..2] {
        for y in &eye.tans[2..] {
            let way = turn(eye.turn, [x * reach, y * reach, -reach]);
            for i in 0..3 {
                corners[0][i] = corners[0][i].min(eye.at[i] + way[i]);
                corners[1][i] = corners[1][i].max(eye.at[i] + way[i]);
            }
        }
    }
    corners
}

pub(crate) fn turn(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let [x, y, z, w] = q;
    let t = [
        2.0 * (y * v[2] - z * v[1]),
        2.0 * (z * v[0] - x * v[2]),
        2.0 * (x * v[1] - y * v[0]),
    ];
    [
        v[0] + w * t[0] + y * t[2] - z * t[1],
        v[1] + w * t[1] + z * t[0] - x * t[2],
        v[2] + w * t[2] + x * t[1] - y * t[0],
    ]
}

/// A held controller: its handle, along the grip.
pub(crate) fn handle(at: [f32; 3], orientation: [f32; 4]) -> Segment {
    const HALF: f32 = 0.05;
    let along = turn(orientation, [0.0, 0.0, HALF]);
    [-1.0, 1.0].map(|side| [0, 1, 2].map(|i| at[i] + along[i] * side))
}

/// Adds two triangles per visible piece, as [`VERTEX`] describes. `pixel` is
/// half a pixel of the picture in clip units, across and down.
pub(crate) fn project(
    segments: &[Segment],
    cover: f32,
    eye: &Eye,
    pixel: [f32; 2],
    out: &mut Vec<f32>,
) {
    const NEAR: f32 = 0.1;
    let [l, r, u, d] = eye.tans;
    let [x, y, z, w] = eye.turn;
    let back = [-x, -y, -z, w];
    for ends in segments {
        let mut view = ends.map(|p| turn(back, [0, 1, 2].map(|i| p[i] - eye.at[i])));
        if view[0][2] > -NEAR && view[1][2] > -NEAR {
            continue;
        }
        for i in 0..2 {
            let (a, b) = (view[i], view[1 - i]);
            if a[2] > -NEAR {
                let part = (-NEAR - a[2]) / (b[2] - a[2]);
                view[i] = [0, 1, 2].map(|k| a[k] + (b[k] - a[k]) * part);
            }
        }
        // Screen position in -1..1, with y down as Vulkan has it.
        let screen = view.map(|v| {
            let w = -v[2];
            [
                (2.0 * v[0] / w - (r + l)) / (r - l),
                -(2.0 * v[1] / w - (u + d)) / (u - d),
                w,
            ]
        });
        let step = [
            (screen[1][0] - screen[0][0]) / pixel[0],
            (screen[1][1] - screen[0][1]) / pixel[1],
        ];
        let size = step[0].hypot(step[1]);
        if !size.is_finite() || size < 1e-3 {
            continue;
        }
        let side = [-step[1] / size * pixel[0], step[0] / size * pixel[1]];
        let corner = |end: usize, across: f32| {
            let [x, y, w] = screen[end];
            // About a centimetre wide, and never thinner than the screen shows.
            let pixels = (0.005 / w * 2.0 / (r - l) / pixel[0]).clamp(2.6, 14.0);
            [
                (x + side[0] * across * pixels) * w,
                (y + side[1] * across * pixels) * w,
                0.5 * w,
                w,
                across,
                cover,
            ]
        };
        for (end, across) in [
            (0, -1.0),
            (1, -1.0),
            (1, 1.0),
            (0, -1.0),
            (1, 1.0),
            (0, 1.0),
        ] {
            out.extend(corner(end, across));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EYE: Eye = Eye {
        turn: [0.0, 0.0, 0.0, 1.0],
        at: [0.0; 3],
        tans: [-1.0, 1.0, 1.0, -1.0],
    };

    fn room(turn: f32) -> Vec<[f32; 2]> {
        (0..400)
            .map(|i| {
                // Four walls with the sensor's bumps on them.
                let angle = turn
                    + (i % 4) as f32 * std::f32::consts::FRAC_PI_2
                    + ((i * 37 % 41) as f32 / 40.0 - 0.5) * 0.4;
                [angle.cos(), angle.sin()]
            })
            .collect()
    }

    #[test]
    fn the_box_in_sight_holds_all_that_is_seen() {
        // Turned 45 degrees to the right, standing aside.
        let half = std::f32::consts::FRAC_PI_8;
        let eye = Eye {
            turn: [0.0, -half.sin(), 0.0, half.cos()],
            at: [1.0, 1.5, 0.0],
            tans: [-1.0, 1.0, 1.0, -1.0],
        };
        let [low, high] = in_sight(&eye, 2.0);
        for x in [-1.0, -0.3, 0.0, 1.0] {
            for y in [-1.0, 0.0, 0.8] {
                for far in [0.0, 0.7, 2.0] {
                    let way = turn(eye.turn, [x * far, y * far, -far]);
                    for i in 0..3 {
                        let at = eye.at[i] + way[i];
                        assert!(low[i] - 1e-4 <= at && at <= high[i] + 1e-4);
                    }
                }
            }
        }
        // Nothing behind the back is taken in.
        assert!(
            (low[0] - 1.0).abs() < 1e-3 && high[2].abs() < 1e-3,
            "{low:?} {high:?}"
        );
    }

    #[test]
    fn finds_how_the_walls_run() {
        let mut walls = Walls::default();
        walls.take(room(0.5).into_iter());
        assert!((walls.turn - 0.5).abs() < 0.03, "{}", walls.turn);
        assert!(walls.agreement() > 0.8);
    }

    #[test]
    fn walls_keep_their_tones_past_45_degrees() {
        let mut turn = 0.69;
        for step in 0..20 {
            let real = 0.7 + step as f32 * 0.01;
            let mut walls = Walls {
                turn,
                ..Walls::default()
            };
            walls.take(room(real).into_iter());
            assert!((walls.turn - real).abs() < 0.03, "{} {real}", walls.turn);
            turn = walls.turn;
        }
    }

    #[test]
    fn without_enough_walls_nothing_turns() {
        let mut walls = Walls::default();
        walls.take(room(0.5).into_iter().take(20));
        assert_eq!(walls.turn, 0.0);
    }

    #[test]
    fn the_squares_do_not_follow_small_changes() {
        let mut walls = Walls::default();
        walls.take(room(0.5).into_iter());
        let steady = walls.steady;
        assert_eq!(steady, walls.turn);
        walls.turn += 0.004;
        walls.take(std::iter::empty());
        assert_eq!(walls.steady, steady);
    }

    /// A bumpy surface, 1 m² in 100 spots.
    fn bumpy(axis: usize, place: f32) -> impl Iterator<Item = Spot> {
        (0..100).map(move |i| Spot {
            axis,
            place: place + ((i * 37 % 41) as f32 / 40.0 - 0.5) * 0.06,
            area: 0.01,
        })
    }

    #[test]
    fn finds_flat_surfaces_under_the_bumps_and_keeps_them() {
        let mut planes = Planes::default();
        for look in 0..4 {
            assert_eq!(planes.sure().count(), if look < 3 { 0 } else { 3 });
            // Floor, desk and a wall; a small thing is no surface.
            let small = bumpy(2, 1.0).take(10);
            planes.take(
                bumpy(1, 0.0)
                    .chain(bumpy(1, 0.72))
                    .chain(bumpy(0, -1.9))
                    .chain(small)
                    .collect(),
            );
        }
        let mut seen: Vec<_> = planes.sure().collect();
        seen.sort_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
        for (seen, real) in seen.iter().zip([[0.0, -1.9], [1.0, 0.0], [1.0, 0.72]]) {
            assert_eq!(seen[0], real[0]);
            assert!((seen[1] - real[1]).abs() < 0.01, "{seen:?} {real:?}");
        }
        // Looking elsewhere does not lose them.
        for _ in 0..50 {
            planes.take(Vec::new());
        }
        assert_eq!(planes.sure().count(), 3);
    }

    #[test]
    fn what_barely_stands_out_of_a_wall_is_no_other_wall() {
        let mut planes = Planes::default();
        for _ in 0..4 {
            planes.take(
                (0..2)
                    .flat_map(|_| bumpy(0, 0.0))
                    .chain(bumpy(0, 0.11))
                    .chain(bumpy(0, 0.3))
                    .collect(),
            );
        }
        assert_eq!(planes.sure().count(), 2);
    }

    #[test]
    fn never_more_surfaces_than_the_shader_holds() {
        let mut planes = Planes::default();
        for _ in 0..5 {
            planes.take(
                (0..30)
                    .flat_map(|i| bumpy(2, i as f32 * 0.2 - 3.0))
                    .collect(),
            );
        }
        assert!(planes.sure().count() <= Planes::MAX);
    }

    #[test]
    fn a_spot_is_where_the_eye_met_it() {
        // Straight ahead, a wall 2 m away that faces the eye.
        let spot = |walls| {
            Spot::seen(
                [0.5, 0.0, 0.0, 1.0],
                [0.5; 2],
                0.01,
                &EYE,
                [-3.2, -0.16, -3.2],
                walls,
            )
        };
        let seen = spot(0.0).unwrap();
        assert_eq!(seen.axis, 2);
        assert!((seen.place + 2.0).abs() < 1e-5 && (seen.area - 0.16).abs() < 1e-5);
        assert_eq!(spot(std::f32::consts::FRAC_PI_2).unwrap().axis, 0);
        assert!(spot(0.7).is_none());
    }

    #[test]
    fn places_points_where_the_eye_sees_them() {
        let mut out = Vec::new();
        // At 2 m, 1 m right and 1 m up: half way to the right and top edges.
        let line = [[1.0, 1.0, -2.0], [1.0, -1.0, -2.0]];
        project(&[line], 1.0, &EYE, [0.001; 2], &mut out);
        assert_eq!(out.len(), 6 * VERTEX);
        let middle = |i: usize, j: usize, k: usize| {
            (out[i * VERTEX + k] + out[j * VERTEX + k]) / 2.0 / out[i * VERTEX + 3]
        };
        assert!((middle(0, 5, 0) - 0.5).abs() < 1e-4);
        assert!((middle(0, 5, 1) + 0.5).abs() < 1e-4);
        assert!((middle(1, 2, 1) - 0.5).abs() < 1e-4);
    }

    #[test]
    fn cuts_what_is_behind() {
        let mut out = Vec::new();
        let behind = [[0.0, 0.0, 1.0], [0.0, 0.0, 2.0]];
        project(&[behind], 1.0, &EYE, [0.001; 2], &mut out);
        assert!(out.is_empty());
        let through = [[0.5, 0.0, 1.0], [0.5, 0.0, -2.0]];
        project(&[through], 1.0, &EYE, [0.001; 2], &mut out);
        assert!(out
            .chunks(VERTEX)
            .all(|v| v[3] >= 0.0999 && v.iter().all(|x| x.is_finite())));
    }

    #[test]
    fn a_handle_follows_the_grip() {
        let level = handle([1.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(level, [[1.0, 1.0, -0.05], [1.0, 1.0, 0.05]]);
        // A quarter turn around the vertical.
        let half = std::f32::consts::FRAC_PI_4;
        let turned = handle([0.0; 3], [0.0, half.sin(), 0.0, half.cos()]);
        assert!((turned[1][0] - 0.05).abs() < 1e-6 && turned[1][2].abs() < 1e-6);
    }

    #[test]
    fn a_hand_has_every_bone_whose_ends_are_known() {
        let mut joints = [Some([0.0; 3]); HAND_JOINTS];
        // Five fingers from the wrist: four bones for the thumb, five others.
        assert_eq!(bones(&joints).len(), 24);
        // Without the tip of the index finger, one less.
        joints[10] = None;
        assert_eq!(bones(&joints).len(), 23);
        assert!(bones(&[None; HAND_JOINTS]).is_empty());
    }
}

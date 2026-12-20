//! The straight edges of the «Wireframe» room: where a desk, a shelf or a door
//! ends. They are found in space and kept, so they are drawn as straight lines
//! that stay put, whatever bumps the sensor measures along them.

use std::collections::HashMap;

use crate::room_tones::{squared, turn, Eye, Segment, MIDDLE};

/// Side of the map of distances, half of what `room_cast.comp` draws.
pub(crate) const MAP_SIDE: usize = 200;

/// Pieces a line is cut in, one bit each, and their length in metres.
const PIECES: usize = 128;
const PIECE: f32 = 0.05;
/// Thickness of the bundles in which points are gathered.
const BUNDLE: f32 = 0.03;
/// Half the thickness a bumpy edge is measured with.
const REACH: f32 = 0.055;
/// Pieces in a row that make a line: 35 cm.
const MIN_RUN: u32 = 7;
/// Looks that agree before a piece shows, and the most that are remembered.
const SURE: u8 = 3;
const MOST: u8 = 8;
/// Two lines that almost meet do meet.
const CORNER: f32 = 0.13;

/// The map of one eye: one over the distance of what each point met, or 0.
pub(crate) struct Map<'a> {
    pub(crate) inv: &'a [f32],
    pub(crate) eye: Eye,
    /// Low corner of the volume, and which way the walls run.
    pub(crate) origin: [f32; 3],
    pub(crate) walls: f32,
}

impl Map<'_> {
    fn at(&self, x: usize, y: usize) -> f32 {
        self.inv[y * MAP_SIDE + x]
    }

    /// The place in the room's own frame, `x` and `y` in points of the map,
    /// each the first of the two of `room_cast.comp` it stands for.
    fn place(&self, x: f32, y: f32, inv: f32) -> [f32; 3] {
        let [l, r, u, d] = self.eye.tans;
        let side = MAP_SIDE as f32;
        let way = turn(
            self.eye.turn,
            [
                l + (r - l) * (x + 0.25) / side,
                u + (d - u) * (y + 0.25) / side,
                -1.0,
            ],
        );
        let world = [0, 1, 2].map(|i| self.eye.at[i] + way[i] / inv - self.origin[i] - MIDDLE[i]);
        squared(world, self.walls)
    }

    /// Where things end with something further behind them.
    fn edges(&self) -> Vec<[f32; 3]> {
        // As `outline` in `room_tones.frag`.
        const JUMP: f32 = 0.07;
        let mut found = Vec::new();
        for y in 1..MAP_SIDE - 1 {
            for x in 1..MAP_SIDE - 1 {
                let here = self.at(x, y);
                let next = [
                    self.at(x - 1, y),
                    self.at(x + 1, y),
                    self.at(x, y - 1),
                    self.at(x, y + 1),
                ];
                if here <= 0.0 || next.iter().any(|&inv| inv <= 0.0) {
                    continue;
                }
                let drop = |a: f32, b: f32| (2.0 * here - a - b) / here;
                let (across, down) = (drop(next[0], next[1]), drop(next[2], next[3]));
                if across.max(down) < JUMP {
                    continue;
                }
                // The edge is between this point and the far one.
                let towards = |a: f32, b: f32| if a < b { -0.5 } else { 0.5 };
                let (dx, dy) = if across > down {
                    (towards(next[0], next[1]), 0.0)
                } else {
                    (0.0, towards(next[2], next[3]))
                };
                found.push(self.place(x as f32 + dx, y as f32 + dy, here));
            }
        }
        found
    }

    /// The eye sees past this place: nothing is there any more.
    fn empty(&self, place: [f32; 3]) -> bool {
        let world = released(place, self.walls);
        let from = [0, 1, 2].map(|i| world[i] + self.origin[i] + MIDDLE[i] - self.eye.at[i]);
        let [x, y, z, w] = self.eye.turn;
        let view = turn([-x, -y, -z, w], from);
        let far = -view[2];
        if far < 0.2 {
            return false;
        }
        let [l, r, u, d] = self.eye.tans;
        let side = MAP_SIDE as f32;
        let x = (view[0] / far - l) / (r - l) * side;
        let y = (view[1] / far - u) / (d - u) * side;
        let inside = 3.0..side - 3.0;
        if !inside.contains(&x) || !inside.contains(&y) {
            return false;
        }
        let (x, y) = (x as usize, y as usize);
        let past = 1.0 / (far + 0.15);
        (y - 2..=y + 2).all(|y| {
            (x - 2..=x + 2).all(|x| {
                let inv = self.at(x, y);
                inv > 0.0 && inv < past
            })
        })
    }
}

/// The opposite of `squared`.
fn released([x, y, z]: [f32; 3], walls: f32) -> [f32; 3] {
    let (sin, cos) = walls.sin_cos();
    [x * cos - z * sin, y, z * cos + x * sin]
}

/// The axes a line along `axis` does not run along.
fn others(axis: usize) -> [usize; 2] {
    [[1, 2], [0, 2], [0, 1]][axis]
}

fn piece(along: f32) -> Option<usize> {
    let at = (along / PIECE).floor() + (PIECES / 2) as f32;
    (at >= 0.0 && at < PIECES as f32).then_some(at as usize)
}

fn piece_start(at: u32) -> f32 {
    (at as f32 - (PIECES / 2) as f32) * PIECE
}

/// First piece and one past the last of each run that is long enough. Gaps of
/// up to two pieces do not cut it.
fn runs(pieces: u128) -> Vec<[u32; 2]> {
    let wide = pieces | pieces << 1 | pieces >> 1;
    let mut left = pieces | (wide & (wide << 1) & (wide >> 1));
    let mut found = Vec::new();
    while left != 0 {
        let from = left.trailing_zeros();
        let size = (left >> from).trailing_ones();
        let run = if size == 128 {
            u128::MAX
        } else {
            ((1 << size) - 1) << from
        };
        left &= !run;
        // Mostly there, and not a few points with gaps.
        if size >= MIN_RUN && (pieces & run).count_ones() * 10 >= size * 7 {
            found.push([from, from + size]);
        }
    }
    found
}

/// Points that share a place across an axis.
#[derive(Clone, Copy, Default)]
struct Bundle {
    pieces: u128,
    sum: [f32; 2],
    count: f32,
}

impl Bundle {
    fn add(&mut self, other: &Self) {
        self.pieces |= other.pieces;
        self.sum = [self.sum[0] + other.sum[0], self.sum[1] + other.sum[1]];
        self.count += other.count;
    }

    fn place(&self) -> [f32; 2] {
        self.sum.map(|sum| sum / self.count.max(1.0))
    }
}

#[derive(Clone, Debug)]
struct Line {
    axis: usize,
    place: [f32; 2],
    looks: u32,
    /// Looks that agree on each piece.
    trust: [u8; PIECES],
    shown: u128,
}

impl Line {
    fn near(&self, axis: usize, place: [f32; 2], reach: f32) -> bool {
        self.axis == axis
            && (self.place[0] - place[0]).abs() < reach
            && (self.place[1] - place[1]).abs() < reach
    }

    fn point(&self, along: f32) -> [f32; 3] {
        let mut point = [along; 3];
        let [a, b] = others(self.axis);
        point[a] = self.place[0];
        point[b] = self.place[1];
        point
    }

    fn take(&mut self, seen: &Bundle, map: &Map<'_>) {
        if seen.pieces.count_ones() >= 4 {
            // Quick while new, then steady.
            let share = (1.0 / (self.looks + 1) as f32).max(0.05);
            let place = seen.place();
            for (mine, seen) in self.place.iter_mut().zip(place) {
                *mine += (seen - *mine) * share;
            }
            self.looks = self.looks.saturating_add(1);
        }
        for at in 0..PIECES {
            let bit = 1_u128 << at;
            let trust = self.trust[at];
            if seen.pieces & bit != 0 {
                self.trust[at] = (trust + 1).min(MOST);
            } else if trust > 0 && map.empty(self.point(piece_start(at as u32) + PIECE / 2.0)) {
                self.trust[at] = trust - 1;
            }
            if self.trust[at] >= SURE {
                self.shown |= bit;
            } else if self.trust[at] == 0 {
                self.shown &= !bit;
            }
        }
    }
}

/// The straight edges found so far.
#[derive(Debug, Default)]
pub(crate) struct Edges {
    list: Vec<Line>,
    walls: f32,
}

impl Edges {
    /// Lines drawn at most, as in `room_common.glsl`.
    pub(crate) const MAX: usize = 32;
    /// Lines followed at most: some are still doubtful.
    const FOLLOWED: usize = 48;

    /// One look at the room.
    pub(crate) fn take(&mut self, map: &Map<'_>) {
        if map.inv.len() != MAP_SIDE * MAP_SIDE {
            return;
        }
        if (self.walls - map.walls).abs() > 1.5_f32.to_radians() {
            self.list.clear();
            self.walls = map.walls;
        }
        let mut known = vec![Bundle::default(); self.list.len()];
        let mut bundles: HashMap<(usize, i32, i32), Bundle> = HashMap::new();
        for point in map.edges() {
            for axis in 0..3 {
                let Some(piece) = piece(point[axis]) else {
                    continue;
                };
                let place = others(axis).map(|other| point[other]);
                let one = Bundle {
                    pieces: 1 << piece,
                    sum: place,
                    count: 1.0,
                };
                let line = self.list.iter().position(|it| it.near(axis, place, REACH));
                if let Some(line) = line {
                    known[line].add(&one);
                } else {
                    let [a, b] = place.map(|at| (at / BUNDLE).floor() as i32);
                    bundles.entry((axis, a, b)).or_default().add(&one);
                }
            }
        }
        for (line, seen) in self.list.iter_mut().zip(&known) {
            line.take(seen, map);
        }
        self.list
            .retain(|line| line.trust.iter().any(|&trust| trust > 0));

        // New ones, the longest first.
        let mut fresh: Vec<(u32, usize, Bundle)> = bundles
            .iter()
            .filter(|(_, bundle)| bundle.pieces.count_ones() >= 3)
            .filter_map(|(&(axis, a, b), _)| {
                let mut whole = Bundle::default();
                for near in
                    (0..9).filter_map(|i| bundles.get(&(axis, a + i % 3 - 1, b + i / 3 - 1)))
                {
                    whole.add(near);
                }
                let size = runs(whole.pieces).iter().map(|[a, b]| b - a).sum();
                (size > 0).then_some((size, axis, whole))
            })
            .collect();
        fresh.sort_by(|a, b| b.0.cmp(&a.0).then(b.2.count.total_cmp(&a.2.count)));
        for (_, axis, seen) in fresh {
            if self.list.len() >= Self::FOLLOWED {
                break;
            }
            let place = seen.place();
            if self.list.iter().any(|it| it.near(axis, place, 2.0 * REACH)) {
                continue;
            }
            let mut line = Line {
                axis,
                place,
                looks: 0,
                trust: [0; PIECES],
                shown: 0,
            };
            line.take(&seen, map);
            self.list.push(line);
        }
    }

    /// The lines to draw, in the room's own frame, the longest first.
    pub(crate) fn segments(&self) -> Vec<Segment> {
        let mut found: Vec<(usize, Segment)> = self
            .list
            .iter()
            .flat_map(|line| {
                runs(line.shown)
                    .into_iter()
                    .map(|run| (line.axis, run.map(|at| line.point(piece_start(at)))))
            })
            .collect();
        let size = |(axis, [a, b]): &(usize, Segment)| b[*axis] - a[*axis];
        found.sort_by(|a, b| size(b).total_cmp(&size(a)));
        found.truncate(Self::MAX);
        let before = found.clone();
        for (axis, ends) in &mut found {
            for end in ends {
                let corner = before.iter().filter(|(other, _)| other != axis);
                let gap = |(other, [a, b]): &(usize, Segment)| {
                    let off = |i: usize| {
                        if i == *other {
                            (a[i] - end[i]).max(end[i] - b[i]).max(0.0)
                        } else {
                            (a[i] - end[i]).abs()
                        }
                    };
                    off(0).max(off(1)).max(off(2))
                };
                let nearest = corner
                    .map(|line| (gap(line), line.1[0][*axis]))
                    .min_by(|a, b| a.0.total_cmp(&b.0));
                if let Some((_, at)) = nearest.filter(|(gap, _)| *gap < CORNER) {
                    end[*axis] = at;
                }
            }
        }
        found.into_iter().map(|(_, ends)| ends).collect()
    }
}

/// From the room's own frame to the tracking space.
pub(crate) fn in_space(segment: Segment, origin: [f32; 3], walls: f32) -> Segment {
    segment.map(|point| {
        let world = released(point, walls);
        [0, 1, 2].map(|i| world[i] + origin[i] + MIDDLE[i])
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: [f32; 3] = [-3.2, -0.16, -3.2];
    const WALLS: f32 = 0.3;

    fn eye(x: f32) -> Eye {
        // Looking along the room, a little down.
        let half = -0.15_f32;
        Eye {
            turn: [half.sin(), 0.0, 0.0, half.cos()],
            at: [x, 1.3, 0.8],
            tans: [-1.0, 1.0, 1.0, -1.0],
        }
    }

    /// A desk top at 0.72 m in front of a wall, with bumps of 2 cm.
    fn look(x: f32, desk: bool) -> Vec<f32> {
        let empty = [];
        let map = Map {
            inv: &empty,
            eye: eye(x),
            origin: ORIGIN,
            walls: WALLS,
        };
        (0..MAP_SIDE * MAP_SIDE)
            .map(|i| {
                let (px, py) = ((i % MAP_SIDE) as f32, (i / MAP_SIDE) as f32);
                let from = map.place(px, py, f32::INFINITY);
                let to = map.place(px, py, 1.0);
                let way = [0, 1, 2].map(|k| to[k] - from[k]);
                let reach = |axis: usize, at: f32| {
                    let t = (at - from[axis]) / way[axis];
                    if t > 0.0 {
                        t
                    } else {
                        f32::MAX
                    }
                };
                let mut t = reach(1, 0.0).min(reach(2, -2.0));
                let top = reach(1, 0.72);
                let on = [0, 1, 2].map(|k| from[k] + way[k] * top);
                let bump = 0.02 * (on[0] * 23.0).sin();
                if desk && on[0].abs() < 0.6 && (-1.4..-0.6 + bump).contains(&on[2]) {
                    t = t.min(top);
                }
                1.0 / t
            })
            .collect()
    }

    fn take(edges: &mut Edges, x: f32, desk: bool) {
        edges.take(&Map {
            inv: &look(x, desk),
            eye: eye(x),
            origin: ORIGIN,
            walls: WALLS,
        });
    }

    #[test]
    fn a_bumpy_desk_has_straight_edges_that_stay_and_go_with_it() {
        let mut edges = Edges::default();
        take(&mut edges, 0.0, true);
        assert!(edges.segments().is_empty(), "one look is not enough");
        for i in 1..6 {
            take(&mut edges, i as f32 * 0.02, true);
        }
        let front = |edges: &Edges| {
            edges
                .segments()
                .into_iter()
                .find(|[a, b]| b[0] - a[0] > 1.0 && (a[2] + 0.6).abs() < 0.03)
        };
        let [a, b] = front(&edges).expect("the front of the desk");
        assert!((a[1] - 0.72).abs() < 0.02 && a[1] == b[1] && a[2] == b[2]);
        assert!((a[0] + 0.6).abs() < 0.08 && (b[0] - 0.6).abs() < 0.08);
        // Its sides start where the front ends.
        let sides = edges.segments();
        let side = sides.iter().find(|[p, q]| q[2] - p[2] > 0.5);
        let side = side.expect("a side of the desk");
        assert!(side[1][2] == a[2], "{side:?} {a:?}");

        // The desk is taken away.
        for _ in 0..10 {
            take(&mut edges, 0.0, false);
        }
        assert!(front(&edges).is_none());
    }

    #[test]
    fn turned_walls_start_again() {
        let mut edges = Edges::default();
        for _ in 0..4 {
            take(&mut edges, 0.0, true);
        }
        assert!(!edges.segments().is_empty());
        edges.take(&Map {
            inv: &vec![0.0; MAP_SIDE * MAP_SIDE],
            eye: eye(0.0),
            origin: ORIGIN,
            walls: WALLS + 0.1,
        });
        assert!(edges.segments().is_empty());
    }

    #[test]
    fn small_gaps_do_not_cut_a_run_and_short_ones_do_not_count() {
        assert_eq!(runs(0b1111_0011_1111), [[0, 12]]);
        assert!(runs(0b11_1111).is_empty());
        assert_eq!(runs(u128::MAX), [[0, 128]]);
        assert!(runs(0b1001_0010_0100_1001).is_empty());
    }

    #[test]
    fn the_way_back_to_the_tracking_space() {
        let point = [0.4, 1.0, -0.7];
        let room = squared([0, 1, 2].map(|i| point[i] - ORIGIN[i] - MIDDLE[i]), 0.5);
        let [back, _] = in_space([room; 2], ORIGIN, 0.5);
        assert!((0..3).all(|i| (back[i] - point[i]).abs() < 1e-6));
    }
}

//! Panels: menus, screens and boards that move as one flat piece.
//!
//! The motion search answers block by block, and on a dark panel with thin text many
//! blocks have little to say: drawn with their own vectors the text ripples and the
//! menu breaks. All of a panel moves by one projective map, so it is enough that most
//! blocks agree on it: the others follow, and nothing inside can bend.

use crate::depth::DepthField;
use crate::field::{FieldShape, MotionField};
use crate::geometry::EyeIntrinsics;
use crate::hands::{both, Scene};
use crate::plane::Plane;

/// Fewest blocks of a panel in an eye.
const FEWEST: usize = 60;
/// How near its vector must be to the map for a block to agree, encoded pixels.
const NEAR_PX: f32 = 1.5;
/// Own motion below which a block already is where it should, encoded pixels.
const STILL_PX: f32 = 0.6;
/// Most panels kept in an eye.
pub(crate) const MOST_IN_EYE: usize = 2;
/// Contrast of a block with something to recognize, grey levels.
const DETAIL: f32 = 5.0;
/// Mean difference below which two blocks look the same, grey levels.
const ALIKE: f32 = 8.0;
/// Mean difference that says that something moved, grey levels.
const MOVED: f32 = 1.5;

/// Where a pixel was: a projective map between two pictures, around `center`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Map {
    pub(crate) h: [f32; 8],
    pub(crate) center: [f32; 2],
}

/// Pixels a unit of [`Map`] has, so that its terms are of about the same size.
const UNIT: f32 = 256.0;

impl Map {
    pub(crate) fn at(&self, at: [f32; 2]) -> [f32; 2] {
        let [x, y] = [0, 1].map(|c: usize| (at[c] - self.center[c]) / UNIT);
        let h = &self.h;
        let z = (1.0 + h[6] * x + h[7] * y).max(0.1);
        [
            at[0] + (h[0] + h[1] * x + h[2] * y) / z,
            at[1] + (h[3] + h[4] * x + h[5] * y) / z,
        ]
    }

    /// Least squares through `(from, to)`; affine unless `projective`.
    pub(crate) fn fit(pairs: &[([f32; 2], [f32; 2])], projective: bool) -> Option<Self> {
        if pairs.len() < 6 {
            return None;
        }
        let n = pairs.len() as f32;
        let center = [0, 1].map(|c: usize| pairs.iter().map(|(from, _)| from[c]).sum::<f32>() / n);
        let mut m = [[0f64; 9]; 8];
        for (from, to) in pairs {
            let [x, y] = [0, 1].map(|c: usize| (from[c] - center[c]) / UNIT);
            let [u, v] = [to[0] - from[0], to[1] - from[1]];
            for row in [
                [1.0, x, y, 0.0, 0.0, 0.0, -u * x, -u * y, u],
                [0.0, 0.0, 0.0, 1.0, x, y, -v * x, -v * y, v],
            ] {
                for i in 0..8 {
                    for j in 0..9 {
                        m[i][j] += f64::from(row[i]) * f64::from(row[j]);
                    }
                }
            }
        }
        // A perspective that the blocks do not clearly ask for is none.
        let weight = if projective { 0.5 } else { 1e12 };
        for (i, row) in m.iter_mut().enumerate() {
            row[i] += if i < 6 { 1e-4 } else { weight };
        }
        let h = solve(m)?.map(|v| v as f32);
        Some(Self { h, center })
    }
}

/// Solves `N` equations, right side last.
pub(crate) fn solve<const N: usize, const M: usize>(mut m: [[f64; M]; N]) -> Option<[f64; N]> {
    for i in 0..N {
        let best = (i..N).max_by(|&a, &b| m[a][i].abs().total_cmp(&m[b][i].abs()))?;
        m.swap(i, best);
        if m[i][i].abs() < 1e-12 {
            return None;
        }
        let above = m[i];
        for row in m.iter_mut().skip(i + 1) {
            let f = row[i] / above[i];
            for (a, b) in row.iter_mut().zip(above).skip(i) {
                *a -= f * b;
            }
        }
    }
    let mut out = [0.0; N];
    for i in (0..N).rev() {
        let known: f64 = (i + 1..N).map(|j| m[i][j] * out[j]).sum();
        out[i] = (m[i][N] - known) / m[i][i];
    }
    out.iter().all(|v| v.is_finite()).then_some(out)
}

/// A panel as one eye sees it.
#[derive(Clone, Debug)]
pub(crate) struct Panel {
    pub(crate) eye: usize,
    /// Undistorted pixel of the frame before from one of this one.
    pub(crate) map: Map,
    /// Its blocks, in field order.
    pub(crate) blocks: Vec<usize>,
}

/// A block that says how it moved.
struct Seen {
    index: usize,
    cell: [i32; 2],
    at: [f32; 2],
    was: [f32; 2],
}

/// A block with something to recognize.
struct Mark {
    index: usize,
    at: [f32; 2],
    /// Undistorted.
    seen: [f32; 2],
    /// Mismatch if nothing had moved it.
    still: f32,
    /// Contrast.
    detail: f32,
    /// What it shows.
    shows: [f32; SIDE * SIDE],
}

/// Most maps tried in an eye: there is little time.
const TRIES: usize = 5;
/// Blocks looked at in each step from afar, and in the last one, which decides where the
/// corners go.
const LOOKS: usize = 120;
const LAST_LOOKS: usize = 200;
/// Side of what is compared around a block, in the pixels of its level.
const SIDE: usize = 8;

/// The panels that move: the `last` ones of each eye (how they moved and their blocks),
/// what the `guesses` say and what the vectors of `field` do.
pub(crate) fn find(
    scene: &Scene<'_>,
    field: &MotionField,
    depth: &DepthField,
    last: &[Vec<(Map, Vec<usize>)>; 2],
    guesses: &[Vec<Map>; 2],
) -> Vec<Panel> {
    let shape = field.shape();
    if shape != scene.shape || shape != depth.shape() || shape.eyes() != 2 {
        return Vec::new();
    }
    let [mut left, right] = both(|eye| in_eye(scene, field, depth, eye, &last[eye], &guesses[eye]));
    left.extend(right);
    left
}

fn in_eye(
    scene: &Scene<'_>,
    field: &MotionField,
    depth: &DepthField,
    eye: usize,
    last: &[(Map, Vec<usize>)],
    guesses: &[Map],
) -> Vec<Panel> {
    let shape = field.shape();
    let (gw, gh) = (usize::from(shape.grid_w()), usize::from(shape.grid_h()));
    let marks: Vec<Mark> = (0..shape.blocks_per_eye())
        .filter_map(|i| {
            let index = shape.index(eye, i % gw, i / gw);
            let at = scene.center(index);
            let shows = scene.around(&scene.current.levels[0][eye], at, 2.0);
            let detail = contrast(&shows);
            if detail < DETAIL {
                return None;
            }
            let seen = scene.linear(eye, at);
            let was = scene.still[eye].at(seen, depth.inverse()[index].max(0.01))?;
            let still = scene.off(eye, &shows, scene.encoded(eye, was));
            Some(Mark {
                index,
                at,
                seen,
                still,
                detail,
                shows,
            })
        })
        .collect();
    if marks.len() < FEWEST {
        return Vec::new();
    }
    let mut free: Vec<Seen> = marks
        .iter()
        .filter_map(|m| {
            let i = m.index % shape.blocks_per_eye();
            let own = field.effective_px(eye, i % gw, i / gw);
            if field.confidence()[m.index] == 0 || own[0].hypot(own[1]) < STILL_PX {
                return None;
            }
            let (at, was) = whole(scene, depth, eye, m.index, own)?;
            Some(Seen {
                index: m.index,
                cell: [(i % gw) as i32, (i / gw) as i32],
                at,
                was,
            })
        })
        .collect();
    let limit = NEAR_PX / scene.per_input;
    let mut taken = vec![false; shape.blocks()];
    let mut out: Vec<Panel> = Vec::new();
    let follow = |map: Map, had: Option<&[bool]>, taken: &[bool]| {
        let (map, agree) = settle(scene, eye, &marks, map, had, taken)?;
        let blocks = body(scene, depth, eye, &marks, &map, &agree, taken);
        (blocks.len() >= FEWEST).then_some(Panel { eye, map, blocks })
    };
    // What was there goes on as it went, unless it is no longer so.
    for (map, blocks) in last {
        let size = |panel: &Option<Panel>| panel.as_ref().map_or(0, |p| p.blocks.len());
        let mut had = vec![false; shape.blocks()];
        blocks.iter().for_each(|&b| had[b] = true);
        let mut found = follow(*map, Some(&had), &taken);
        if 2 * size(&found) < blocks.len() {
            let jumped = jump(scene, eye, &marks, map, &had);
            let other = jumped.and_then(|map| follow(map, Some(&had), &taken));
            if size(&other) > size(&found) {
                found = other;
            }
        }
        if let Some(panel) = found {
            panel.blocks.iter().for_each(|&b| taken[b] = true);
            out.push(panel);
        }
    }
    free.retain(|s| !taken[s.index]);
    let mut guesses = guesses.iter();
    for _ in 0..TRIES {
        if out.len() >= MOST_IN_EYE {
            break;
        }
        let guess = match guesses.next() {
            Some(map) => *map,
            None => {
                let Some((map, agree)) = biggest(&free, [gw, gh], limit) else {
                    break;
                };
                // Whatever it is, do not find it again.
                let mut found = vec![false; shape.blocks()];
                agree.iter().for_each(|&i| found[i] = true);
                free.retain(|s| !found[s.index]);
                map
            }
        };
        if let Some(panel) = follow(guess, None, &taken) {
            panel.blocks.iter().for_each(|&b| taken[b] = true);
            free.retain(|s| !taken[s.index]);
            out.push(panel);
        }
    }
    out
}

/// `map` moved to where the picture says that the blocks it `had`, which it mostly still
/// covers, were, however far: a menu in a hand that starts or stops at once.
fn jump(scene: &Scene<'_>, eye: usize, marks: &[Mark], map: &Map, had: &[bool]) -> Option<Map> {
    const LEVEL: usize = 2;
    const FAR: usize = 12;
    const WAYS: usize = 2 * FAR + 1;
    const WIDE: usize = SIDE + 2 * FAR;
    const FEW: usize = 90;
    let own: Vec<&Mark> = marks.iter().filter(|m| had[m.index]).collect();
    if own.len() < FEWEST {
        return None;
    }
    let scale = (2usize << LEVEL) as f32;
    let now = &scene.current.levels[LEVEL][eye];
    let before = &scene.previous.levels[LEVEL][eye];
    let mut costs = vec![0f32; WAYS * WAYS];
    for m in own.iter().step_by(own.len() / FEW + 1) {
        let shows = scene.around(now, m.at, scale);
        let says = scene.encoded(eye, map.at(m.seen));
        let corner = says.map(|c| c / scale - 0.5 - (SIDE as f32 - 1.0) / 2.0 - FAR as f32);
        let wide: [f32; WIDE * WIDE] = square(before, corner);
        for (way, cost) in costs.iter_mut().enumerate() {
            let (x, y) = (way % WAYS, way / WAYS);
            let rows = (0..SIDE).step_by(2);
            let sum: f32 = rows
                .map(|row| {
                    let was = &wide[(y + row) * WIDE + x..][..SIDE];
                    apart(was, &shows[row * SIDE..][..SIDE])
                })
                .sum();
            // What changed or left says nothing.
            *cost += (2.0 * sum / SIDE as f32).min(2.0 * ALIKE);
        }
    }
    let best = (0..costs.len()).min_by(|&a, &b| costs[a].total_cmp(&costs[b]))?;
    let mut to = *map;
    to.h[0] += (best % WAYS) as f32 * scale - FAR as f32 * scale;
    to.h[3] += (best / WAYS) as f32 * scale - FAR as f32 * scale;
    Some(to)
}

/// Whether the picture says that a block moved with `map` and not with the room.
fn goes(scene: &Scene<'_>, eye: usize, mark: &Mark, map: &Map) -> bool {
    if mark.still <= MOVED {
        return false;
    }
    let cost = scene.off(eye, &mark.shows, scene.encoded(eye, map.at(mark.seen)));
    // A strong edge half a pixel off differs more than a faint one that is not there.
    cost < ALIKE.max(0.5 * mark.detail) && cost + MOVED < mark.still && cost < 0.7 * mark.still
}

/// Follows `map` from afar to up close until it is where the picture says, and gives the
/// blocks that go with it. `had` are the ones it had before, if it is known.
fn settle(
    scene: &Scene<'_>,
    eye: usize,
    marks: &[Mark],
    mut map: Map,
    had: Option<&[bool]>,
    taken: &[bool],
) -> Option<(Map, Vec<usize>)> {
    let shape = scene.shape;
    let gw = usize::from(shape.grid_w());
    let first = shape.index(eye, 0, 0);
    for (round, level) in [2, 1, 0, 0].into_iter().enumerate() {
        let scale = (2usize << level) as f32;
        let mine = |m: &&Mark| !taken[m.index] && had.is_none_or(|had| had[m.index]);
        let free: Vec<&Mark> = marks.iter().filter(mine).collect();
        let skip = free.len() / LOOKS + 1;
        // Where each one was, a few pixels around what the map says.
        let pairs: Vec<([f32; 2], [f32; 2])> = free
            .iter()
            .skip(round % skip)
            .step_by(skip)
            .filter(|m| m.still > MOVED)
            .filter_map(|m| {
                let says = scene.encoded(eye, map.at(m.seen));
                let was = scene.look_around(eye, level, m.at, says)?;
                Some((m.seen, scene.linear(eye, was)))
            })
            .collect();
        // What stays in the room agrees too, on something else: keep to the map.
        for wide in [3.0, 2.0, 1.2, 1.0] {
            let near = |(from, to): &([f32; 2], [f32; 2])| {
                let is = map.at(*from);
                (is[0] - to[0]).hypot(is[1] - to[1]) < wide * scale
            };
            let agree: Vec<_> = pairs.iter().copied().filter(near).collect();
            if agree.len() < 14 {
                return None;
            }
            map = Map::fit(&agree, agree.len() > 60 && level < 2)?;
        }
    }
    let mut group = Vec::new();
    for round in 0..2 {
        let mut on = vec![false; shape.blocks_per_eye()];
        for m in marks.iter().filter(|m| !taken[m.index]) {
            on[m.index - first] = goes(scene, eye, m, &map);
        }
        group = biggest_island(&on, gw);
        if group.len() < FEWEST / 2 {
            return None;
        }
        if round == 1 {
            break;
        }
        // Again with its own blocks only, up to its ends.
        let mut near = vec![false; on.len()];
        for &i in &group {
            let (x, y) = (i % gw, i / gw);
            for oy in y.saturating_sub(5)..(y + 6).min(on.len() / gw) {
                near[oy * gw + x.saturating_sub(5)..oy * gw + (x + 6).min(gw)].fill(true);
            }
        }
        let own: Vec<&Mark> = marks
            .iter()
            .filter(|m| near[m.index - first] && !taken[m.index] && m.still > MOVED)
            .collect();
        let pairs: Vec<_> = own
            .iter()
            .step_by(own.len() / LAST_LOOKS + 1)
            .filter_map(|m| {
                let says = scene.encoded(eye, map.at(m.seen));
                let was = scene.look_around(eye, 0, m.at, says)?;
                Some((m.seen, scene.linear(eye, was)))
            })
            .collect();
        for wide in [5.0, 3.0, 1.5, 1.0] {
            let agree: Vec<_> = pairs
                .iter()
                .copied()
                .filter(|(from, to)| {
                    let is = map.at(*from);
                    (is[0] - to[0]).hypot(is[1] - to[1]) < wide
                })
                .collect();
            map = Map::fit(&agree, agree.len() > 40)?;
        }
    }
    Some((map, group.iter().map(|i| i + first).collect()))
}

/// The most blocks in `on` with gaps of up to three between them.
fn biggest_island(on: &[bool], gw: usize) -> Vec<usize> {
    let gh = on.len() / gw;
    let mut left = on.to_vec();
    let mut best = Vec::new();
    for start in 0..on.len() {
        if !left[start] {
            continue;
        }
        left[start] = false;
        let mut group = vec![start];
        let mut next = 0;
        while let Some(&i) = group.get(next) {
            next += 1;
            let (x, y) = (i % gw, i / gw);
            for oy in y.saturating_sub(4)..(y + 5).min(gh) {
                for ox in x.saturating_sub(4)..(x + 5).min(gw) {
                    if std::mem::take(&mut left[oy * gw + ox]) {
                        group.push(oy * gw + ox);
                    }
                }
            }
        }
        if group.len() > best.len() {
            best = group;
        }
    }
    best
}

/// Undistorted center of a block, and where it was if its own vector is right.
fn whole(
    scene: &Scene<'_>,
    depth: &DepthField,
    eye: usize,
    index: usize,
    own: [f32; 2],
) -> Option<([f32; 2], [f32; 2])> {
    let at = scene.center(index);
    let seen = scene.linear(eye, at);
    let before = if depth.attached()[index] {
        at
    } else {
        let still = scene.still[eye].at(seen, depth.inverse()[index].max(0.01))?;
        scene.encoded(eye, still)
    };
    let was = [0, 1].map(|c: usize| before[c] - own[c] / scene.per_input);
    Some((seen, scene.linear(eye, was)))
}

/// The map most blocks agree on, joined to each other, and which ones.
fn biggest(seen: &[Seen], grid: [usize; 2], limit: f32) -> Option<(Map, Vec<usize>)> {
    const REACH: i32 = 5;
    const APART: i32 = 6;
    let mut place = vec![usize::MAX; grid[0] * grid[1]];
    let cell = |c: [i32; 2]| {
        let inside = (0..2).all(|i| c[i] >= 0 && c[i] < grid[i] as i32);
        inside.then(|| c[1] as usize * grid[0] + c[0] as usize)
    };
    for (i, s) in seen.iter().enumerate() {
        place[cell(s.cell)?] = i;
    }
    let near = |map: &Map, s: &Seen, limit: f32| {
        let to = map.at(s.at);
        (to[0] - s.was[0]).hypot(to[1] - s.was[1]) < limit
    };
    let mut best: Option<(usize, Map)> = None;
    for y in (APART / 2..grid[1] as i32).step_by(APART as usize) {
        for x in (APART / 2..grid[0] as i32).step_by(APART as usize) {
            let mut around: Vec<usize> = Vec::new();
            for dy in -REACH..=REACH {
                for dx in -REACH..=REACH {
                    let i = cell([x + dx, y + dy]).map_or(usize::MAX, |c| place[c]);
                    if i != usize::MAX {
                        around.push(i);
                    }
                }
            }
            if around.len() < 20 {
                continue;
            }
            // From what is in the middle outwards: the wrong ones are anywhere.
            let middle = |c: usize| {
                let mut v: Vec<f32> = around
                    .iter()
                    .map(|&i| seen[i].was[c] - seen[i].at[c])
                    .collect();
                let half = v.len() / 2;
                *v.select_nth_unstable_by(half, f32::total_cmp).1
            };
            let shift = [middle(0), middle(1)];
            let mut map = Map {
                h: [shift[0], 0.0, 0.0, shift[1], 0.0, 0.0, 0.0, 0.0],
                center: [0.0; 2],
            };
            let mut held = 0;
            for wide in [6.0, 3.0, 1.5] {
                let pairs: Vec<_> = around
                    .iter()
                    .map(|&i| &seen[i])
                    .filter(|s| near(&map, s, wide * limit))
                    .map(|s| (s.at, s.was))
                    .collect();
                held = pairs.len();
                match Map::fit(&pairs, false) {
                    Some(next) if held * 2 >= around.len() => map = next,
                    _ => {
                        held = 0;
                        break;
                    }
                }
            }
            if held < 16 {
                continue;
            }
            let count = seen.iter().filter(|s| near(&map, s, 2.0 * limit)).count();
            if best.is_none_or(|(most, _)| count > most) {
                best = Some((count, map));
            }
        }
    }
    let (_, mut map) = best?;
    let mut joined = Vec::new();
    for round in 0..5 {
        let limit = if round < 2 { 2.0 * limit } else { limit };
        let agree: Vec<bool> = seen.iter().map(|s| near(&map, s, limit)).collect();
        joined = biggest_group(seen, &agree, &place, &cell);
        let pairs: Vec<_> = joined.iter().map(|&i| (seen[i].at, seen[i].was)).collect();
        map = Map::fit(&pairs, pairs.len() > 200)?;
    }
    (joined.len() >= FEWEST / 2).then(|| (map, joined.iter().map(|&i| seen[i].index).collect()))
}

/// The most blocks that `agree` with gaps of up to two between them.
fn biggest_group(
    seen: &[Seen],
    agree: &[bool],
    place: &[usize],
    cell: &impl Fn([i32; 2]) -> Option<usize>,
) -> Vec<usize> {
    let mut left = agree.to_vec();
    let mut best = Vec::new();
    for first in 0..seen.len() {
        if !left[first] {
            continue;
        }
        left[first] = false;
        let mut group = vec![first];
        let mut next = 0;
        while let Some(&i) = group.get(next) {
            next += 1;
            let [x, y] = seen[i].cell;
            for dy in -2..=2 {
                for dx in -2..=2 {
                    let other = cell([x + dx, y + dy]).map_or(usize::MAX, |c| place[c]);
                    if other != usize::MAX && left[other] {
                        left[other] = false;
                        group.push(other);
                    }
                }
            }
        }
        if group.len() > best.len() {
            best = group;
        }
    }
    best
}

/// All the blocks of the panel whose blocks `agree`: a flat board has no holes nor
/// bays, so everything between them and what goes on from there in its plane, but what
/// covers it from its edge.
fn body(
    scene: &Scene<'_>,
    depth: &DepthField,
    eye: usize,
    marks: &[Mark],
    map: &Map,
    agree: &[usize],
    taken: &[bool],
) -> Vec<usize> {
    let shape = scene.shape;
    let gw = usize::from(shape.grid_w());
    let first = shape.index(eye, 0, 0);
    let count = shape.blocks_per_eye();
    let Some(plane) = plane_of(scene, depth, agree) else {
        return Vec::new();
    };
    let on_plane = |index: usize, seen: [f32; 2]| {
        let is = inverse_at(&scene.now[eye].k, scene.ipd, plane, eye, seen);
        (depth.inverse()[index] - is).abs() < 0.12 * is + 0.02
    };
    // What is there but shows something else: a hand in front, the room behind. A
    // picture of the panel that changed is still in its plane.
    let mut other = vec![false; count];
    let mut more = vec![false; count];
    for m in marks {
        let i = m.index - first;
        let cost = scene.off(eye, &m.shows, scene.encoded(eye, map.at(m.seen)));
        let flat = on_plane(m.index, m.seen);
        let stays = m.still < ALIKE && m.still + MOVED < cost;
        let foreign = cost > (0.9 * m.detail).max(1.5 * ALIKE);
        other[i] = stays || foreign && !flat;
        more[i] = flat && !stays && m.still > MOVED && cost < m.still;
    }
    let mut group: Vec<bool> = vec![false; count];
    agree.iter().for_each(|&i| group[i - first] = true);
    // The ends, which the map explains worse.
    let mut next: Vec<usize> = (0..count).filter(|&i| group[i]).collect();
    while let Some(i) = next.pop() {
        for o in around(i, gw, count, 2) {
            if more[o] && !group[o] {
                group[o] = true;
                next.push(o);
            }
        }
    }
    let mut inside = vec![false; count];
    for i in hull_of((0..count).filter(|&i| group[i]), shape) {
        inside[i] = true;
    }
    let edge = |i: usize| {
        around(i, gw, count, 1).count() < 9 || around(i, gw, count, 1).any(|o| !inside[o])
    };
    let mut next: Vec<usize> = (0..count)
        .filter(|&i| inside[i] && other[i] && edge(i))
        .collect();
    while let Some(i) = next.pop() {
        if std::mem::take(&mut inside[i]) {
            next.extend(around(i, gw, count, 1).filter(|&o| inside[o] && other[o]));
        }
    }
    (0..count)
        .filter(|&i| inside[i] && !taken[first + i])
        .map(|i| first + i)
        .collect()
}

/// The blocks up to `reach` from `i` in a grid of `count`, and itself.
fn around(i: usize, gw: usize, count: usize, reach: usize) -> impl Iterator<Item = usize> {
    let (x, y) = (i % gw, i / gw);
    (y.saturating_sub(reach)..(y + reach + 1).min(count / gw)).flat_map(move |oy| {
        (x.saturating_sub(reach)..(x + reach + 1).min(gw)).map(move |ox| oy * gw + ox)
    })
}

/// Blocks of an eye inside the convex outline of `some` of them.
fn hull_of(some: impl Iterator<Item = usize>, shape: FieldShape) -> Vec<usize> {
    let (gw, gh) = (usize::from(shape.grid_w()), usize::from(shape.grid_h()));
    let mut points: Vec<[i32; 2]> = some.map(|i| [(i % gw) as i32, (i / gw) as i32]).collect();
    points.sort_unstable();
    points.dedup();
    if points.len() < 3 {
        return points
            .iter()
            .map(|p| p[1] as usize * gw + p[0] as usize)
            .collect();
    }
    let side = |a: [i32; 2], b: [i32; 2], p: [i32; 2]| {
        (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
    };
    let chain = |points: &mut dyn Iterator<Item = [i32; 2]>| {
        let mut out: Vec<[i32; 2]> = Vec::new();
        for p in points {
            while out.len() >= 2 && side(out[out.len() - 2], out[out.len() - 1], p) <= 0 {
                out.pop();
            }
            out.push(p);
        }
        out.pop();
        out
    };
    let mut outline = chain(&mut points.iter().copied());
    outline.extend(chain(&mut points.iter().rev().copied()));
    (0..gw * gh)
        .filter(|i| {
            let p = [(i % gw) as i32, (i / gw) as i32];
            (0..outline.len()).all(|k| side(outline[k], outline[(k + 1) % outline.len()], p) >= 0)
        })
        .collect()
}

/// The plane of some blocks, robustly: the points `p` with `plane · p = 1` in the axes of
/// the head.
pub(crate) fn plane_of(
    scene: &Scene<'_>,
    depth: &DepthField,
    blocks: &[usize],
) -> Option<[f32; 3]> {
    let shape = depth.shape();
    let rows: Vec<([f32; 3], f32)> = blocks
        .iter()
        .filter(|&&i| !depth.attached()[i])
        .map(|&i| {
            let eye = i / shape.blocks_per_eye();
            let [x, y] = scene.linear(eye, scene.center(i));
            let ray = scene.now[eye].k.ray(x, y);
            let inverse = depth.inverse()[i];
            // p = side + ray / inverse, so plane · (ray + side · inverse) = inverse.
            let side = scene.ipd * (eye as f32 - 0.5);
            ([ray[0] + side * inverse, ray[1], ray[2]], inverse)
        })
        .collect();
    if rows.len() < 12 {
        return None;
    }
    let mut v: Vec<f32> = rows.iter().map(|r| r.1).collect();
    let half = v.len() / 2;
    let middle = *v.select_nth_unstable_by(half, f32::total_cmp).1;
    let mut plane = [0.0, 0.0, -middle];
    for limit in [0.6, 0.4, 0.25, 0.15, 0.1] {
        let mut m = [[0f64; 4]; 3];
        for (row, inverse) in &rows {
            let off = row.iter().zip(&plane).map(|(a, b)| a * b).sum::<f32>() - inverse;
            let w = f64::from(1.0 / (1.0 + (off / (limit * middle)).powi(2)));
            let full = [row[0], row[1], row[2], *inverse].map(f64::from);
            for i in 0..3 {
                for j in 0..4 {
                    m[i][j] += w * full[i] * full[j];
                }
            }
        }
        plane = solve(m)?.map(|v| v as f32);
    }
    Some(plane)
}

impl Scene<'_> {
    /// What `plane`, of `scale` input pixels each, shows around `at`.
    fn around(&self, plane: &Plane, at: [f32; 2], scale: f32) -> [f32; SIDE * SIDE] {
        let half = (SIDE as f32 - 1.0) / 2.0;
        let corner = at.map(|c| c / scale - 0.5 - half);
        square(plane, corner)
    }

    /// Mean difference between what a block `shows` and what was around `was`, as
    /// encoded, in the frame before.
    fn off(&self, eye: usize, shows: &[f32; SIDE * SIDE], was: [f32; 2]) -> f32 {
        apart(shows, &self.around(&self.previous.levels[0][eye], was, 2.0))
    }

    /// Where the frame before showed what is around `at`, near `says`; `None` if it is
    /// not there or could be in several places.
    fn look_around(
        &self,
        eye: usize,
        level: usize,
        at: [f32; 2],
        says: [f32; 2],
    ) -> Option<[f32; 2]> {
        const REACH: usize = 3;
        const WAYS: usize = 2 * REACH + 1;
        let scale = (2usize << level) as f32;
        let now = self.around(&self.current.levels[level][eye], at, scale);
        let plane = &self.previous.levels[level][eye];
        let half = (SIDE as f32 - 1.0) / 2.0;
        let corner = says.map(|c| c / scale - 0.5 - half - REACH as f32);
        // Everything it may be compared with, once.
        const WIDE: usize = SIDE + 2 * REACH;
        let wide: [f32; WIDE * WIDE] = square(plane, corner);
        let mut costs = [f32::INFINITY; WAYS * WAYS];
        for (way, cost) in costs.iter_mut().enumerate() {
            let (x, y) = (way % WAYS, way / WAYS);
            let sum: f32 = (0..SIDE)
                .map(|row| {
                    let was = &wide[(y + row) * WIDE + x..][..SIDE];
                    let is = &now[row * SIDE..][..SIDE];
                    SIDE as f32 * apart(was, is)
                })
                .sum();
            *cost = sum / (SIDE * SIDE) as f32;
        }
        let best = (0..costs.len()).min_by(|&a, &b| costs[a].total_cmp(&costs[b]))?;
        let (x, y) = (best % WAYS, best / WAYS);
        if x == 0 || y == 0 || x + 1 == WAYS || y + 1 == WAYS || costs[best] > 1.5 * ALIKE {
            return None;
        }
        let rival = (0..costs.len())
            .filter(|w| (w % WAYS).abs_diff(x) > 1 || (w / WAYS).abs_diff(y) > 1)
            .map(|w| costs[w])
            .fold(f32::INFINITY, f32::min);
        if rival < 1.3 * costs[best] + 0.7 {
            return None;
        }
        // Between pixels, as two straight slopes.
        let part = |before: f32, after: f32| {
            let steep = (before - costs[best]).max(after - costs[best]).max(1e-3);
            (before - after) / (2.0 * steep)
        };
        let off = [
            x as f32 - REACH as f32 + part(costs[best - 1], costs[best + 1]),
            y as f32 - REACH as f32 + part(costs[best - WAYS], costs[best + WAYS]),
        ];
        Some([0, 1].map(|c: usize| says[c] + off[c] * scale))
    }
}

/// `N` pixels, by rows from `corner`, all as far between pixels.
fn square<const N: usize>(plane: &Plane, corner: [f32; 2]) -> [f32; N] {
    let side = N.isqrt();
    let (w, h) = (
        plane.view().width() as isize,
        plane.view().height() as isize,
    );
    let [x0, y0] = corner.map(f32::floor);
    let (fx, fy) = (corner[0] - x0, corner[1] - y0);
    let (x0, y0) = (x0 as isize, y0 as isize);
    let data = plane.data();
    let at =
        |x: isize, y: isize| f32::from(data[(y.clamp(0, h - 1) * w + x.clamp(0, w - 1)) as usize]);
    let mut out = [0.0; N];
    let reach = side as isize + 1;
    if x0 >= 0 && y0 >= 0 && x0 + reach <= w && y0 + reach <= h {
        // All inside: whole rows at once.
        let start = (y0 * w + x0) as usize;
        for (row, out) in out.chunks_exact_mut(side).enumerate() {
            let above = &data[start + row * w as usize..][..=side];
            let below = &data[start + (row + 1) * w as usize..][..=side];
            for (x, out) in out.iter_mut().enumerate() {
                let [a, c, b, d] = [above[x], above[x + 1], below[x], below[x + 1]].map(f32::from);
                let (left, right) = (a + (b - a) * fy, c + (d - c) * fy);
                *out = left + (right - left) * fx;
            }
        }
        return out;
    }
    for row in 0..side {
        let y = y0 + row as isize;
        let (mut a, mut b) = (at(x0, y), at(x0, y + 1));
        for column in 0..side {
            let x = x0 + column as isize + 1;
            let (c, d) = (at(x, y), at(x, y + 1));
            let (left, right) = (a + (b - a) * fy, c + (d - c) * fy);
            out[row * side + column] = left + (right - left) * fx;
            (a, b) = (c, d);
        }
    }
    out
}

/// Mean difference, by whole rows of [`SIDE`]: added one by one, no processor can do
/// several at a time.
fn apart(a: &[f32], b: &[f32]) -> f32 {
    let mut sums = [0f32; SIDE];
    for (a, b) in a.as_chunks::<SIDE>().0.iter().zip(b.as_chunks::<SIDE>().0) {
        for ((sum, a), b) in sums.iter_mut().zip(a).zip(b) {
            *sum += (a - b).abs();
        }
    }
    sums.iter().sum::<f32>() / a.len() as f32
}

/// How much a block varies.
fn contrast(shows: &[f32; SIDE * SIDE]) -> f32 {
    let n = shows.len() as f32;
    let total = |of: &dyn Fn(f32) -> f32| {
        let mut sums = [0f32; SIDE];
        for row in shows.as_chunks::<SIDE>().0 {
            sums.iter_mut().zip(row).for_each(|(s, v)| *s += of(*v));
        }
        sums.iter().sum::<f32>() / n
    };
    let mean = total(&|v| v);
    total(&|v| (v - mean).powi(2)).sqrt()
}

/// Inverse depth of `plane` at the undistorted pixel `at` of an eye, never far from
/// that of its `middle`.
pub(crate) fn inverse_at(
    k: &EyeIntrinsics,
    ipd_m: f32,
    plane: [f32; 3],
    eye: usize,
    at: [f32; 2],
) -> f32 {
    let ray = k.ray(at[0], at[1]);
    let side = ipd_m * (eye as f32 - 0.5);
    let along: f32 = ray.iter().zip(&plane).map(|(a, b)| a * b).sum();
    (along / (1.0 - side * plane[0]).max(0.1)).clamp(0.05, 12.0)
}

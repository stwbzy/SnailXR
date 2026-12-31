//! «Isla», the game launcher (`GAME_LAUNCHER_V1`): a low smoked-glass capsule
//! with the PC's last VR games that comes up each time the headset connects
//! to a PC showing its desktop, waits [`SHOWN_S`] and leaves.
//!
//! It stays put in the room and only glides back in front of the user once
//! they have looked away for a moment, never while a laser is on it.

use std::collections::HashMap;
use std::sync::Arc;

use snail_openxr_client::RigidPose;
use snail_protocol::{GameLaunchFailure, GameLaunchState, MAX_GAMES};
use snail_ui::vision;
use snail_ui::{Align, Canvas, Color, Fonts, Language, Point, Rect, TextId, TextStyle, Weight};

use super::geometry::{self, Vec3};
use super::toast::drawable_text;
use crate::games::{Game, GamesView};

// ------------------------------------------------------------------- Layout

/// Texture pixels per centimetre: a 192 px icon shrinks to exactly half.
const PX: f32 = 16.0;
/// Room for the shadow around the capsule.
const MARGIN_X: f32 = 16.0;
const MARGIN_Y: f32 = 17.0;
const CAPSULE_H: f32 = 8.4 * PX;
const ICON: f32 = 6.0 * PX;
/// Radius of the corners of an icon, as part of its side.
const CORNER: f32 = 1.9 / 6.0;
const ICON_PITCH: f32 = 7.0 * PX;
const ICON_LEFT: f32 = 1.7 * PX;
const CAPTION_W: f32 = 15.4 * PX;
const FAILED_W: f32 = 48.0 * PX;
const CLOSE_GAP: f32 = 1.2 * PX;
const CLOSE: f32 = 3.6 * PX;

pub(crate) const PANEL_WIDTH: u32 = 880;
pub(crate) const PANEL_HEIGHT: u32 = 168;

/// Capsule width for `games` icons and the caption.
fn capsule_width(games: usize) -> f32 {
    18.4 * PX + games as f32 * ICON_PITCH
}

/// Something the laser can press.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Button {
    /// The game at this place of the list; after a failure, its retry.
    Game(usize),
    Close,
}

fn capsule(face: &Face) -> Rect {
    let width = match face.state {
        FaceState::Failed(..) => FAILED_W,
        _ => capsule_width(face.games.len()),
    };
    Rect::new(MARGIN_X, MARGIN_Y, width, CAPSULE_H)
}

fn icon_rect(capsule: Rect, index: usize) -> Rect {
    Rect::new(
        capsule.x + ICON_LEFT + index as f32 * ICON_PITCH,
        capsule.y + 1.2 * PX,
        ICON,
        ICON,
    )
}

fn retry_rect(capsule: Rect) -> Rect {
    let (w, h) = (11.0 * PX, 4.0 * PX);
    Rect::new(capsule.right() - 1.7 * PX - w, capsule.y + 2.2 * PX, w, h)
}

fn close_rect(capsule: Rect) -> Rect {
    Rect::new(
        capsule.right() + CLOSE_GAP,
        capsule.center().y - CLOSE * 0.5,
        CLOSE,
        CLOSE,
    )
}

/// The button at texture pixel `px`. Icons take the gap between them and the
/// full height of the capsule, so aiming needs no precision.
fn button_at(face: &Face, px: [f32; 2]) -> Option<Button> {
    let capsule = capsule(face);
    let inside = |rect: Rect, margin: f32| {
        px[0] >= rect.x - margin
            && px[0] < rect.right() + margin
            && px[1] >= rect.y - margin
            && px[1] < rect.bottom() + margin
    };
    if inside(close_rect(capsule), CLOSE_GAP * 0.5) {
        return Some(Button::Close);
    }
    match face.state {
        FaceState::Opening(_) => None,
        FaceState::Failed(index, _) => {
            inside(retry_rect(capsule), 8.0).then_some(Button::Game(index))
        }
        FaceState::Idle => (0..face.games.len())
            .find(|index| {
                let icon = icon_rect(capsule, *index);
                let pad = (ICON_PITCH - ICON) * 0.5;
                inside(
                    Rect::new(icon.x - pad, capsule.y, ICON_PITCH, capsule.h),
                    0.0,
                )
            })
            .map(Button::Game),
    }
}

// --------------------------------------------------------------------- Face

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum FaceState {
    #[default]
    Idle,
    /// This game is on its way.
    Opening(usize),
    Failed(usize, GameLaunchFailure),
}

/// What the picture shows. Repainted only when it changes.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Face {
    pub games: Vec<Game>,
    pub state: FaceState,
    pub hovered: Option<Button>,
    /// Game the caption names.
    pub captioned: usize,
    /// Whole seconds left, near the end.
    pub closes_in: Option<u8>,
    pub glass_blur: bool,
    pub language: Language,
}

impl Face {
    /// Part of the texture in use, in pixels from its left edge.
    fn used_width(&self) -> f32 {
        close_rect(capsule(self)).right() + MARGIN_X
    }

    /// Glass surfaces and their corner radii, for the backdrop blur.
    pub(crate) fn glass(&self) -> [(Rect, f32); 2] {
        let capsule = capsule(self);
        [
            (capsule, CAPSULE_H * 0.5),
            (close_rect(capsule), CLOSE * 0.5),
        ]
    }
}

/// «Hace 2 h», in the largest unit that fits.
pub(crate) fn played_ago(minutes: u32, language: Language) -> String {
    let (amount, unit) = match minutes {
        0 => return TextId::GamesJustNow.text(language).to_owned(),
        1..=59 => (minutes, "min"),
        60..=1439 => (minutes / 60, "h"),
        _ => {
            let days = minutes / 1440;
            let unit = if days == 1 {
                TextId::GamesDay
            } else {
                TextId::GamesDays
            };
            (days, unit.text(language))
        }
    };
    TextId::GamesAgo.with(language, format!("{amount} {unit}"))
}

fn closes_in(seconds: u8, language: Language) -> String {
    TextId::GamesClosesIn.with(language, format!("{seconds} s"))
}

// -------------------------------------------------------------------- Icons

/// A decoded icon, already at its size on the panel, premultiplied.
#[derive(Debug)]
pub(crate) struct Icon {
    hash: u64,
    side: usize,
    pixels: Vec<[u8; 4]>,
    /// It has see-through parts, so it goes on a tile.
    see_through: bool,
}

/// The hash stands for the picture.
impl PartialEq for Icon {
    fn eq(&self, other: &Self) -> bool {
        (self.hash, self.side) == (other.hash, other.side)
    }
}

/// Icons decoded so far, by hash and side; `None` for one that cannot be read.
#[derive(Default)]
pub(crate) struct IconCache(HashMap<(u64, usize), Option<Arc<Icon>>>);

const ICON_SIDE: usize = ICON as usize;
/// Largest icon accepted from the PC; it sends 192 px.
const MAX_SOURCE_SIDE: u32 = 512;

impl IconCache {
    /// The icon of `game`, `side` pixels wide.
    pub(crate) fn get(&mut self, game: &Game, side: usize) -> Option<Arc<Icon>> {
        let png = game.icon.as_deref()?;
        if self.0.len() > 4 * MAX_GAMES {
            self.0.clear();
        }
        self.0
            .entry((game.icon_hash, side))
            .or_insert_with(|| decode_icon(png, game.icon_hash, side).map(Arc::new))
            .clone()
    }
}

fn decode_icon(png: &[u8], hash: u64, to: usize) -> Option<Icon> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(png));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let (width, height) = (reader.info().width, reader.info().height);
    if width != height || !(16..=MAX_SOURCE_SIDE).contains(&width) {
        return None;
    }
    let mut data = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut data).ok()?;
    // The PC always encodes RGBA.
    if info.color_type != png::ColorType::Rgba {
        return None;
    }
    let side = width as usize;
    let source = data.as_chunks::<4>().0;
    if source.len() < side * side {
        return None;
    }
    let see_through =
        source[..side * side].iter().filter(|p| p[3] < 128).count() * 10 > side * side;
    Some(Icon {
        hash,
        side: to,
        pixels: resize(source, side, to),
        see_through,
    })
}

/// Box average of a square straight-alpha picture, premultiplied.
fn resize(source: &[[u8; 4]], from: usize, to: usize) -> Vec<[u8; 4]> {
    let span = |i: usize| {
        let start = i * from / to;
        start..((i + 1) * from).div_ceil(to).clamp(start + 1, from)
    };
    let mut out = Vec::with_capacity(to * to);
    for y in 0..to {
        for x in 0..to {
            let mut sum = [0_u32; 4];
            let mut full = 0;
            for sy in span(y) {
                for &[r, g, b, a] in &source[sy * from..][span(x)] {
                    let alpha = u32::from(a);
                    // Opaque alpha is 255 × 255, like opaque white.
                    for (total, value) in sum.iter_mut().zip([r, g, b, 255]) {
                        *total += u32::from(value) * alpha;
                    }
                    full += 255;
                }
            }
            out.push(sum.map(|total| ((total + full / 2) / full) as u8));
        }
    }
    out
}

/// Coverage of pixel `(x, y)` by a square of `side` with rounded corners.
fn corner_coverage(x: usize, y: usize, side: f32, radius: f32) -> f32 {
    let half = side * 0.5;
    let from_corner = |at: usize| ((at as f32 + 0.5 - half).abs() - (half - radius)).max(0.0);
    (radius + 0.5 - from_corner(x).hypot(from_corner(y))).clamp(0.0, 1.0)
}

fn draw_picture(canvas: &mut Canvas, icon: &Icon, rect: Rect) {
    let side = icon.side as f32;
    let rect = Rect::new(rect.x.round(), rect.y.round(), side, side);
    let clip = canvas.clip();
    let scale = if icon.see_through { 0.84 } else { 1.0 };
    let inset = side * (1.0 - scale) * 0.5;
    let mut region = canvas.read_region(rect);
    if region.len() != icon.pixels.len() {
        return;
    }
    let sample = |x: usize, y: usize| -> [f32; 4] {
        let at = |i: usize| ((i as f32 + 0.5 - inset) / scale) - 0.5;
        let (u, v) = (at(x), at(y));
        let mut out = [0.0; 4];
        for (dy, wy) in [(0.0, 1.0 - (v - v.floor())), (1.0, v - v.floor())] {
            for (dx, wx) in [(0.0, 1.0 - (u - u.floor())), (1.0, u - u.floor())] {
                let (px, py) = (u.floor() + dx, v.floor() + dy);
                let last = side - 1.0;
                if px < 0.0 || py < 0.0 || px > last || py > last {
                    continue;
                }
                let pixel = icon.pixels[py as usize * icon.side + px as usize];
                for (total, value) in out.iter_mut().zip(pixel) {
                    *total += f32::from(value) * wx * wy;
                }
            }
        }
        out
    };
    for y in 0..icon.side {
        for x in 0..icon.side {
            let cover = corner_coverage(x, y, side, side * CORNER);
            // A region is written back whole, so the clip is kept here.
            let at = Point::new(rect.x + x as f32 + 0.5, rect.y + y as f32 + 0.5);
            if cover <= 0.0 || !clip.contains(at) {
                continue;
            }
            let over = sample(x, y).map(|value| value * cover);
            let under = &mut region[y * icon.side + x];
            let keep = 1.0 - over[3] / 255.0;
            for (value, over) in under.iter_mut().zip(over) {
                *value = (over + f32::from(*value) * keep).round() as u8;
            }
        }
    }
    canvas.write_region(rect, &region);
}

/// Background of a game without an icon.
const LETTER_TILE: Color = Color::rgb(74, 90, 115);

/// A game in `rect`, as wide as its `icon`: that, or the initial of `name`.
pub(crate) fn draw_game(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    icon: Option<&Icon>,
    name: &str,
    rect: Rect,
    hovered: bool,
) {
    let radius = rect.w * CORNER;
    if hovered {
        let ring = rect.inset(-5.0);
        canvas.stroke_rounded_rect(ring, radius + 5.0, 3.5, Color::rgba(255, 255, 255, 217));
    }
    if let Some(icon) = icon {
        if icon.see_through {
            canvas.fill_rounded_rect(rect, radius, vision::CARD_BG);
        }
        draw_picture(canvas, icon, rect);
        return;
    }
    canvas.fill_rounded_rect(rect, radius, LETTER_TILE);
    let name = drawable_text(name);
    let initial: String = name
        .chars()
        .find(|c| c.is_alphanumeric())
        .into_iter()
        .flat_map(char::to_uppercase)
        .collect();
    let style = TextStyle::new(rect.w * 0.55, Weight::Bold, Color::WHITE);
    fonts.draw_in(canvas, style, rect, Align::Center, &initial);
}

// ------------------------------------------------------------------ Picture

pub(crate) fn paint(fonts: &mut Fonts, icons: &mut IconCache, face: &Face) -> Canvas {
    let mut canvas = Canvas::new(PANEL_WIDTH, PANEL_HEIGHT);
    if face.games.is_empty() {
        return canvas;
    }
    let mode = vision::GlassMode::from(face.glass_blur);
    let capsule = capsule(face);
    let radius = CAPSULE_H * 0.5;
    vision::drop_shadow(&mut canvas, capsule, radius, 6.0);
    vision::glass_ornament_mode(&mut canvas, capsule, radius, mode);

    match face.state {
        FaceState::Failed(index, reason) => {
            if let Some(game) = face.games.get(index) {
                paint_failure(
                    &mut canvas,
                    fonts,
                    icons,
                    face,
                    capsule,
                    game,
                    index,
                    reason,
                );
            }
        }
        FaceState::Idle | FaceState::Opening(_) => {
            paint_games(&mut canvas, fonts, icons, face, capsule);
        }
    }
    paint_close(
        &mut canvas,
        close_rect(capsule),
        face.hovered == Some(Button::Close),
        mode,
    );
    canvas
}

fn paint_games(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    icons: &mut IconCache,
    face: &Face,
    capsule: Rect,
) {
    let opening = match face.state {
        FaceState::Opening(index) => Some(index),
        _ => None,
    };
    for (index, game) in face.games.iter().enumerate() {
        let rect = icon_rect(capsule, index);
        let icon = icons.get(game, ICON_SIDE);
        if opening.is_some_and(|open| open != index) {
            let bare = canvas.read_region(rect);
            draw_game(canvas, fonts, icon.as_deref(), &game.name, rect, false);
            let drawn = canvas.read_region(rect);
            canvas.blend_region(rect, &bare, &drawn, 0.28);
        } else {
            let hovered = face.hovered == Some(Button::Game(index));
            draw_game(canvas, fonts, icon.as_deref(), &game.name, rect, hovered);
        }
    }
    let Some(game) = face.games.get(opening.unwrap_or(face.captioned)) else {
        return;
    };
    let second = match (opening, face.closes_in) {
        (Some(_), _) => TextId::GamesOpening.text(face.language).to_owned(),
        (None, Some(seconds)) => closes_in(seconds, face.language),
        (None, None) => played_ago(game.minutes_ago, face.language),
    };
    let x = capsule.x + face.games.len() as f32 * ICON_PITCH + 2.6 * PX;
    draw_text(
        canvas,
        fonts,
        capsule,
        [x, CAPTION_W],
        &game.name,
        &second,
        vision::INK_2,
    );
}

/// The two lines beside the icons.
fn draw_text(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    capsule: Rect,
    [x, width]: [f32; 2],
    name: &str,
    second: &str,
    ink: Color,
) {
    let bold = TextStyle::new(1.8 * PX, Weight::Bold, vision::INK_1).tracked(-0.01);
    let medium = TextStyle::new(1.45 * PX, Weight::Medium, ink).tabular();
    let line = |top: f32, height: f32| Rect::new(x, capsule.y + top * PX, width, height * PX);
    let name = drawable_text(name);
    fonts.draw_in(canvas, bold, line(1.6, 2.2), Align::Start, &name);
    let (medium, second) = fonts.shrink_to_fit(medium, second, width);
    fonts.draw_in(canvas, medium, line(4.4, 1.9), Align::Start, &second);
}

/// What happened to a game, after its name, and what to do about it.
pub(crate) fn failure_text(reason: GameLaunchFailure) -> (TextId, TextId) {
    match reason {
        GameLaunchFailure::NotInVr => (TextId::GamesNotInVr, TextId::GamesCheckSteam),
        GameLaunchFailure::Steam | GameLaunchFailure::NotStarted => {
            (TextId::GamesNotOpened, TextId::GamesCheckSteam)
        }
        GameLaunchFailure::OtherGame => (TextId::GamesNotOpened, TextId::GamesOtherOpen),
        GameLaunchFailure::NotListed => (TextId::GamesNotOpened, TextId::GamesNotInstalled),
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_failure(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    icons: &mut IconCache,
    face: &Face,
    capsule: Rect,
    game: &Game,
    index: usize,
    reason: GameLaunchFailure,
) {
    let (title, hint) = failure_text(reason);
    let icon = icon_rect(capsule, 0);
    let picture = icons.get(game, ICON_SIDE);
    draw_game(canvas, fonts, picture.as_deref(), &game.name, icon, false);
    let retry = retry_rect(capsule);
    let x = capsule.x + 8.9 * PX;
    let width = retry.x - x - 0.8 * PX;
    // A long name is cut, never what happened to it.
    let bold = TextStyle::new(1.8 * PX, Weight::Bold, vision::INK_1).tracked(-0.01);
    let ending = format!(" {}", title.text(face.language));
    let room = width - fonts.measure(bold, &ending) - 2.0;
    let name = fonts.ellipsize(bold, &drawable_text(&game.name), room);
    let hint = match face.closes_in {
        Some(seconds) => closes_in(seconds, face.language),
        None => hint.text(face.language).to_owned(),
    };
    let line = |top: f32, height: f32| Rect::new(x, capsule.y + top * PX, width, height * PX);
    fonts.draw_in(
        canvas,
        bold,
        line(1.6, 2.2),
        Align::Start,
        &format!("{name}{ending}"),
    );
    let warning = TextStyle::new(1.45 * PX, Weight::Medium, WARNING).tabular();
    let (warning, hint) = fonts.shrink_to_fit(warning, &hint, width);
    fonts.draw_in(canvas, warning, line(4.4, 1.9), Align::Start, &hint);

    let hovered = face.hovered == Some(Button::Game(index));
    if hovered {
        canvas.fill_rounded_rect(
            retry.inset(-4.0),
            retry.h * 0.5 + 4.0,
            Color::rgba(255, 255, 255, 61),
        );
    }
    let ink = vision::pill(canvas, retry, true, hovered);
    let style = TextStyle::new(1.55 * PX, Weight::Bold, ink);
    let text = TextId::GamesRetry.text(face.language);
    let (style, text) = fonts.shrink_to_fit(style, text, retry.w - 16.0);
    fonts.draw_in(canvas, style, retry, Align::Center, &text);
}

/// Orange light enough to read on the glass.
pub(crate) const WARNING: Color = Color::rgb(255, 194, 102);

fn paint_close(canvas: &mut Canvas, rect: Rect, hovered: bool, mode: vision::GlassMode) {
    vision::glass_ornament_mode(canvas, rect, rect.w * 0.5, mode);
    if hovered {
        canvas.fill_circle(rect.center(), rect.w * 0.5 - 1.0, vision::CARD_ACTIVE);
    }
    let (c, arm) = (rect.center(), 0.6 * PX);
    for side in [-1.0, 1.0] {
        canvas.line(
            Point::new(c.x - arm, c.y - arm * side),
            Point::new(c.x + arm, c.y + arm * side),
            3.0,
            vision::INK_1,
        );
    }
}

// ------------------------------------------------------------------- Follow

/// Distance from the eyes to the capsule, unless the screen is nearer.
const DISTANCE_M: f32 = 1.05;
/// Below the gaze, so the capsule leaves the middle of the screen free.
const BELOW_RAD: f32 = 14.0 * core::f32::consts::PI / 180.0;
/// Gap kept to a screen nearer than [`DISTANCE_M`].
const SCREEN_GAP_M: f32 = 0.12;
const MIN_DISTANCE_M: f32 = 0.5;

/// How far the panel may be from its place before it follows.
const LEAVE_YAW_RAD: f32 = 18.0 * core::f32::consts::PI / 180.0;
const LEAVE_PITCH_RAD: f32 = 12.0 * core::f32::consts::PI / 180.0;
const LEAVE_HEAD_M: f32 = 0.25;
/// A glance shorter than this does not move it.
const LEAVE_AFTER_S: f32 = 0.25;
const GLIDE_S: f32 = 0.45;
/// Part of the glide that still tracks the head; then its end is fixed, so
/// the panel comes to a full stop.
const GLIDE_TRACKS: f32 = 0.5;
/// Beyond this it does not cross the view: it fades and comes up in place.
const JUMP_RAD: f32 = 60.0 * core::f32::consts::PI / 180.0;

const FADE_IN_S: f32 = 0.24;
const FADE_OUT_S: f32 = 0.18;
const SLIDE_M: f32 = 0.014;

/// Where the panel belongs for `head`, facing the eyes.
fn place(head: RigidPose, distance: f32) -> RigidPose {
    let (sin, cos) = BELOW_RAD.sin_cos();
    let pose = geometry::place_in_gaze(head, distance * cos, distance * sin);
    let orientation =
        geometry::screen_facing_head_with_roll(pose.position, head).unwrap_or(pose.orientation);
    RigidPose {
        orientation,
        ..pose
    }
}

/// How near the panel has to be to stay in front of a screen that starts
/// `screen` metres away along its direction.
pub(crate) fn distance_for(screen: Option<f32>) -> f32 {
    screen.map_or(DISTANCE_M, |screen| {
        (screen - SCREEN_GAP_M).clamp(MIN_DISTANCE_M, DISTANCE_M)
    })
}

/// Direction in which the panel would be placed for `head`.
pub(crate) fn placing_ray(head: RigidPose) -> Vec3 {
    geometry::sub(place(head, DISTANCE_M).position, head.position)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Motion {
    Still {
        away_s: f32,
    },
    Glide {
        from: (RigidPose, f32),
        to: (RigidPose, f32),
        t: f32,
    },
    /// Fading out, to come up at its new place.
    Jump {
        t: f32,
    },
}

/// Follows the head in steps: still, then one glide, then still again.
#[derive(Clone, Copy, Debug)]
struct Follow {
    pose: RigidPose,
    /// Metres it was placed away from the eyes; its size follows.
    distance: f32,
    /// Head position when it was placed.
    head_at: Vec3,
    motion: Motion,
}

impl Follow {
    fn new(head: RigidPose, distance: f32) -> Self {
        Self {
            pose: place(head, distance),
            distance,
            head_at: head.position,
            motion: Motion::Still { away_s: 0.0 },
        }
    }

    /// Angles from where it belongs to where it is: sideways, up, in all.
    fn off(&self, head: RigidPose, target: RigidPose) -> [f32; 3] {
        let to_eyes = geometry::conjugate(target.orientation);
        let seen = geometry::sub(self.pose.position, head.position);
        let local = geometry::rotate(to_eyes, seen);
        let yaw = local[0].atan2(-local[2]);
        let pitch = local[1].atan2(local[0].hypot(local[2]));
        let belongs = geometry::sub(target.position, head.position);
        [
            yaw.abs(),
            pitch.abs(),
            geometry::angle_between(seen, belongs),
        ]
    }

    /// Returns `true` when it came up at a new place and has to fade in.
    fn step(
        &mut self,
        head: RigidPose,
        distance: f32,
        held: bool,
        reduce_motion: bool,
        dt: f32,
    ) -> bool {
        let target = place(head, distance);
        match &mut self.motion {
            Motion::Jump { t } => {
                *t += dt / FADE_OUT_S;
                if *t >= 1.0 {
                    *self = Self::new(head, distance);
                    return true;
                }
            }
            // Whatever the laser is on stays under it.
            _ if held => {
                self.motion = Motion::Still { away_s: 0.0 };
            }
            Motion::Glide { from, to, t } => {
                *t = (*t + dt / GLIDE_S).min(1.0);
                if *t < GLIDE_TRACKS {
                    *to = (target, distance);
                    self.head_at = head.position;
                }
                let ease = 1.0 - (1.0 - *t).powi(4);
                self.pose = between(from.0, to.0, head.position, ease);
                self.distance = from.1 + (to.1 - from.1) * ease;
                if *t >= 1.0 {
                    self.motion = Motion::Still { away_s: 0.0 };
                }
            }
            Motion::Still { away_s } => {
                let mut waited = *away_s;
                let [yaw, pitch, total] = self.off(head, target);
                let walked = geometry::length(geometry::sub(head.position, self.head_at));
                let away = yaw > LEAVE_YAW_RAD || pitch > LEAVE_PITCH_RAD || walked > LEAVE_HEAD_M;
                waited = if away { waited + dt } else { 0.0 };
                self.motion = if waited < LEAVE_AFTER_S {
                    Motion::Still { away_s: waited }
                } else if reduce_motion || total > JUMP_RAD {
                    Motion::Jump { t: 0.0 }
                } else {
                    Motion::Glide {
                        from: (self.pose, self.distance),
                        to: (target, distance),
                        t: 0.0,
                    }
                };
            }
        }
        false
    }

    /// Opacity left by a jump.
    fn opacity(&self) -> f32 {
        match self.motion {
            Motion::Jump { t } => (1.0 - t).clamp(0.0, 1.0),
            _ => 1.0,
        }
    }
}

/// Between two places around `eye` without coming nearer on the way.
fn between(from: RigidPose, to: RigidPose, eye: Vec3, t: f32) -> RigidPose {
    let (a, b) = (
        geometry::sub(from.position, eye),
        geometry::sub(to.position, eye),
    );
    let (far_a, far_b) = (geometry::length(a), geometry::length(b));
    let direction = geometry::normalize(a)
        .zip(geometry::normalize(b))
        .and_then(|(a, b)| geometry::normalize(geometry::lerp_vec3(a, b, t)));
    let position = direction.map_or_else(
        || geometry::lerp_vec3(from.position, to.position, t),
        |direction| geometry::add(eye, geometry::scale(direction, far_a + (far_b - far_a) * t)),
    );
    RigidPose {
        position,
        orientation: geometry::nlerp(from.orientation, to.orientation, t),
    }
}

// ----------------------------------------------------------------- Presence

/// Seconds it stays when nobody picks a game.
pub(crate) const SHOWN_S: f32 = 20.0;
/// The countdown is written this near the end.
const COUNTDOWN_S: f32 = 5.0;
/// Wait for icons on their way before showing initials.
const ICONS_WAIT_S: f32 = 2.5;
/// Something else (menu, alarm) kept it from showing for this long: skip it.
const GIVE_UP_S: f32 = 60.0;
/// The PC's screen was gone for this long: it leaves.
const SCREEN_LOST_S: f32 = 2.0;
/// Presses count from here, not while it is still coming up.
const READY_OPACITY: f32 = 0.9;

/// What it gets each frame.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LauncherInput {
    /// `None` while tracking is lost.
    pub head: Option<RigidPose>,
    /// The headset is worn and the app has the input.
    pub worn: bool,
    /// The PC's desktop is on show and nothing covers it.
    pub free: bool,
    /// The user opened the menu, the alarm rings or sleep mode started.
    pub taken: bool,
    /// Never come up now: sleep mode.
    pub skip: bool,
    /// How far the panel goes ([`distance_for`]).
    pub distance: f32,
    /// Texture pixel under each hand's laser.
    pub pixels: [Option<[f32; 2]>; 2],
    pub trigger_rising: [bool; 2],
    /// Some trigger is down.
    pub trigger_held: bool,
    /// The picture of the last [`Launcher::face`] is ready.
    pub painted: bool,
    pub reduce_motion: bool,
    pub dt: f32,
}

/// What it asks for.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct LauncherOutput {
    /// Open this game (`app_id`), pressed with this hand.
    pub launch: Option<(u32, usize)>,
    /// This hand closed it.
    pub closed_by: Option<usize>,
    /// This hand just reached a button.
    pub entered: [bool; 2],
}

#[derive(Clone, Copy, Debug)]
enum Phase {
    Hidden,
    /// Connected; comes up as soon as it can.
    Waiting {
        icons_s: f32,
        blocked_s: f32,
    },
    Shown(Shown),
}

#[derive(Clone, Copy, Debug)]
struct Shown {
    follow: Follow,
    left_s: f32,
    /// Seconds since it (re)appeared.
    entered_s: f32,
    /// Seconds since it started to leave.
    leaving_s: Option<f32>,
    lost_s: f32,
    hovered: [Option<Button>; 2],
    captioned: usize,
    /// A game was opening while the panel was up, so a failure is news.
    opening: Option<u32>,
}

/// The panel to draw this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Placed {
    pub pose: RigidPose,
    pub size: [f32; 2],
    pub crop: [f32; 4],
    pub opacity: f32,
}

#[derive(Debug)]
pub(crate) struct Launcher {
    view: GamesView,
    /// «Games on connect» of the menu.
    enabled: bool,
    /// Connection already served (or skipped).
    seen: u32,
    phase: Phase,
}

impl Launcher {
    pub(crate) fn new(enabled: bool) -> Self {
        Self {
            view: GamesView::default(),
            enabled,
            seen: 0,
            phase: Phase::Hidden,
        }
    }
}

impl Launcher {
    /// Switched on, it waits for the next connection.
    pub(crate) fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
        if !on {
            self.leave();
        }
    }

    pub(crate) fn revision(&self) -> u64 {
        self.view.revision
    }

    /// The PC's games changed.
    pub(crate) fn set_view(&mut self, view: GamesView) {
        if view.connection != self.view.connection || view.listed_at.is_none() {
            self.phase = Phase::Hidden;
        }
        self.view = view;
        let view = &self.view;
        if view.vr_active || matches!(view.launch, GameLaunchState::Open(_)) {
            // A game is in VR, now or already when the headset connected.
            self.seen = view.connection;
            self.leave();
        } else if view.games.is_empty() {
            self.phase = Phase::Hidden;
        } else if self.seen != view.connection {
            self.seen = view.connection;
            if self.enabled {
                self.phase = Phase::Waiting {
                    icons_s: 0.0,
                    blocked_s: 0.0,
                };
            }
        }
    }

    fn leave(&mut self) {
        match &mut self.phase {
            Phase::Shown(shown) => {
                shown.leaving_s.get_or_insert(0.0);
            }
            phase => *phase = Phase::Hidden,
        }
    }

    /// Whether it needs frames, pictures or lasers at all.
    pub(crate) fn is_active(&self) -> bool {
        !matches!(self.phase, Phase::Hidden)
    }

    fn index_of(&self, app_id: u32) -> Option<usize> {
        self.view
            .games
            .iter()
            .position(|game| game.app_id == app_id)
    }

    fn state(&self) -> FaceState {
        let opening = match &self.phase {
            Phase::Shown(shown) => shown.opening,
            _ => None,
        };
        match self.view.launch {
            GameLaunchState::Opening(id) => self.index_of(id).map(FaceState::Opening),
            GameLaunchState::Failed(id, reason) if opening == Some(id) => self
                .index_of(id)
                .map(|index| FaceState::Failed(index, reason)),
            _ => None,
        }
        .unwrap_or_default()
    }

    /// The picture for this frame.
    pub(crate) fn face(&self, glass_blur: bool, language: Language) -> Face {
        let state = self.state();
        let mut face = Face {
            games: self.view.games.clone(),
            state,
            glass_blur,
            language,
            ..Face::default()
        };
        if let Phase::Shown(shown) = &self.phase {
            face.hovered = shown.hovered[1].or(shown.hovered[0]);
            face.captioned = shown.captioned.min(face.games.len().saturating_sub(1));
            let counting = shown.hovered == [None; 2] && !matches!(state, FaceState::Opening(_));
            if counting && shown.left_s < COUNTDOWN_S {
                face.closes_in = Some(shown.left_s.ceil().max(1.0) as u8);
            }
        }
        face
    }

    fn icons_ready(&self) -> bool {
        self.view
            .games
            .iter()
            .all(|game| game.icon_hash == 0 || game.icon.is_some())
    }

    /// Advances one frame. `face` is the picture on show, for the buttons.
    pub(crate) fn step(&mut self, input: &LauncherInput, face: Option<&Face>) -> LauncherOutput {
        let mut output = LauncherOutput::default();
        let dt = if input.dt.is_finite() {
            input.dt.clamp(0.0, 0.1)
        } else {
            0.0
        };
        let state = self.state();
        let icons_ready = self.icons_ready();
        if input.skip && matches!(self.phase, Phase::Waiting { .. }) {
            self.phase = Phase::Hidden;
        }
        if input.taken || input.skip {
            if let Phase::Shown(_) = self.phase {
                self.leave();
            }
        }
        match &mut self.phase {
            Phase::Hidden => {}
            Phase::Waiting { icons_s, blocked_s } => {
                if !input.worn {
                    return output;
                }
                *icons_s += dt;
                if !input.free || input.taken {
                    *blocked_s += dt;
                    if *blocked_s >= GIVE_UP_S {
                        self.phase = Phase::Hidden;
                    }
                    return output;
                }
                let ready = input.painted && (icons_ready || *icons_s >= ICONS_WAIT_S);
                if let Some(head) = input.head.filter(|_| ready) {
                    self.phase = Phase::Shown(Shown {
                        follow: Follow::new(head, input.distance),
                        left_s: SHOWN_S,
                        entered_s: 0.0,
                        leaving_s: None,
                        lost_s: 0.0,
                        hovered: [None; 2],
                        captioned: 0,
                        opening: None,
                    });
                }
            }
            Phase::Shown(shown) => {
                if let Some(leaving) = &mut shown.leaving_s {
                    *leaving += dt;
                    if *leaving >= FADE_OUT_S {
                        self.phase = Phase::Hidden;
                    }
                    return output;
                }
                if !input.free {
                    shown.lost_s += dt;
                    if shown.lost_s >= SCREEN_LOST_S {
                        self.phase = Phase::Hidden;
                    }
                    return output;
                }
                shown.lost_s = 0.0;
                match state {
                    FaceState::Opening(_) => {
                        if let GameLaunchState::Opening(id) = self.view.launch {
                            shown.opening = Some(id);
                        }
                        // A failure gets its own 20 seconds.
                        shown.left_s = SHOWN_S;
                    }
                    FaceState::Idle | FaceState::Failed(..) => {}
                }
                let on_panel = input.pixels.iter().any(Option::is_some);
                shown.entered_s += dt;
                if let Some(head) = input.head {
                    let held = on_panel || input.trigger_held;
                    let (distance, still) = (input.distance, input.reduce_motion);
                    if shown.follow.step(head, distance, held, still, dt) {
                        shown.entered_s = 0.0;
                    }
                }
                let ready = shown.opacity() >= READY_OPACITY;
                for hand in 0..2 {
                    let button = input.pixels[hand]
                        .filter(|_| ready)
                        .zip(face)
                        .and_then(|(pixel, face)| button_at(face, pixel));
                    output.entered[hand] = button.is_some() && button != shown.hovered[hand];
                    shown.hovered[hand] = button;
                    if let Some(Button::Game(index)) = button {
                        shown.captioned = index;
                    }
                    if !input.trigger_rising[hand] {
                        continue;
                    }
                    match button {
                        Some(Button::Close) => {
                            shown.leaving_s = Some(0.0);
                            output.closed_by = Some(hand);
                            return output;
                        }
                        Some(Button::Game(index)) if output.launch.is_none() => {
                            output.launch =
                                self.view.games.get(index).map(|game| (game.app_id, hand));
                        }
                        _ => {}
                    }
                }
                let counts = input.worn && !on_panel && !matches!(state, FaceState::Opening(_));
                if counts {
                    shown.left_s -= dt;
                    if shown.left_s <= 0.0 {
                        shown.left_s = 0.0;
                        shown.leaving_s = Some(0.0);
                    }
                }
            }
        }
        output
    }

    /// Where to draw `face`, or `None` while it is not on show.
    pub(crate) fn placed(&self, face: &Face, reduce_motion: bool) -> Option<Placed> {
        let Phase::Shown(shown) = &self.phase else {
            return None;
        };
        if shown.lost_s > 0.0 {
            return None;
        }
        let opacity = shown.opacity();
        let (scale, slide) = if reduce_motion {
            (1.0, 0.0)
        } else {
            (0.95 + 0.05 * opacity, SLIDE_M * (1.0 - opacity))
        };
        let base = shown.follow.pose;
        // The gaze meets the capsule's middle; the × hangs to its right. Its
        // size follows the distance, so it always looks the same.
        let metres = 0.01 / PX * scale * shown.follow.distance / DISTANCE_M;
        let used = face.used_width();
        let capsule = capsule(face);
        let aside = (used * 0.5 - capsule.center().x) * metres;
        let offset = geometry::rotate(base.orientation, [aside, -slide, 0.0]);
        Some(Placed {
            pose: RigidPose {
                position: geometry::add(base.position, offset),
                orientation: base.orientation,
            },
            size: [used * metres, PANEL_HEIGHT as f32 * metres],
            crop: [0.0, 0.0, used / PANEL_WIDTH as f32, 1.0],
            opacity,
        })
    }
}

impl Shown {
    fn opacity(&self) -> f32 {
        let ease = |t: f32| 1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3);
        let enter = ease(self.entered_s / FADE_IN_S);
        let leave = self
            .leaving_s
            .map_or(1.0, |leaving| 1.0 - ease(leaving / FADE_OUT_S));
        enter * leave * self.follow.opacity()
    }
}

impl Placed {
    /// Where a ray meets the glass: the hit and the texture pixel under it.
    /// The shadow around it does not count.
    pub(crate) fn hit(
        &self,
        face: &Face,
        origin: Vec3,
        direction: Vec3,
    ) -> Option<(geometry::QuadHit, [f32; 2])> {
        let hit = geometry::ray_hit_quad(origin, direction, self.pose, self.size)
            .filter(|hit| hit.inside)?;
        let used = [face.used_width(), PANEL_HEIGHT as f32];
        let px = [
            (hit.local[0] / self.size[0] + 0.5) * used[0],
            (0.5 - hit.local[1] / self.size[1]) * used[1],
        ];
        let capsule = capsule(face);
        let on_glass = px[0] >= capsule.x
            && px[0] <= close_rect(capsule).right()
            && px[1] >= capsule.y
            && px[1] <= capsule.bottom();
        on_glass.then_some((hit, px))
    }
}

#[cfg(test)]
#[path = "game_launcher_tests.rs"]
mod tests;

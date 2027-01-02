//! Zen mode: from the desktop screen, a small bubble beside it sends the
//! user into a painted scene (a sky of stars, a painted sea) drawn by the
//! Quest alone. While it is on the PC game is not on view, so the PC is asked
//! to rest. The same scene also fills the view while the PC shows nothing or
//! only its desktop. The plan lives in `docs/plans/ZEN_MODE_PLAN.md`.
//!
//! This module holds the pure parts: the state machine with its fades, the
//! backdrop's fade, where the bubble sits and where the scenery stands and
//! moves. The pictures come from [`super::zen_art`].

use std::f32::consts::{FRAC_PI_2, PI, TAU};

use snail_audio::AmbientKind;
use snail_core::ReferenceSpaceGeneration;
use snail_openxr_client::{DesktopShape, PcContent, RigidPose, SceneryLayer, SceneryShape};

use super::geometry;
use super::zen_art::{
    self, CAPSULE_RADIUS_M, FLOOR, FLOOR_DROP_M, METEOR, RIBBONS, RIBBON_FAR, RIBBON_NEAR, WINDOWS,
    WINDOW_TOP_M,
};
use crate::settings::ZenScene;

/// Seconds the sky takes to come in and to go out; a scene switch is one of
/// each.
pub(crate) const FADE_IN_S: f32 = 1.4;
pub(crate) const FADE_OUT_S: f32 = 0.6;

/// Where the bubble sits relative to the screen, in metres.
const BUBBLE_GAP_M: f32 = 0.05;
const BUBBLE_FORWARD_M: f32 = 0.03;
const BUBBLE_MIN_DIAMETER_M: f32 = 0.05;
const BUBBLE_MAX_DIAMETER_M: f32 = 0.09;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Phase {
    Off,
    FadingIn,
    On,
    FadingOut,
}

/// What the rest of the client does this frame because of zen mode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ZenFrame {
    /// Opacity of the sky layer, 0 to 1.
    pub sky_opacity: f32,
    /// The game projection is not drawn: the sky is opaque all around.
    pub hide_projection: bool,
    /// The PC game is out of view and can rest.
    pub pause_video: bool,
    /// The ambient sound that should be playing, `None` for silence.
    pub ambient: Option<AmbientKind>,
    /// The scene whose sky must be painted, `None` when nothing is on view.
    pub scene: Option<ZenScene>,
}

impl ZenFrame {
    const IDLE: Self = Self {
        sky_opacity: 0.0,
        hide_projection: false,
        pause_video: false,
        ambient: None,
        scene: None,
    };
}

#[derive(Debug)]
pub(crate) struct Zen {
    phase: Phase,
    /// 0 (nothing) to 1 (the sky is all there is).
    fade: f32,
    scene: ZenScene,
    /// Set while a scene switch waits for the fade-out to end.
    pending: Option<ZenScene>,
    ambient: bool,
    /// The sky covers the game completely: the projection may go.
    covered: bool,
    /// The scene is painted: the fade in waits for it.
    sky_ready: bool,
    /// The headset can show the room.
    room_available: bool,
}

impl Zen {
    pub(crate) fn new(scene: ZenScene, ambient: bool) -> Self {
        Self {
            phase: Phase::Off,
            fade: 0.0,
            scene,
            pending: None,
            ambient,
            covered: false,
            sky_ready: true,
            room_available: false,
        }
    }

    /// Whether «Cuarto real» is among the scenes. Without it a saved room
    /// scene falls back to the sky.
    pub(crate) fn set_room_available(&mut self, available: bool) {
        self.room_available = available;
        if available {
            return;
        }
        if self.scene == ZenScene::RealRoom {
            self.scene = ZenScene::default();
        }
        if self.pending == Some(ZenScene::RealRoom) {
            self.pending = Some(ZenScene::default());
        }
    }

    /// The scene a tap inside zen leads to.
    pub(crate) fn next_scene(&self) -> ZenScene {
        let next = self.scene.next();
        if next == ZenScene::RealRoom && !self.room_available {
            next.next()
        } else {
            next
        }
    }

    /// Whether the scene's pictures are ready; until they are, the fade in
    /// holds (the game stays on view rather than a half-shown nothing).
    pub(crate) fn set_sky_ready(&mut self, ready: bool) {
        self.sky_ready = ready;
    }

    /// Going to the other scene through black.
    pub(crate) fn is_switching(&self) -> bool {
        self.pending.is_some()
    }

    #[cfg(test)]
    pub(crate) fn phase(&self) -> Phase {
        self.phase
    }

    /// True from the tap on the bubble until the sky is gone.
    pub(crate) fn is_active(&self) -> bool {
        self.phase != Phase::Off
    }

    /// True while the user is inside (or heading into) the scene.
    pub(crate) fn is_entered(&self) -> bool {
        matches!(self.phase, Phase::FadingIn | Phase::On) || self.pending.is_some()
    }

    pub(crate) fn scene(&self) -> ZenScene {
        self.scene
    }

    /// The bubble was tapped: into the scene, or on to the next scene when
    /// already inside.
    pub(crate) fn tap(&mut self) {
        if self.is_entered() {
            self.cycle_scene();
        } else {
            self.enter();
        }
    }

    pub(crate) fn enter(&mut self) {
        match self.phase {
            Phase::Off => {
                self.phase = Phase::FadingIn;
                self.fade = 0.0;
                self.covered = false;
            }
            // Coming back while going out: turn around from where the fade is.
            Phase::FadingOut if self.pending.is_none() => self.phase = Phase::FadingIn,
            _ => {}
        }
    }

    /// Back to the game: the sky fades out and the PC wakes at once.
    pub(crate) fn leave(&mut self) {
        self.pending = None;
        self.covered = false;
        if self.phase != Phase::Off {
            self.phase = Phase::FadingOut;
        }
    }

    /// Goes to the following scene through a dip to black (the game never shows).
    pub(crate) fn cycle_scene(&mut self) {
        if self.phase != Phase::On {
            return;
        }
        self.pending = Some(self.next_scene());
        self.phase = Phase::FadingOut;
    }

    pub(crate) fn step(&mut self, dt: f32) -> ZenFrame {
        let dt = dt.clamp(0.0, 0.25);
        match self.phase {
            Phase::Off => return ZenFrame::IDLE,
            Phase::FadingIn => {
                if self.sky_ready {
                    self.fade = (self.fade + dt / FADE_IN_S).min(1.0);
                }
                if self.fade >= 1.0 {
                    self.phase = Phase::On;
                    self.covered = true;
                }
            }
            Phase::On => {}
            Phase::FadingOut => {
                self.fade = (self.fade - dt / FADE_OUT_S).max(0.0);
                if self.fade <= 0.0 {
                    match self.pending.take() {
                        Some(scene) => {
                            self.scene = scene;
                            self.phase = Phase::FadingIn;
                        }
                        None => {
                            self.phase = Phase::Off;
                            self.covered = false;
                            return ZenFrame::IDLE;
                        }
                    }
                }
            }
        }
        let t = self.fade;
        let leaving = self.phase == Phase::FadingOut && self.pending.is_none();
        ZenFrame {
            sky_opacity: t * t * (3.0 - 2.0 * t),
            // Through a scene switch the dip goes to black, not to the game.
            hide_projection: self.covered || self.pending.is_some(),
            pause_video: !leaving,
            ambient: (self.ambient && !leaving)
                .then(|| ambient_kind(self.pending.unwrap_or(self.scene)))
                .flatten(),
            // Pre-paint the target scene during fade-out so it is ready at the dip.
            scene: Some(self.pending.unwrap_or(self.scene)),
        }
    }
}

/// The sound that goes with a scene; the room is already its own.
pub(crate) fn ambient_kind(scene: ZenScene) -> Option<AmbientKind> {
    match scene {
        ZenScene::PaintedSky => Some(AmbientKind::Sky),
        ZenScene::PaintedSea => Some(AmbientKind::Sea),
        ZenScene::RealRoom => None,
    }
}

/// Where the floating zen moon bubble sits beside a desktop screen: at the
/// top-right edge (clear of the middle-right workspace dock) and tangent to the
/// screen's curve when curved, plus its diameter in metres.
pub(crate) fn bubble_beside(shape: DesktopShape) -> (RigidPose, f32) {
    match shape {
        DesktopShape::Quad { pose, size } => {
            let edge = RigidPose {
                position: geometry::add(
                    pose.position,
                    geometry::rotate(pose.orientation, [size[0] * 0.5, 0.0, 0.0]),
                ),
                orientation: pose.orientation,
            };
            bubble_at_right_edge(edge, size)
        }
        DesktopShape::Cylinder {
            pose,
            radius,
            central_angle,
            aspect_ratio,
        } => {
            let half = central_angle * 0.5;
            let arc = (radius * central_angle).max(0.5);
            let height = (arc / aspect_ratio.max(0.25)).max(0.25);
            let local_edge = [radius * half.sin(), 0.0, -radius * half.cos()];
            let edge = RigidPose {
                position: geometry::add(
                    pose.position,
                    geometry::rotate(pose.orientation, local_edge),
                ),
                orientation: geometry::normalize_quat(geometry::mul_quat(
                    pose.orientation,
                    geometry::yaw_rotation(-half),
                )),
            };
            bubble_at_right_edge(edge, [arc, height])
        }
    }
}

fn bubble_at_right_edge(edge: RigidPose, size: [f32; 2]) -> (RigidPose, f32) {
    let diameter = (size[0] * 0.06).clamp(BUBBLE_MIN_DIAMETER_M, BUBBLE_MAX_DIAMETER_M);
    let min_y_above_dock = super::workspace_dock::DOCK_HEIGHT_M * 0.5 + diameter * 0.5 + 0.02;
    let y = (size[1] * 0.5 - diameter * 0.5).max(min_y_above_dock);
    let local = [BUBBLE_GAP_M + diameter * 0.5, y, BUBBLE_FORWARD_M];
    (
        RigidPose {
            position: geometry::add(edge.position, geometry::rotate(edge.orientation, local)),
            orientation: edge.orientation,
        },
        diameter,
    )
}

/// Seconds without a picture from the PC before the scene comes up behind
/// the empty view: a hiccup of the stream is not enough.
const BACKDROP_WAIT_S: f32 = 0.75;
/// The scene gives way quickly once the game is back.
const BACKDROP_OUT_S: f32 = 0.35;

fn smooth(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

/// The scene as a backdrop: instead of a grey or black void, it fills the
/// view while the PC shows nothing (starting up, waiting, disconnected) and
/// round the PC desktop when that is all the PC sends.
#[derive(Debug, Default)]
pub(crate) struct Backdrop {
    level: f32,
    empty_for: f32,
    content: PcContent,
}

impl Backdrop {
    pub(crate) fn set_content(&mut self, content: PcContent) {
        self.content = content;
    }

    /// The scene should be painted and ready.
    pub(crate) fn wanted(&self) -> bool {
        self.content != PcContent::Game || self.level > 0.0
    }

    /// Fully shown: nothing of the projection needs to be composed.
    pub(crate) fn covers(&self) -> bool {
        self.level >= 1.0
    }

    /// Steps the fade (it only rises once the scene is `ready`) and returns
    /// the opacity of the scene.
    pub(crate) fn step(&mut self, dt: f32, ready: bool) -> f32 {
        let dt = dt.clamp(0.0, 0.25);
        match self.content {
            PcContent::Game => {
                self.empty_for = 0.0;
                self.level = (self.level - dt / BACKDROP_OUT_S).max(0.0);
            }
            PcContent::Desktop | PcContent::Nothing => {
                self.empty_for += dt;
                let due = self.content == PcContent::Desktop || self.empty_for >= BACKDROP_WAIT_S;
                if due && ready {
                    self.level = (self.level + dt / FADE_IN_S).min(1.0);
                }
            }
        }
        smooth(self.level)
    }
}

/// A full turn of cylinder, a hair short: `XR_KHR_composition_layer_cylinder`
/// takes angles below 2π. The gap is under a hundredth of a degree.
const FULL_TURN: f32 = TAU - 1e-4;

/// The shooting star: how long it crosses, how far away it flies and how
/// long its tail is (radians).
const METEOR_S: f32 = 1.3;
const METEOR_DISTANCE_M: f32 = 60.0;
const METEOR_TAIL_RAD: f32 = 0.16;
/// The first star comes soon; then one every 45 to 120 seconds.
const METEOR_FIRST_S: [f32; 2] = [10.0, 25.0];
const METEOR_EVERY_S: [f32; 2] = [45.0, 120.0];

#[derive(Clone, Copy, Debug, PartialEq)]
struct Meteor {
    age: f32,
    /// Where it starts round the user, radians from ahead.
    heading: f32,
}

/// Where the scenery stands round the user, and what moves in it: the
/// ribbons turn, now and then a star falls. The capsule is set down where
/// the eyes are when the scene comes up, turned to where they look, and
/// stays there.
#[derive(Debug)]
pub(crate) struct Stage {
    anchor: Option<RigidPose>,
    generation: Option<ReferenceSpaceGeneration>,
    turn: [f32; 2],
    meteor: Option<Meteor>,
    meteor_wait: f32,
    seed: u32,
}

impl Stage {
    pub(crate) fn new(seed: u32) -> Self {
        let mut stage = Self {
            anchor: None,
            generation: None,
            turn: [0.0, 1.7],
            meteor: None,
            meteor_wait: 0.0,
            seed: seed | 1,
        };
        stage.meteor_wait = stage.random_in(METEOR_FIRST_S);
        stage
    }

    fn random(&mut self) -> f32 {
        // xorshift32: plenty for when a star falls.
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 17;
        self.seed ^= self.seed << 5;
        (self.seed >> 8) as f32 / (1 << 24) as f32
    }

    fn random_in(&mut self, [low, high]: [f32; 2]) -> f32 {
        low + (high - low) * self.random()
    }

    /// The scene went away: next time the capsule is set down afresh.
    pub(crate) fn reset(&mut self) {
        self.anchor = None;
        self.meteor = None;
    }

    /// The turn of the whole scene (the sky cube turns with the capsule).
    pub(crate) fn orientation(&self) -> [f32; 4] {
        self.anchor
            .map_or([0.0, 0.0, 0.0, 1.0], |anchor| anchor.orientation)
    }

    /// Moves the scenery on by `dt` and lays it out, far to near.
    pub(crate) fn step(
        &mut self,
        dt: f32,
        scene: ZenScene,
        head: Option<RigidPose>,
        generation: ReferenceSpaceGeneration,
    ) -> Vec<SceneryLayer> {
        let dt = dt.clamp(0.0, 0.25);
        if self.generation != Some(generation) {
            // The world was recentred: the old spot means nothing now.
            self.generation = Some(generation);
            self.anchor = None;
        }
        if self.anchor.is_none() {
            self.anchor = head.map(anchor_of);
        }
        let Some(anchor) = self.anchor else {
            return Vec::new();
        };
        for (turn, layer) in self.turn.iter_mut().zip(RIBBONS) {
            *turn = (*turn + layer.speed * dt) % TAU;
        }
        let mut layers = Vec::with_capacity(4);
        match scene {
            // Nothing stands in the user's own room.
            ZenScene::RealRoom => return layers,
            ZenScene::PaintedSea => {
                for (image, index) in [(RIBBON_FAR, 1), (RIBBON_NEAR, 0)] {
                    let layer = RIBBONS[index];
                    let middle = (layer.top + layer.bottom) * 0.5;
                    layers.push(SceneryLayer {
                        image,
                        pose: RigidPose {
                            position: lift(anchor, middle),
                            orientation: geometry::mul_quat(
                                anchor.orientation,
                                geometry::yaw_rotation(self.turn[index]),
                            ),
                        },
                        shape: cylinder(layer.radius, layer.height()),
                        opacity: 1.0,
                    });
                }
            }
            ZenScene::PaintedSky => {
                if let Some(layer) = self.step_meteor(dt, anchor) {
                    layers.push(layer);
                }
            }
        }
        layers.push(SceneryLayer {
            image: WINDOWS,
            pose: RigidPose {
                position: lift(anchor, (WINDOW_TOP_M - FLOOR_DROP_M) * 0.5),
                orientation: anchor.orientation,
            },
            shape: cylinder(CAPSULE_RADIUS_M, WINDOW_TOP_M + FLOOR_DROP_M),
            opacity: 1.0,
        });
        layers.push(SceneryLayer {
            image: FLOOR,
            pose: RigidPose {
                position: lift(anchor, -FLOOR_DROP_M),
                orientation: geometry::mul_quat(
                    anchor.orientation,
                    geometry::pitch_rotation(-FRAC_PI_2),
                ),
            },
            shape: SceneryShape::Quad {
                size: [2.0 * CAPSULE_RADIUS_M; 2],
            },
            opacity: 1.0,
        });
        layers
    }

    fn step_meteor(&mut self, dt: f32, anchor: RigidPose) -> Option<SceneryLayer> {
        match self.meteor.as_mut() {
            Some(meteor) => {
                meteor.age += dt;
                if meteor.age >= METEOR_S {
                    self.meteor = None;
                    self.meteor_wait = self.random_in(METEOR_EVERY_S);
                }
            }
            None => {
                self.meteor_wait -= dt;
                if self.meteor_wait <= 0.0 {
                    // Mostly across the view ahead, a little to the left.
                    let heading = self.random_in([-1.3, 0.7]);
                    self.meteor = Some(Meteor { age: 0.0, heading });
                }
            }
        }
        let meteor = self.meteor?;
        let progress = meteor.age / METEOR_S;
        let a = meteor.heading;
        let from = unit([a.sin(), 0.62, -a.cos()]);
        let to = unit([(a + 0.55).sin(), 0.30, -(a + 0.55).cos()]);
        let head = unit(geometry::lerp_vec3(from, to, progress));
        let toward = geometry::scale(head, -1.0);
        let along = geometry::sub(to, from);
        let along = unit(geometry::sub(
            along,
            geometry::scale(toward, geometry::dot(along, toward)),
        ));
        let up = geometry::cross(toward, along);
        let length = METEOR_TAIL_RAD * METEOR_DISTANCE_M;
        let [w, h] = zen_art::METEOR_PX;
        // The picture's head is at its right edge.
        let centre = geometry::sub(
            geometry::scale(head, METEOR_DISTANCE_M),
            geometry::scale(along, length * 0.5),
        );
        let local = geometry::from_axes(along, up, toward);
        Some(SceneryLayer {
            image: METEOR,
            pose: RigidPose {
                position: geometry::add(
                    anchor.position,
                    geometry::rotate(anchor.orientation, centre),
                ),
                orientation: geometry::mul_quat(anchor.orientation, local),
            },
            shape: SceneryShape::Quad {
                size: [length, length * h as f32 / w as f32],
            },
            opacity: (progress * PI).sin().clamp(0.0, 1.0),
        })
    }
}

/// A screen farther than the window ring would show the ribs (nearer) behind
/// it: the windows then step aside. The floor never overlaps a screen.
pub(crate) fn screen_clears_windows(shape: DesktopShape, head: Option<RigidPose>) -> bool {
    let centre = match shape {
        DesktopShape::Quad { pose, .. } => pose.position,
        DesktopShape::Cylinder { pose, radius, .. } => geometry::add(
            pose.position,
            geometry::rotate(pose.orientation, [0.0, 0.0, -radius]),
        ),
    };
    let eye = head.map_or([0.0; 3], |head| head.position);
    let flat = geometry::sub(centre, eye);
    (flat[0] * flat[0] + flat[2] * flat[2]).sqrt() < CAPSULE_RADIUS_M - 0.1
}

fn unit(v: [f32; 3]) -> [f32; 3] {
    geometry::normalize(v).unwrap_or([0.0, 0.0, -1.0])
}

/// The eyes' position, turned to where they look (level).
fn anchor_of(head: RigidPose) -> RigidPose {
    let forward = geometry::rotate(head.orientation, [0.0, 0.0, -1.0]);
    let flat = geometry::normalize([forward[0], 0.0, forward[2]]).unwrap_or([0.0, 0.0, -1.0]);
    RigidPose {
        position: head.position,
        orientation: geometry::yaw_rotation((-flat[0]).atan2(-flat[2])),
    }
}

/// `height` metres over (or under) the anchor, along the world's up.
fn lift(anchor: RigidPose, height: f32) -> [f32; 3] {
    geometry::add(anchor.position, [0.0, height, 0.0])
}

fn cylinder(radius: f32, height: f32) -> SceneryShape {
    SceneryShape::Cylinder {
        radius,
        central_angle: FULL_TURN,
        aspect_ratio: radius * FULL_TURN / height,
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn run(zen: &mut Zen, seconds: f32) -> ZenFrame {
        let mut frame = zen.step(0.0);
        let mut t = 0.0;
        while t < seconds {
            frame = zen.step(0.05);
            t += 0.05;
        }
        frame
    }

    #[test]
    fn stays_idle_until_tapped() {
        let mut zen = Zen::new(ZenScene::PaintedSky, true);
        assert_eq!(zen.step(0.1), ZenFrame::IDLE);
        assert!(!zen.is_active());
    }

    #[test]
    fn enters_and_covers_the_game() {
        let mut zen = Zen::new(ZenScene::PaintedSky, true);
        zen.tap();
        let early = zen.step(0.1);
        assert!(early.sky_opacity > 0.0 && early.sky_opacity < 1.0);
        assert!(!early.hide_projection);
        assert!(early.pause_video);
        let done = run(&mut zen, FADE_IN_S + 0.2);
        assert_eq!(zen.phase(), Phase::On);
        assert_eq!(done.sky_opacity, 1.0);
        assert!(done.hide_projection);
        assert_eq!(done.ambient, Some(AmbientKind::Sky));
    }

    #[test]
    fn leaving_wakes_the_pc_and_silences_at_once() {
        let mut zen = Zen::new(ZenScene::PaintedSea, true);
        zen.tap();
        run(&mut zen, FADE_IN_S + 0.2);
        zen.leave();
        let frame = zen.step(0.05);
        assert!(!frame.pause_video);
        assert_eq!(frame.ambient, None);
        assert!(!frame.hide_projection);
        let end = run(&mut zen, FADE_OUT_S + 0.2);
        assert_eq!(end, ZenFrame::IDLE);
        assert_eq!(zen.phase(), Phase::Off);
    }

    #[test]
    fn tapping_inside_dips_to_black_and_changes_scene() {
        let mut zen = Zen::new(ZenScene::PaintedSky, true);
        zen.tap();
        run(&mut zen, FADE_IN_S + 0.2);
        zen.tap();
        let mid = zen.step(0.1);
        // The game never shows through the dip and the PC keeps resting.
        assert!(mid.hide_projection);
        assert!(mid.pause_video);
        assert_eq!(mid.ambient, Some(AmbientKind::Sea));
        run(&mut zen, FADE_OUT_S + 0.1);
        assert_eq!(zen.scene(), ZenScene::PaintedSea);
        run(&mut zen, FADE_IN_S + 0.2);
        assert_eq!(zen.phase(), Phase::On);
    }

    #[test]
    fn leaving_during_a_switch_goes_back_to_the_game() {
        let mut zen = Zen::new(ZenScene::PaintedSky, false);
        zen.tap();
        run(&mut zen, FADE_IN_S + 0.2);
        zen.tap();
        zen.leave();
        run(&mut zen, FADE_OUT_S + 0.2);
        assert_eq!(zen.phase(), Phase::Off);
        assert_eq!(zen.scene(), ZenScene::PaintedSky);
    }

    #[test]
    fn muted_zen_never_asks_for_sound() {
        let mut zen = Zen::new(ZenScene::PaintedSky, false);
        zen.tap();
        assert_eq!(run(&mut zen, FADE_IN_S + 0.2).ambient, None);
    }

    #[test]
    fn can_come_back_while_going_out() {
        let mut zen = Zen::new(ZenScene::PaintedSky, true);
        zen.tap();
        run(&mut zen, FADE_IN_S + 0.2);
        zen.leave();
        zen.step(0.2);
        zen.enter();
        assert_eq!(zen.phase(), Phase::FadingIn);
    }

    #[test]
    fn bubble_sits_at_top_right_clear_of_workspace_dock_and_follows_curved_screen() {
        let shape = DesktopShape::Quad {
            pose: RigidPose::IDENTITY,
            size: [1.6, 0.9],
        };
        let (pose, diameter) = bubble_beside(shape);
        assert!(pose.position[0] > 0.8 + diameter * 0.5);
        // Sits near the top-right corner, well above the workspace dock.
        assert!(
            pose.position[1] - diameter * 0.5
                > super::super::workspace_dock::DOCK_HEIGHT_M * 0.5
        );
        assert!((BUBBLE_MIN_DIAMETER_M..=BUBBLE_MAX_DIAMETER_M).contains(&diameter));

        // Curved screen: follows the curved right edge forward (+Z) and angles inward.
        let half = 0.5_f32;
        let radius = 1.6_f32;
        let curved = DesktopShape::Cylinder {
            pose: RigidPose::IDENTITY,
            radius,
            central_angle: half * 2.0,
            aspect_ratio: 16.0 / 9.0,
        };
        let (cpose, cdiameter) = bubble_beside(curved);
        let edge_x = radius * half.sin();
        let edge_z = -radius * half.cos();
        assert!(cpose.position[0] > edge_x);
        assert!(cpose.position[2] > edge_z);
        assert!(
            cpose.position[1] - cdiameter * 0.5
                > super::super::workspace_dock::DOCK_HEIGHT_M * 0.5
        );
        // Orientation turns inward toward the user (negative yaw around Y).
        assert!(cpose.orientation[1] < -0.1);
    }

    #[test]
    fn fade_in_waits_for_the_painted_sky() {
        let mut zen = Zen::new(ZenScene::PaintedSky, true);
        zen.set_sky_ready(false);
        zen.tap();
        let held = run(&mut zen, 3.0);
        assert_eq!(held.sky_opacity, 0.0);
        assert!(!held.hide_projection);
        zen.set_sky_ready(true);
        assert_eq!(run(&mut zen, FADE_IN_S + 0.2).sky_opacity, 1.0);
    }

    #[test]
    fn backdrop_waits_out_a_hiccup_and_leaves_for_the_game() {
        let mut backdrop = Backdrop::default();
        backdrop.set_content(PcContent::Game);
        assert!(!backdrop.wanted());
        backdrop.set_content(PcContent::Nothing);
        assert!(backdrop.wanted());
        assert_eq!(backdrop.step(0.5, true), 0.0, "a short gap shows nothing");
        for _ in 0..40 {
            backdrop.step(0.05, true);
        }
        assert!(backdrop.covers());
        backdrop.set_content(PcContent::Game);
        for _ in 0..8 {
            backdrop.step(0.05, true);
        }
        assert_eq!(backdrop.step(0.05, true), 0.0);
        assert!(!backdrop.wanted());
    }

    #[test]
    fn backdrop_comes_at_once_round_the_desktop_but_not_before_it_is_painted() {
        let mut backdrop = Backdrop::default();
        backdrop.set_content(PcContent::Desktop);
        assert_eq!(backdrop.step(0.1, false), 0.0);
        assert!(backdrop.step(0.1, true) > 0.0);
    }

    fn head_looking(yaw: f32) -> RigidPose {
        RigidPose {
            position: [0.3, 1.6, -0.2],
            orientation: geometry::yaw_rotation(yaw),
        }
    }

    #[test]
    fn capsule_stands_round_the_eyes_turned_to_the_gaze() {
        let mut stage = Stage::new(7);
        let generation = ReferenceSpaceGeneration::INITIAL;
        let layers = stage.step(
            0.016,
            ZenScene::PaintedSea,
            Some(head_looking(0.8)),
            generation,
        );
        let images: Vec<usize> = layers.iter().map(|layer| layer.image).collect();
        assert_eq!(
            images,
            [RIBBON_FAR, RIBBON_NEAR, WINDOWS, FLOOR],
            "far to near"
        );
        let floor = layers.last().unwrap();
        assert!((floor.pose.position[1] - (1.6 - FLOOR_DROP_M)).abs() < 1e-5);
        // The floor quad faces up.
        let normal = geometry::rotate(floor.pose.orientation, [0.0, 0.0, 1.0]);
        assert!(normal[1] > 0.999, "{normal:?}");
        // The windows' middle pane is where the eyes looked.
        let ahead = geometry::rotate(layers[2].pose.orientation, [0.0, 0.0, -1.0]);
        let gaze = geometry::rotate(geometry::yaw_rotation(0.8), [0.0, 0.0, -1.0]);
        assert!(geometry::dot(ahead, gaze) > 0.999);
        let near = DesktopShape::Quad {
            pose: RigidPose {
                position: [0.3, 1.6, -1.7],
                orientation: [0.0, 0.0, 0.0, 1.0],
            },
            size: [1.6, 0.9],
        };
        assert!(screen_clears_windows(near, Some(head_looking(0.0))));
        let far = DesktopShape::Quad {
            pose: RigidPose {
                position: [0.3, 1.6, -3.5],
                orientation: [0.0, 0.0, 0.0, 1.0],
            },
            size: [3.0, 1.7],
        };
        assert!(!screen_clears_windows(far, Some(head_looking(0.0))));
        // Turning the head later does not move the capsule.
        let again = stage.step(
            0.016,
            ZenScene::PaintedSea,
            Some(head_looking(-1.0)),
            generation,
        );
        assert_eq!(again[3].pose, floor.pose);
        // Without a head yet there is nothing to lay out.
        let mut fresh = Stage::new(1);
        assert!(fresh
            .step(0.016, ZenScene::PaintedSky, None, generation)
            .is_empty());
    }

    #[test]
    fn ribbons_turn_at_their_own_pace() {
        let mut stage = Stage::new(3);
        let generation = ReferenceSpaceGeneration::INITIAL;
        let head = Some(head_looking(0.0));
        let first = stage.step(0.0, ZenScene::PaintedSea, head, generation);
        let later = stage.step(0.2, ZenScene::PaintedSea, head, generation);
        assert_ne!(first[0].pose.orientation, later[0].pose.orientation);
        assert_ne!(first[1].pose.orientation, later[1].pose.orientation);
        for layer in &later[..3] {
            let SceneryShape::Cylinder { central_angle, .. } = layer.shape else {
                panic!("ribbons and windows are cylinders");
            };
            assert!(central_angle < TAU && central_angle > TAU - 1e-3);
        }
    }

    #[test]
    fn a_star_falls_now_and_then_across_the_sky() {
        let mut stage = Stage::new(11);
        let generation = ReferenceSpaceGeneration::INITIAL;
        let head = Some(head_looking(0.0));
        let mut seen = 0;
        let mut was_falling = false;
        for _ in 0..(300.0 / 0.05) as usize {
            let layers = stage.step(0.05, ZenScene::PaintedSky, head, generation);
            let falling = layers.first().is_some_and(|layer| layer.image == METEOR);
            if falling {
                let meteor = layers[0];
                let distance =
                    geometry::length(geometry::sub(meteor.pose.position, [0.3, 1.6, -0.2]));
                assert!(
                    distance > 40.0 && meteor.pose.position[1] > 1.6,
                    "{meteor:?}"
                );
                assert!((0.0..=1.0).contains(&meteor.opacity));
            }
            seen += usize::from(falling && !was_falling);
            was_falling = falling;
        }
        assert!((2..=8).contains(&seen), "{seen} stars in five minutes");
    }

    #[test]
    fn the_room_is_in_the_cycle_only_when_it_can_be_shown() {
        let mut zen = Zen::new(ZenScene::PaintedSea, true);
        assert_eq!(zen.next_scene(), ZenScene::PaintedSky);
        zen.set_room_available(true);
        assert_eq!(zen.next_scene(), ZenScene::RealRoom);
    }

    #[test]
    fn the_room_has_no_ambient_sound() {
        let mut zen = Zen::new(ZenScene::RealRoom, true);
        zen.enter();
        let frame = zen.step(0.1);
        assert_eq!(frame.ambient, None);
        assert!(frame.pause_video);
    }
}

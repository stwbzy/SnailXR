//! The controller guide: seven short lessons in a calm room, each done with
//! the real gesture and the real detectors, on a practice screen. Nothing of
//! it reaches the PC, and A skips any part.
//!
//! [`Tour`] holds everything and knows nothing of the menu around it:
//! [`Tour::step`] takes one frame of input and says what the menu has to do,
//! [`Tour::draw`] shows it. `client.rs` ties it to [`super::MenuOverlay`].

mod art;
pub(super) mod client;
mod guide;
#[cfg(all(test, target_os = "linux"))]
mod preview;
#[cfg(test)]
mod tests;
mod texts;

use std::sync::Arc;

use snail_core::{touch_plus_buttons, ControllerInputSnapshot, ReferenceSpaceGeneration};
use snail_openxr_client::{
    ControllerModel, ControllerPart, DesktopShape, OverlayFrameOutput, OverlayImage, OverlayQuad,
    RigidPose, SceneryLayer, SceneryShape, SkyCube, SkyRequest,
};
use snail_ui::{Appearance, Language, Point};

use super::gate::InputGate;
use super::geometry::{self, Quat, Vec3};
use super::hold::{HoldGesture, HoldTiming};
use super::keyboard::{self, KeyboardState, KeyboardTopAction};
use super::menu_button::{MenuButton, MenuButtonEvent};
use super::pointer::{TriggerLatch, LEFT, RIGHT};
use super::workspace_dock::{self, DockFrame, DockInput, DockPaint, DockPlacement, DockPresence};
use super::{zen, zen_art};
use crate::desktop::DesktopWorkspace;
use crate::settings::{KeyboardLayout, ZenScene};

pub(super) use art::TAG_PX;
use art::{Button, Card, Painter, Screen, Wanted, CARD_PX, FLOOR_M, LABELS_PX, SCREEN_PX};
use guide::{act, ease, Act, Spot, Stage, Turn};
use texts::{lesson as lesson_text, with_hold, Tag, Word};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Lesson {
    Menu,
    Monitor,
    Move,
    Workspaces,
    Typing,
    Space,
    Zen,
}

impl Lesson {
    pub(crate) const ALL: [Self; 7] = [
        Self::Menu,
        Self::Monitor,
        Self::Move,
        Self::Workspaces,
        Self::Typing,
        Self::Space,
        Self::Zen,
    ];

    const fn index(self) -> usize {
        self as usize
    }

    fn next(self) -> Option<Self> {
        Self::ALL.get(self.index() + 1).copied()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Welcome,
    Lesson(Lesson),
    End,
    /// Fading out, until every button is let go.
    Leaving,
}

/// Holding A for this long leaves the whole guide; a tap skips one part.
const SKIP_TIMING: HoldTiming = HoldTiming {
    threshold_ns: 600_000_000,
    ring_delay_ns: 150_000_000,
    short_press_ns: 600_000_000,
};
/// Pause on a lesson done, to see the tick; longer when there is a note.
const DONE_S: f32 = 1.05;
const DONE_NOTE_S: f32 = 2.3;
const DONE_ZEN_S: f32 = 2.2;
/// A line about a wrong gesture stays this long.
const HINT_S: f32 = 4.2;
/// Without trying for this long, the button in the hand calls louder.
const LATE_S: f32 = 15.0;
const FADE_S: f32 = 0.45;
/// Without its pictures by then, the guide gives up.
const PAINT_WAIT_S: f32 = 10.0;

/// Size of the see-through controller against a real one.
const GUIDE_SCALE: f32 = 2.3;
/// How much of it is left while the user is doing the gesture.
const GUIDE_DIMMED: f32 = 0.16;

const CARD_AT: Vec3 = [0.0, 0.305, -1.24];
const CARD_WIDTH_M: f32 = 0.74;
const FLOOR_AT: Vec3 = [0.0, -1.35, -1.1];
const KEYBOARD_AT: Vec3 = [0.0, -0.485, -1.2];
const KEYBOARD_WIDTH_M: f32 = 0.86;
const MENU_AT: Vec3 = [0.0, -0.17, -1.12];
const LABELS_AT: Vec3 = [0.0, -0.2, -1.0];
const LABELS_WIDTH_M: f32 = 1.5;
const TAG_WIDTH_M: f32 = 0.256;
/// Where the practice screen rests and how wide it is.
const SCREEN_AT: (Vec3, f32) = ([0.0, -0.14, -1.35], 1.0);
/// Higher and smaller, to make room for the keyboard.
const SCREEN_TYPING: (Vec3, f32) = ([0.0, -0.075, -1.35], 0.8);

/// Same pace as the real screen (`GRAB_*_SPEED`).
const GRAB_PRESS: f32 = super::GRAB_PRESS;
const GRAB_RELEASE: f32 = super::GRAB_RELEASE;

/// The user turned this far from the room, or walked off, for this long: it
/// comes round in front of them.
const AWAY_YAW: f32 = 1.15;
const AWAY_M: f32 = 0.8;
const AWAY_S: f32 = 1.0;

/// One frame for the guide, in the headset's space.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TourInput {
    pub now_ns: u64,
    pub dt: f32,
    pub focused: bool,
    pub head: Option<RigidPose>,
    pub aim: [Option<RigidPose>; 2],
    pub inputs: [Option<ControllerInputSnapshot>; 2],
    /// Bare hands instead of controllers.
    pub bare_hands: bool,
    pub generation: ReferenceSpaceGeneration,
    /// The user's own hold for the menu.
    pub menu_hold: HoldTiming,
    pub calm: bool,
    pub language: Language,
    /// The painted sky of zen mode, once there is one.
    pub zen_ready: bool,
}

/// State of the first pictures.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Readiness {
    Painting,
    Ready,
    /// They never came: there will be no guide.
    Failed,
}

/// What the menu has to do after a frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct TourStep {
    /// `(hand, amplitude, milliseconds)`.
    pub haptics: Vec<(usize, f32, u64)>,
    /// Open or close the real menu.
    pub menu: Option<bool>,
    /// The workspace dwell was learnt: leave it on.
    pub keep_dock_dwell: bool,
    /// The same for fast typing.
    pub keep_typing: bool,
    /// The painted sky will be needed soon.
    pub wants_zen_sky: bool,
    pub finished: bool,
}

#[derive(Clone, Copy, Debug)]
struct Grab {
    hand: usize,
    distance: f32,
    /// From the centre of the screen to the point held.
    offset: Vec3,
    from: Vec3,
    /// Distance and width when the second half began.
    before: (f32, f32),
}

#[derive(Clone, Copy, Debug)]
struct GuideHand {
    position: Vec3,
    orientation: Quat,
    shown: f32,
    act_down: f32,
}

/// What the laser is on.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Target {
    Card(Option<Button>),
    Keyboard([f32; 2]),
    Dock([f32; 2]),
    Bubble,
    Screen([f32; 2]),
}

#[derive(Clone, Copy, Debug)]
struct Hit {
    target: Target,
    point: Vec3,
    distance: f32,
}

/// What the user did this frame.
#[derive(Clone, Copy, Debug, Default)]
struct Gestures {
    stick_fired: bool,
    stick_tap: bool,
    /// Let go between a tap and a hold.
    stick_short: bool,
    menu_tap: bool,
    menu_double: bool,
    drag_start: bool,
    drag_end: bool,
    trigger: bool,
    trigger_rising: bool,
}

pub(crate) struct Tour {
    painter: Painter,
    keyboard_layout: KeyboardLayout,
    language: Language,
    anchor: Option<(RigidPose, ReferenceSpaceGeneration)>,
    phase: Phase,
    /// The second half of a lesson.
    second: bool,
    clock: f32,
    since: f32,
    done_at: Option<f32>,
    hint_until: f32,
    /// 1.0 while the user acts; the guide's controller steps back.
    busy: f32,
    waited: f32,

    gate: InputGate,
    /// Whatever is held right now does not count until let go.
    swallow: bool,
    stick: HoldGesture,
    stick_ring: Option<f32>,
    menu_button: MenuButton,
    menu_held: bool,
    skip: HoldGesture,
    skip_ring: f32,
    triggers: [TriggerLatch; 2],
    grips: [bool; 2],
    hand: usize,
    hit: Option<Hit>,
    held: [Option<ControllerInputSnapshot>; 2],
    aims: [Option<RigidPose>; 2],
    bare_hands: bool,
    menu_hold_s: f32,

    menu_open: bool,
    screen_on: bool,
    screen: Vec3,
    screen_width: f32,
    grab: Option<Grab>,
    dock: DockPresence,
    dock_frame: DockFrame,
    dock_hovered: [Option<u16>; 2],
    workspace: u16,
    keyboard: KeyboardState,
    typed: u8,
    text: String,
    drag: Vec3,
    drag_from: Option<(Vec3, Vec3)>,
    dark: bool,
    zen: bool,

    /// The whole guide over the game, 0 to 1.
    fade: f32,
    /// What is in the room, after it moved round the user.
    content: f32,
    away_s: f32,
    screen_shown: f32,
    keyboard_shown: f32,
    bubble_shown: f32,
    floor_shown: f32,
    light: f32,
    /// The cube on show is the painted sky.
    zen_cube: bool,
    drag_shown: Vec3,
    guides: [GuideHand; 2],
    act: Option<Act>,
}

fn approach(value: &mut f32, target: f32, rate: f32) {
    *value += (target - *value) * rate;
    if (target - *value).abs() < 0.002 {
        *value = target;
    }
}

/// Upright at `position`, its front turned to `eye`.
fn facing(position: Vec3, eye: Vec3) -> RigidPose {
    geometry::billboard(position, eye).unwrap_or(RigidPose {
        position,
        orientation: [0.0, 0.0, 0.0, 1.0],
    })
}

/// Turn of a controller at `from` that points its -Z at `to`.
fn pointing(from: Vec3, to: Vec3) -> Quat {
    // A quad faces +Z: seen from the other side it is a pointer.
    let away = geometry::sub(geometry::scale(from, 2.0), to);
    facing(from, away).orientation
}

fn compose(outer: RigidPose, inner: RigidPose) -> RigidPose {
    RigidPose {
        position: geometry::add(
            outer.position,
            geometry::rotate(outer.orientation, inner.position),
        ),
        orientation: geometry::normalize_quat(geometry::mul_quat(
            outer.orientation,
            inner.orientation,
        )),
    }
}

fn into_space(space: RigidPose, pose: RigidPose) -> RigidPose {
    let back = geometry::conjugate(space.orientation);
    RigidPose {
        position: geometry::rotate(back, geometry::sub(pose.position, space.position)),
        orientation: geometry::normalize_quat(geometry::mul_quat(back, pose.orientation)),
    }
}

/// Place of the pixel `at` of a quad.
fn on_quad(pose: RigidPose, size: [f32; 2], at: [f32; 2], pixels: [u32; 2]) -> Vec3 {
    let local = [
        (at[0] / pixels[0] as f32 - 0.5) * size[0],
        (0.5 - at[1] / pixels[1] as f32) * size[1],
        0.0,
    ];
    geometry::add(pose.position, geometry::rotate(pose.orientation, local))
}

fn height(width: f32, pixels: [u32; 2]) -> f32 {
    width * pixels[1] as f32 / pixels[0] as f32
}

fn pressed(input: Option<ControllerInputSnapshot>, mask: u64) -> bool {
    input.is_some_and(|input| u64::from(input.buttons_pressed) & mask != 0)
}

impl Tour {
    pub(crate) fn new(
        appearance: Appearance,
        language: Language,
        keyboard_layout: KeyboardLayout,
    ) -> std::io::Result<Self> {
        let hidden = GuideHand {
            position: [0.0, -0.2, -1.0],
            orientation: geometry::pitch_rotation(0.9),
            shown: 0.0,
            act_down: 0.0,
        };
        Ok(Self {
            painter: Painter::spawn(appearance)?,
            keyboard_layout,
            language,
            anchor: None,
            phase: Phase::Welcome,
            second: false,
            clock: 0.0,
            since: 0.0,
            done_at: None,
            hint_until: 0.0,
            busy: 0.0,
            waited: 0.0,
            gate: InputGate::default(),
            swallow: true,
            stick: HoldGesture::default(),
            stick_ring: None,
            menu_button: MenuButton::new(true),
            menu_held: false,
            skip: HoldGesture::default(),
            skip_ring: 0.0,
            triggers: [TriggerLatch::default(); 2],
            grips: [false; 2],
            hand: RIGHT,
            hit: None,
            held: [None; 2],
            aims: [None; 2],
            bare_hands: false,
            menu_hold_s: 1.0,
            menu_open: false,
            screen_on: false,
            screen: SCREEN_AT.0,
            screen_width: SCREEN_AT.1,
            grab: None,
            dock: DockPresence::new(),
            dock_frame: DockFrame::HIDDEN,
            dock_hovered: [None; 2],
            workspace: 1,
            keyboard: Self::new_keyboard(keyboard_layout, language),
            typed: 0,
            text: String::new(),
            drag: [0.0; 3],
            drag_from: None,
            dark: false,
            zen: false,
            fade: 0.0,
            content: 0.0,
            away_s: 0.0,
            screen_shown: 0.0,
            keyboard_shown: 0.0,
            bubble_shown: 0.0,
            floor_shown: 1.0,
            light: 1.0,
            zen_cube: false,
            drag_shown: [0.0; 3],
            guides: [hidden; 2],
            act: None,
        })
    }

    fn new_keyboard(layout: KeyboardLayout, language: Language) -> KeyboardState {
        let mut keyboard = KeyboardState::new();
        keyboard.set_keyboard_layout(layout);
        keyboard.set_ui_language(language);
        keyboard
    }

    /// The real menu is open because of the first lesson.
    pub(crate) fn has_menu_open(&self) -> bool {
        self.menu_open
    }

    /// Where the real menu goes during its lesson.
    pub(crate) fn menu_pose(&self) -> Option<RigidPose> {
        let (anchor, _) = self.anchor?;
        Some(compose(anchor, facing(MENU_AT, [0.0, -0.04, 0.0])))
    }

    /// Fully up: the game and the PC's screen can go.
    #[cfg(test)]
    pub(crate) fn covers(&self) -> bool {
        self.fade >= 1.0 && self.phase != Phase::Leaving
    }

    fn lesson(&self) -> Option<Lesson> {
        match self.phase {
            Phase::Lesson(lesson) => Some(lesson),
            _ => None,
        }
    }

    // ------------------------------------------------------------ The course

    /// Something else took the headset (an alarm, pairing, sleep): the lesson
    /// starts over, in front of the user, when the guide is back.
    pub(crate) fn pause(&mut self) {
        self.anchor = None;
        self.content = 0.0;
        self.menu_open = false;
        let phase = self.phase;
        self.enter(phase);
    }

    /// Everything as `phase` needs it, also when the one before was skipped.
    fn enter(&mut self, phase: Phase) {
        self.phase = phase;
        self.second = false;
        self.since = self.clock;
        self.done_at = None;
        self.hint_until = 0.0;
        self.busy = 0.0;
        self.let_go();
        self.drag = [0.0; 3];
        let lesson = self.lesson();
        self.screen_on = lesson.is_some_and(|lesson| lesson.index() >= Lesson::Move.index());
        self.dark = false;
        self.zen = matches!(phase, Phase::End) || (self.zen && phase == Phase::Leaving);
        self.workspace = 1;
        self.typed = 0;
        self.text.clear();
        self.keyboard = Self::new_keyboard(self.keyboard_layout, self.language);
        self.dock.reset();
        self.dock_frame = DockFrame::HIDDEN;
        self.dock_hovered = [None; 2];
    }

    /// Drops every gesture; what is held counts again once let go.
    fn let_go(&mut self) {
        self.swallow = true;
        self.stick.reset();
        self.stick_ring = None;
        self.skip.reset();
        self.skip_ring = 0.0;
        self.menu_button.reset(false);
        self.menu_held = false;
        self.triggers = [TriggerLatch::default(); 2];
        self.grips = [false; 2];
        self.grab = None;
        self.drag_from = None;
        self.hit = None;
    }

    fn begin_second_half(&mut self) {
        self.second = true;
        self.since = self.clock;
        self.hint_until = 0.0;
    }

    fn wrong(&mut self) {
        self.hint_until = self.clock + HINT_S;
    }

    fn advance(&mut self) {
        let next = match self.phase {
            Phase::Welcome => Phase::Lesson(Lesson::Menu),
            Phase::Lesson(lesson) => lesson.next().map_or(Phase::End, Phase::Lesson),
            Phase::End | Phase::Leaving => Phase::Leaving,
        };
        self.enter(next);
    }

    fn skip_part(&mut self) {
        match self.phase {
            Phase::Lesson(_) => self.advance(),
            _ => self.enter(Phase::Leaving),
        }
    }

    // ------------------------------------------------------------- One frame

    /// Asks for the first pictures and says whether they are here.
    pub(crate) fn prepare(&mut self, dt: f32, calm: bool) -> Readiness {
        if self.painter.pictures().ready() {
            return Readiness::Ready;
        }
        self.want(calm);
        self.waited += dt.clamp(0.0, 0.1);
        if self.waited > PAINT_WAIT_S {
            Readiness::Failed
        } else {
            Readiness::Painting
        }
    }

    pub(crate) fn step(&mut self, input: &TourInput) -> TourStep {
        let mut step = TourStep::default();
        let dt = input.dt.clamp(0.0, 0.1);
        self.bare_hands = input.bare_hands;
        self.menu_hold_s = input.menu_hold.threshold_ns as f32 * 1e-9;
        if self.language != input.language {
            self.language = input.language;
            self.keyboard.set_ui_language(input.language);
        }
        self.dock.set_reduce_motion(input.calm);
        let Some(head) = input.head.filter(|_| input.focused) else {
            // The headset is off or a system menu has the controllers: all
            // waits as it was.
            self.let_go();
            self.aims = [None; 2];
            self.held = [None; 2];
            return step;
        };
        let rate = move |speed: f32| 1.0 - (-dt * if input.calm { 40.0 } else { speed }).exp();
        self.place(head, input.generation, dt);
        let Some((anchor, _)) = self.anchor else {
            return step;
        };
        self.clock += dt;
        self.busy = (self.busy - dt * 1.1).max(0.0);
        let leaving = self.phase == Phase::Leaving;
        let to = if leaving { 0.0 } else { 1.0 };
        self.fade = if self.fade < to {
            (self.fade + dt / FADE_S).min(to)
        } else {
            (self.fade - dt / FADE_S).max(to)
        };
        self.content = (self.content + dt / 0.3).min(1.0);

        self.aims = input.aim.map(|aim| aim.map(|aim| into_space(anchor, aim)));
        if leaving {
            let any = |c: ControllerInputSnapshot| c.buttons_pressed != 0 || c.trigger > 0.05;
            step.finished = self.fade <= 0.0 && !input.inputs.iter().flatten().any(|c| any(*c));
            self.held = input.inputs;
            self.settle(rate, input.zen_ready);
            return step;
        }
        let swallow = std::mem::take(&mut self.swallow);
        let inputs = self.gate.forward(input.inputs, swallow);
        self.held = inputs;
        let did = self.gestures(input, inputs);
        self.point(did, &mut step);

        let button = match self.hit.map(|hit| hit.target) {
            Some(Target::Card(button)) if did.trigger_rising => button,
            _ => None,
        };
        let skip = self.skip.update(
            input.now_ns,
            pressed(inputs[RIGHT], touch_plus_buttons::A),
            SKIP_TIMING,
        );
        self.skip_ring = skip.ring.unwrap_or(0.0);
        if skip.fired {
            step.haptics.push((RIGHT, 0.3, 20));
            self.enter(Phase::Leaving);
        } else if skip.short_press || button == Some(Button::Skip) {
            self.skip_part();
        } else if button == Some(Button::Start) {
            step.haptics.push((self.hand, 0.3, 14));
            self.advance();
        } else if let Some(lesson) = self.lesson() {
            self.study(lesson, did, inputs, input, dt, &mut step);
        }

        let menu = self.menu_wanted();
        if menu != self.menu_open {
            self.menu_open = menu;
            step.menu = Some(menu);
        }
        step.wants_zen_sky = self
            .lesson()
            .is_some_and(|lesson| lesson.index() >= Lesson::Typing.index())
            || self.phase == Phase::End;
        self.play(input.calm, dt);
        self.settle(rate, input.zen_ready);
        self.want(input.calm);
        step
    }

    fn menu_wanted(&self) -> bool {
        self.lesson() == Some(Lesson::Menu) && self.second && self.done_at.is_none()
    }

    /// The room stands in front of the user and comes round when they leave.
    fn place(&mut self, head: RigidPose, generation: ReferenceSpaceGeneration, dt: f32) {
        if let Some((anchor, placed)) = self.anchor {
            let local = into_space(anchor, head);
            let ahead = geometry::rotate(local.orientation, [0.0, 0.0, -1.0]);
            let turned = ahead[0].atan2(-ahead[2]).abs();
            let away = turned > AWAY_YAW || geometry::length(local.position) > AWAY_M;
            let hands_full = self.grab.is_some() || self.drag_from.is_some();
            self.away_s = if away && !hands_full {
                self.away_s + dt
            } else {
                0.0
            };
            if placed == generation && self.away_s < AWAY_S {
                return;
            }
            self.content = 0.0;
        }
        self.away_s = 0.0;
        self.anchor = Some((
            RigidPose {
                position: head.position,
                orientation: geometry::place_in_gaze(head, 1.0, 0.0).orientation,
            },
            generation,
        ));
    }

    fn gestures(
        &mut self,
        input: &TourInput,
        inputs: [Option<ControllerInputSnapshot>; 2],
    ) -> Gestures {
        let mut did = Gestures::default();
        let stick = pressed(inputs[RIGHT], touch_plus_buttons::THUMBSTICK_CLICK);
        let hold = self.stick.update(input.now_ns, stick, input.menu_hold);
        did.stick_fired = hold.fired;
        did.stick_tap = hold.short_press;
        did.stick_short = !stick && self.stick_ring.is_some();
        self.stick_ring = hold.ring;

        self.menu_held = pressed(inputs[LEFT], touch_plus_buttons::MENU);
        for event in self
            .menu_button
            .update(input.now_ns, self.menu_held)
            .into_iter()
            .flatten()
        {
            match event {
                MenuButtonEvent::Tap => did.menu_tap = true,
                MenuButtonEvent::DoubleTap => did.menu_double = true,
                MenuButtonEvent::DragStart => did.drag_start = true,
                MenuButtonEvent::DragEnd => did.drag_end = true,
            }
        }

        // One laser: the hand that presses takes it.
        if self.aims[self.hand].is_none() && self.aims[1 - self.hand].is_some() {
            self.hand = 1 - self.hand;
        }
        for hand in [LEFT, RIGHT] {
            let (trigger, rising) =
                self.triggers[hand].update(inputs[hand].map_or(0.0, |input| input.trigger));
            let grip = inputs[hand].map_or(0.0, |input| input.grip);
            let was = self.grips[hand];
            self.grips[hand] = grip >= if was { GRAB_RELEASE } else { GRAB_PRESS };
            let gripped = self.grips[hand] && !was;
            if (rising || gripped) && self.grab.is_none() && self.aims[hand].is_some() {
                self.hand = hand;
            }
            if hand == self.hand {
                did.trigger = trigger;
                did.trigger_rising = rising;
            }
        }
        if stick || self.menu_held || self.grab.is_some() {
            self.busy = 1.0;
        }
        did
    }

    // --------------------------------------------------------- What is where

    fn screen_quad(&self) -> (RigidPose, [f32; 2]) {
        let grow = 0.94 + 0.06 * self.screen_shown;
        let width = self.screen_width * grow;
        (
            facing(self.screen, [0.0; 3]),
            [width, height(width, SCREEN_PX)],
        )
    }

    fn screen_shape(&self) -> DesktopShape {
        let (pose, size) = self.screen_quad();
        DesktopShape::Quad { pose, size }
    }

    fn card_quad() -> (RigidPose, [f32; 2]) {
        (
            facing(CARD_AT, [0.0; 3]),
            [CARD_WIDTH_M, height(CARD_WIDTH_M, CARD_PX)],
        )
    }

    fn keyboard_quad(&self) -> (RigidPose, [f32; 2]) {
        let at = geometry::add(KEYBOARD_AT, [0.0, -0.03 * (1.0 - self.keyboard_shown), 0.0]);
        (
            facing(at, [0.0; 3]),
            [
                KEYBOARD_WIDTH_M,
                KEYBOARD_WIDTH_M / keyboard::KEYBOARD_ASPECT,
            ],
        )
    }

    const KEYBOARD_PX: [u32; 2] = [keyboard::KEYBOARD_WIDTH, keyboard::KEYBOARD_HEIGHT];

    fn workspaces(&self) -> [DesktopWorkspace; 3] {
        [1, 2, 3].map(|id| DesktopWorkspace {
            id,
            windows: 1,
            visible: id == self.workspace,
            focused: id == self.workspace,
        })
    }

    fn point(&mut self, did: Gestures, step: &mut TourStep) {
        let before = self.hit.map(|hit| hit.target);
        self.hit = None;
        let Some(aim) = self.aims[self.hand].filter(|_| !self.menu_open) else {
            return;
        };
        let direction = geometry::rotate(aim.orientation, [0.0, 0.0, -1.0]);
        let mut best = None::<Hit>;
        let mut offer = |target: Target, point: Vec3, distance: f32| {
            if best.is_none_or(|hit| distance < hit.distance) {
                best = Some(Hit {
                    target,
                    point,
                    distance,
                });
            }
        };
        let quad = |(pose, size): (RigidPose, [f32; 2])| {
            geometry::ray_hit_quad(aim.position, direction, pose, size).filter(|hit| hit.inside)
        };
        let card = Self::card_quad();
        if let Some(hit) = quad(card) {
            let [x, y] = geometry::local_to_pixel(hit.local, card.1, CARD_PX);
            let at = Point::new(x, y);
            let button = if self.phase == Phase::Welcome && art::START.contains(at) {
                Some(Button::Start)
            } else {
                art::SKIP.contains(at).then_some(Button::Skip)
            };
            offer(Target::Card(button), hit.point, hit.distance);
        }
        if self.keyboard_shown > 0.5 {
            let place = self.keyboard_quad();
            if let Some(hit) = quad(place) {
                let pixel = geometry::local_to_pixel(hit.local, place.1, Self::KEYBOARD_PX);
                offer(Target::Keyboard(pixel), hit.point, hit.distance);
            }
        }
        if self.screen_shown > 0.5 {
            if self.dock_frame.accepts_input {
                if let Some((hit, pixel)) = DockPlacement::beside(self.screen_shape()).hit(
                    aim.position,
                    direction,
                    self.dock_frame.reveal,
                ) {
                    offer(Target::Dock(pixel), hit.point, hit.distance);
                }
            }
            let place = self.screen_quad();
            if let Some(hit) = quad(place) {
                let uv = geometry::local_to_pixel(hit.local, place.1, [1, 1]);
                offer(Target::Screen(uv), hit.point, hit.distance);
            }
        }
        if self.bubble_shown > 0.5 {
            let (pose, diameter) = zen::bubble_beside(self.screen_shape());
            let hit = geometry::ray_hit_quad(aim.position, direction, pose, [diameter; 2])
                .filter(|hit| hit.local[0].hypot(hit.local[1]) <= diameter * 0.5);
            if let Some(hit) = hit {
                offer(Target::Bubble, hit.point, hit.distance);
            }
        }
        self.hit = best;
        let new_place = match (before, best.map(|hit| hit.target)) {
            (Some(Target::Card(was)), Some(Target::Card(now))) => now.is_some() && now != was,
            (_, Some(Target::Card(now))) => now.is_some(),
            (was, Some(Target::Bubble)) => was != Some(Target::Bubble),
            _ => false,
        };
        if new_place && !did.trigger {
            step.haptics.push((self.hand, 0.1, 5));
        }
    }

    // ----------------------------------------------------------- The lessons

    fn study(
        &mut self,
        lesson: Lesson,
        did: Gestures,
        inputs: [Option<ControllerInputSnapshot>; 2],
        input: &TourInput,
        dt: f32,
        step: &mut TourStep,
    ) {
        if let Some(done_at) = self.done_at {
            let pause = match lesson {
                Lesson::Zen => DONE_ZEN_S,
                _ if lesson_text(lesson, self.language).note.is_some() => DONE_NOTE_S,
                _ => DONE_S,
            };
            if lesson == Lesson::Workspaces {
                self.step_dock(did, input, dt, step);
            }
            if self.clock - done_at > pause {
                self.advance();
            }
            return;
        }
        let done = match lesson {
            Lesson::Menu => {
                if self.second {
                    did.stick_fired || did.stick_tap
                } else {
                    if did.stick_fired {
                        self.begin_second_half();
                    } else if did.stick_tap || did.stick_short {
                        self.wrong();
                    }
                    false
                }
            }
            Lesson::Monitor => {
                if did.drag_start {
                    self.wrong();
                }
                self.screen_on |= did.menu_tap || did.menu_double;
                self.screen_on
            }
            Lesson::Move => self.move_screen(inputs, dt, step),
            Lesson::Workspaces => {
                let switched = self.step_dock(did, input, dt, step);
                step.keep_dock_dwell |= switched;
                switched
            }
            Lesson::Typing => self.type_letters(did, dt, step),
            Lesson::Space => self.drag_space(did),
            Lesson::Zen => {
                if !self.second {
                    if did.stick_fired || did.stick_short {
                        self.wrong();
                    } else if did.stick_tap {
                        self.dark = true;
                        self.begin_second_half();
                        step.haptics.push((RIGHT, 0.45, 36));
                    }
                    false
                } else {
                    let on_bubble = self.hit.is_some_and(|hit| hit.target == Target::Bubble);
                    self.zen |= did.trigger_rising && on_bubble;
                    self.zen
                }
            }
        };
        if done {
            self.done_at = Some(self.clock);
            self.hint_until = 0.0;
            self.grab = None;
            let hand = match lesson {
                Lesson::Monitor | Lesson::Space => LEFT,
                Lesson::Menu => RIGHT,
                _ => self.hand,
            };
            // The menu that closes already taps the hand.
            if lesson != Lesson::Menu {
                step.haptics.push((hand, 0.4, 24));
            }
            step.keep_typing |= lesson == Lesson::Typing;
        }
    }

    fn move_screen(
        &mut self,
        inputs: [Option<ControllerInputSnapshot>; 2],
        dt: f32,
        step: &mut TourStep,
    ) -> bool {
        let hand = self.grab.map_or(self.hand, |grab| grab.hand);
        let Some(aim) = self.aims[hand].filter(|_| self.grips[hand]) else {
            self.grab = None;
            return false;
        };
        let Some(mut grab) = self.grab else {
            if let Some(hit) = self
                .hit
                .filter(|hit| matches!(hit.target, Target::Screen(_)))
            {
                self.grab = Some(Grab {
                    hand,
                    distance: hit.distance,
                    offset: geometry::sub(hit.point, self.screen),
                    from: self.screen,
                    before: (hit.distance, self.screen_width),
                });
                step.haptics.push((hand, 0.22, 10));
            }
            return false;
        };
        let stick = inputs[hand].map_or([0.0; 2], |input| input.thumbstick);
        // The same dead zone and speeds as the real screen.
        let push = stick.map(|axis| axis.signum() * ((axis.abs() - 0.25) / 0.75).max(0.0));
        grab.distance = (grab.distance + push[1] * super::GRAB_DISTANCE_SPEED * dt).clamp(0.7, 2.6);
        let width = (self.screen_width + push[0] * super::GRAB_RESIZE_SPEED * dt).clamp(0.5, 1.9);
        grab.offset = geometry::scale(grab.offset, width / self.screen_width);
        self.screen_width = width;
        let direction = geometry::rotate(aim.orientation, [0.0, 0.0, -1.0]);
        let held = geometry::add(aim.position, geometry::scale(direction, grab.distance));
        let place = geometry::sub(held, grab.offset);
        // Never on top of the user, nor behind them.
        if geometry::length(place) > 0.5 {
            self.screen = place;
        }
        if !self.second && geometry::length(geometry::sub(self.screen, grab.from)) > 0.17 {
            self.begin_second_half();
            grab.before = (grab.distance, self.screen_width);
        }
        self.grab = Some(grab);
        self.second
            && ((grab.distance - grab.before.0).abs() > 0.14
                || (self.screen_width - grab.before.1).abs() > 0.12)
    }

    /// The real dock beside the practice screen. `true` when it switched.
    fn step_dock(
        &mut self,
        did: Gestures,
        input: &TourInput,
        dt: f32,
        step: &mut TourStep,
    ) -> bool {
        let workspaces = self.workspaces();
        let cards = workspace_dock::layout(&workspaces);
        let mut hovered = [None; 2];
        let mut wake = false;
        match self.hit.map(|hit| hit.target) {
            Some(Target::Dock(pixel)) => {
                wake = true;
                hovered[self.hand] =
                    workspace_dock::hit_test(&cards, pixel, self.dock_hovered[self.hand]);
            }
            Some(Target::Screen(uv)) => {
                wake = DockPlacement::beside(self.screen_shape()).wakes(uv);
            }
            _ => {}
        }
        if wake {
            self.busy = 1.0;
        }
        if hovered[self.hand].is_some() && hovered != self.dock_hovered {
            step.haptics.push((self.hand, 0.1, 5));
        }
        self.dock_hovered = hovered;
        let mut trigger_rising = [false; 2];
        trigger_rising[self.hand] = did.trigger_rising;
        let shows = self.act.as_ref().is_some_and(|act| act.opens_dock);
        self.dock_frame = self.dock.step(
            DockInput {
                available: self.screen_shown > 0.5,
                suppressed: false,
                dwell_enabled: true,
                wake: wake || shows,
                hovered,
                trigger_rising,
            },
            Some(self.workspace),
            dt,
            input.now_ns as f64 * 1e-9,
        );
        let Some(id) = self.dock_frame.switch_to else {
            return false;
        };
        self.workspace = id;
        step.haptics.push((self.hand, 0.35, 18));
        true
    }

    fn type_letters(&mut self, did: Gestures, dt: f32, step: &mut TourStep) -> bool {
        let pixel = match self.hit.map(|hit| hit.target) {
            Some(Target::Keyboard(pixel)) => Some(pixel),
            _ => None,
        };
        // Of the top bar, only the pencil works here, and only with the
        // trigger: resting on it must not switch it off again.
        let allowed = pixel.filter(|at| {
            keyboard::top_bar_buttons(keyboard::KeyboardMode::Pc)
                .into_iter()
                .find(|(rect, _)| rect.contains(Point::new(at[0], at[1])))
                .is_none_or(|(_, action)| {
                    action == KeyboardTopAction::ToggleDwell
                        && (did.trigger || !self.keyboard.dwell_enabled())
                })
        });
        let was_on = self.keyboard.dwell_enabled();
        let result = self
            .keyboard
            .update_with_dwell(self.hand, allowed, did.trigger, dt);
        if result.key_pressed_haptic {
            step.haptics.push((self.hand, 0.28, 12));
        } else if result.key_hovered_haptic {
            step.haptics.push((self.hand, 0.09, 5));
        }
        for (code, down) in result.events {
            if !down {
                continue;
            }
            if code == keyboard::KEY_BACKSPACE {
                self.text.pop();
            } else if let Some(typed) = keyboard::plain_text(self.keyboard.keyboard_layout(), code)
            {
                self.text.push_str(typed);
                let extra = self.text.chars().count().saturating_sub(14);
                self.text = self.text.chars().skip(extra).collect();
                if was_on && !did.trigger {
                    self.typed = self.typed.saturating_add(1);
                    self.busy = 1.0;
                }
            }
        }
        let on = self.keyboard.dwell_enabled();
        if on && !self.second {
            self.begin_second_half();
        } else if !on && self.second {
            // The pencil again: back to the start.
            self.second = false;
            self.since = self.clock;
        }
        self.typed >= 4
    }

    fn drag_space(&mut self, did: Gestures) -> bool {
        let hand = self.aims[LEFT].map(|aim| aim.position);
        if did.drag_start {
            self.drag_from = hand.map(|hand| (hand, self.drag));
        }
        if let (Some((from, base)), Some(hand)) = (self.drag_from, hand) {
            let moved = geometry::add(base, geometry::sub(hand, from));
            self.drag = moved.map(|v| v.clamp(-1.4, 1.4));
        }
        if did.drag_end {
            self.drag_from = None;
            if !self.second && geometry::length(self.drag) > 0.12 {
                self.begin_second_half();
            }
        }
        if did.menu_tap && !self.second {
            self.wrong();
        }
        if did.menu_double {
            self.drag = [0.0; 3];
            return self.second;
        }
        false
    }

    // ------------------------------------------------------------- The guide

    /// Moves the see-through controllers.
    fn play(&mut self, calm: bool, dt: f32) {
        let ends = matches!(self.phase, Phase::Welcome | Phase::End);
        let act = self
            .lesson()
            .filter(|_| self.done_at.is_none() && !self.bare_hands)
            .map(|lesson| self.act_now(lesson, calm));
        let fast = |speed: f32| 1.0 - (-dt * if calm { 60.0 } else { speed }).exp();
        for hand in [LEFT, RIGHT] {
            let right = hand == RIGHT;
            let guide = &mut self.guides[hand];
            if ends {
                let side = if right { 1.0 } else { -1.0 };
                let sway = if calm {
                    0.0
                } else {
                    (self.clock * 0.7).sin() * 9.0
                };
                let place = [side * 0.23, -0.2, -0.98];
                let turn = geometry::mul_quat(
                    geometry::yaw_rotation((sway - side * 8.0).to_radians()),
                    geometry::pitch_rotation(52_f32.to_radians()),
                );
                guide.position = geometry::lerp_vec3(guide.position, place, fast(7.0));
                guide.orientation = geometry::nlerp(guide.orientation, turn, fast(7.0));
                approach(&mut guide.shown, 1.0, fast(6.0));
                approach(&mut guide.act_down, 0.8, fast(12.0));
                continue;
            }
            let Some(act) = act.as_ref().filter(|act| act.right == right) else {
                approach(&mut guide.shown, 0.0, fast(12.0));
                continue;
            };
            if guide.shown < 0.03 {
                guide.position = geometry::add(act.position, [0.0, -0.05, 0.0]);
            }
            let light = if self.busy > 0.05 { GUIDE_DIMMED } else { 1.0 };
            approach(&mut guide.shown, light, fast(7.0));
            approach(
                &mut guide.act_down,
                if act.down { 1.0 } else { 0.8 },
                fast(18.0),
            );
            guide.position = geometry::lerp_vec3(guide.position, act.position, fast(11.0));
            let turn = match act.turn {
                Turn::Show { pitch, yaw } => geometry::mul_quat(
                    geometry::yaw_rotation(yaw.to_radians()),
                    geometry::pitch_rotation(pitch.to_radians()),
                ),
                Turn::PointAt(place) => pointing(guide.position, place),
            };
            guide.orientation = geometry::nlerp(guide.orientation, turn, fast(9.0));
        }
        self.act = act;
    }

    fn act_now(&self, lesson: Lesson, calm: bool) -> Act {
        let (screen, size) = self.screen_quad();
        let on_screen = |u: f32, v: f32| on_quad(screen, size, [u, v], [1, 1]);
        let (keys, keys_size) = self.keyboard_quad();
        let on_keys = |at: Point| on_quad(keys, keys_size, [at.x, at.y], Self::KEYBOARD_PX);
        let layout = keyboard::build_layout_for(false);
        let key = |code: u16| {
            layout
                .iter()
                .find(|key| key.kind == keyboard::KeyKind::Normal(code))
                .map_or(keys.position, |key| on_keys(key.rect.center()))
        };
        let pencil = keyboard::top_bar_buttons(keyboard::KeyboardMode::Pc)
            .into_iter()
            .find(|(_, action)| *action == KeyboardTopAction::ToggleDwell)
            .map_or(keys.position, |(rect, _)| on_keys(rect.center()));
        let cards = workspace_dock::layout(&self.workspaces());
        let goal = if self.workspace == 2 { 3 } else { 2 };
        let number = DockPlacement::beside(self.screen_shape())
            .quad(1.0)
            .zip(cards.iter().find(|card| card.workspace.id == goal))
            .map_or(screen.position, |((pose, size, _), card)| {
                let at = card.rect.center();
                let pixels = [workspace_dock::DOCK_WIDTH, workspace_dock::DOCK_HEIGHT];
                on_quad(pose, size, [at.x, at.y], pixels)
            });
        let stage = Stage {
            menu_open: self.menu_open,
            calm,
            dock_busy: self.busy > 0.5,
            screen: self.screen,
            bubble: zen::bubble_beside(self.screen_shape()).0.position,
            on_screen: &on_screen,
            number,
            pencil,
            letters: [
                key(keyboard::KEY_H),
                key(keyboard::KEY_O),
                key(keyboard::KEY_L),
                key(keyboard::KEY_A),
            ],
            keys: on_quad(keys, keys_size, [0.6, 0.5], [1, 1]),
        };
        act(lesson, self.second, self.clock - self.since, &stage)
    }

    /// Everything that fades or slides goes a bit further.
    fn settle(&mut self, rate: impl Fn(f32) -> f32, zen_ready: bool) {
        let lesson = self.lesson();
        let on = |yes: bool| if yes { 1.0 } else { 0.0 };
        approach(&mut self.screen_shown, on(self.screen_on), rate(9.0));
        approach(
            &mut self.keyboard_shown,
            on(lesson == Some(Lesson::Typing)),
            rate(10.0),
        );
        approach(&mut self.bubble_shown, on(self.dark), rate(8.0));
        let still = self.dark || self.zen || self.zen_cube;
        approach(&mut self.floor_shown, on(!still), rate(5.0));
        // The room goes dark, and in the dark the painted sky takes its place.
        let change = self.zen != self.zen_cube;
        let light = if change {
            0.0
        } else if self.dark && !self.zen {
            0.05
        } else {
            1.0
        };
        approach(
            &mut self.light,
            light,
            rate(if self.zen { 4.0 } else { 6.0 }),
        );
        if change && self.light <= 0.01 && (zen_ready || !self.zen) {
            self.zen_cube = self.zen;
        }
        self.drag_shown = geometry::lerp_vec3(
            self.drag_shown,
            self.drag,
            rate(if self.menu_held { 22.0 } else { 7.0 }),
        );
        // Moved by hand it stays where it was left; other lessons have it at
        // its place.
        if lesson != Some(Lesson::Move) {
            let (place, width) = if lesson == Some(Lesson::Typing) {
                SCREEN_TYPING
            } else {
                SCREEN_AT
            };
            self.screen = geometry::lerp_vec3(self.screen, place, rate(6.0));
            self.screen_width += (width - self.screen_width) * rate(6.0);
        }
    }

    // --------------------------------------------------------------- Showing

    /// Tells the painter what the card, the screen and the tag say now.
    fn want(&mut self, calm: bool) {
        let language = self.language;
        let say = |word: Word| word.text(language).to_owned();
        let (title, line, lesson, start, skip) = match self.phase {
            Phase::Lesson(lesson) => {
                let text = lesson_text(lesson, language);
                let then = text.then.filter(|_| self.second);
                let line = if self.done_at.is_some() {
                    text.note
                        .or(then.map(|(_, line)| line))
                        .unwrap_or(text.line)
                } else if self.clock < self.hint_until {
                    text.hint.unwrap_or(text.line)
                } else {
                    then.map_or(text.line, |(_, line)| line)
                };
                (
                    then.and_then(|(title, _)| title)
                        .unwrap_or(text.title)
                        .to_owned(),
                    with_hold(line, self.menu_hold_s, language),
                    Some(lesson),
                    None,
                    Word::Skip,
                )
            }
            Phase::Welcome => (
                say(Word::WelcomeTitle),
                say(Word::WelcomeLine),
                None,
                Some(Word::Start),
                Word::LeaveGuide,
            ),
            Phase::End | Phase::Leaving => (
                say(Word::EndTitle),
                say(Word::EndLine),
                None,
                None,
                Word::Close,
            ),
        };
        if self.phase == Phase::Leaving {
            // It fades with whatever it was saying.
            return;
        }
        let line = if self.bare_hands {
            say(Word::TakeControllers)
        } else {
            line
        };
        self.painter.show(Wanted {
            language,
            card: Card {
                language,
                title,
                line,
                start,
                skip,
                lesson,
                good: self.done_at.is_some(),
                hovered: match self.hit.map(|hit| hit.target) {
                    Some(Target::Card(button)) => button,
                    _ => None,
                },
                skip_held: (self.skip_ring * f32::from(art::SKIP_STEPS)).round() as u8,
            },
            screen: Screen {
                workspace: self.workspace,
                text: self.text.clone(),
            },
            tag: self.act.as_ref().and_then(|act| act.tag),
            calm,
        });
    }

    /// Latest picture of the tag, for its own layer.
    pub(crate) fn tag_image(&mut self) -> Option<Arc<OverlayImage>> {
        Some(self.painter.pictures().tag.clone()?.1)
    }

    /// Ring to paint: the user's own, or the one the guide shows.
    pub(crate) fn ring(&self) -> Option<f32> {
        self.stick_ring
            .or_else(|| self.act.as_ref().filter(|_| self.busy <= 0.05)?.ring)
    }

    pub(crate) fn dock_paint(&self) -> Option<DockPaint> {
        self.dock_frame
            .visible
            .then(|| DockPaint::new(workspace_dock::layout(&self.workspaces()), &self.dock_frame))
    }

    pub(crate) fn keyboard_visual(&self) -> Option<keyboard::KeyboardVisualState> {
        // Also before it shows: the picture is ready when it does.
        self.screen_on.then(|| self.keyboard.visual_state())
    }

    pub(crate) fn bubble(&self) -> zen_art::BubbleState {
        zen_art::BubbleState {
            hovered: self.hit.is_some_and(|hit| hit.target == Target::Bubble),
            leads_to: ZenScene::PaintedSky,
        }
    }

    /// The room, the panels, the lasers and the controllers of this frame.
    pub(crate) fn draw(
        &mut self,
        tag_layer: usize,
        ring_ready: bool,
        can_fade: bool,
        zen_sky: Option<&Arc<SkyCube>>,
        head: Option<RigidPose>,
        output: &mut OverlayFrameOutput,
    ) {
        let Some((anchor, _)) = self.anchor else {
            return;
        };
        let pictures = self.painter.pictures().clone();
        let (Some(sky), Some(images)) = (pictures.sky.clone(), pictures.scenery()) else {
            return;
        };
        if self.fade <= 0.0 {
            return;
        }
        let eye = head.map_or([0.0; 3], |head| into_space(anchor, head).position);
        let cube = zen_sky.filter(|_| self.zen_cube).cloned().unwrap_or(sky);
        output.hide_desktop = self.fade >= 0.5;
        output.sky = Some(SkyRequest {
            cube,
            orientation: anchor.orientation,
            light: self.light,
            opacity: self.fade.max(0.01),
            hide_projection: self.fade >= 1.0,
            scenery_images: images,
            scenery: self.scenery(anchor),
        });
        let shown = self.fade * self.content;
        let ok = |opacity: f32| {
            if can_fade {
                opacity > 0.01
            } else {
                opacity >= 0.5
            }
        };
        if self.dock_frame.visible {
            let placement = DockPlacement::beside(self.screen_shape());
            if let Some((pose, size, crop)) = placement.quad(self.dock_frame.reveal) {
                let quad = OverlayQuad::new(super::DOCK, compose(anchor, pose), size)
                    .with_crop(crop)
                    .with_opacity(self.screen_shown * shown);
                if ok(quad.opacity) {
                    output.quads.push(quad);
                }
            }
        }
        let mut panel = |layer, (pose, size): (RigidPose, [f32; 2]), opacity: f32| {
            if ok(opacity) {
                output.quads.push(
                    OverlayQuad::new(layer, compose(anchor, pose), size).with_opacity(opacity),
                );
            }
        };
        panel(
            super::KEYBOARD,
            self.keyboard_quad(),
            self.keyboard_shown * shown,
        );
        let (bubble, diameter) = zen::bubble_beside(self.screen_shape());
        panel(
            super::ZEN_BUBBLE,
            (bubble, [diameter * self.bubble_shown.max(0.2); 2]),
            self.bubble_shown * shown,
        );
        self.draw_controllers(anchor, shown, output);
        self.draw_lasers(anchor, eye, shown, output);
        self.draw_marks(
            anchor,
            eye,
            shown,
            tag_layer,
            ring_ready,
            pictures.tag.as_ref().map(|(tag, _)| *tag),
            output,
        );
    }

    fn scenery(&self, anchor: RigidPose) -> Vec<SceneryLayer> {
        let layer = |image: usize, pose: RigidPose, size: [f32; 2], opacity: f32| SceneryLayer {
            image,
            pose: compose(anchor, pose),
            shape: SceneryShape::Quad { size },
            opacity: opacity * self.content,
        };
        let flat = RigidPose {
            position: geometry::add(FLOOR_AT, self.drag_shown),
            orientation: geometry::pitch_rotation(-std::f32::consts::FRAC_PI_2),
        };
        let (screen, screen_size) = self.screen_quad();
        let (card, card_size) = Self::card_quad();
        let ends = match self.phase {
            Phase::End => self.guides[RIGHT].shown,
            _ => 0.0,
        };
        [
            layer(art::FLOOR, flat, [FLOOR_M; 2], self.floor_shown),
            layer(art::SCREEN, screen, screen_size, self.screen_shown),
            layer(
                art::LABELS,
                facing(LABELS_AT, [0.0, -0.2, 0.0]),
                [LABELS_WIDTH_M, height(LABELS_WIDTH_M, LABELS_PX)],
                ends,
            ),
            layer(art::CARD, card, card_size, 1.0),
        ]
        .into_iter()
        .filter(|layer| layer.opacity > 0.01)
        .collect()
    }

    /// Parts of the user's own controllers to light now, `[left, right]`.
    fn to_press(&self) -> [&'static [ControllerPart]; 2] {
        use ControllerPart as P;
        let second = self.second;
        let Some(lesson) = self.lesson().filter(|_| self.done_at.is_none()) else {
            return [&[], &[]];
        };
        match lesson {
            Lesson::Menu => [&[], &[P::Stick]],
            Lesson::Monitor | Lesson::Space => [&[P::Menu], &[]],
            Lesson::Move if second => [&[], &[P::Grip, P::Stick]],
            Lesson::Move => [&[], &[P::Grip]],
            Lesson::Typing if !second => [&[], &[P::Trigger]],
            Lesson::Zen if second => [&[], &[P::Trigger]],
            Lesson::Zen => [&[], &[P::Stick]],
            Lesson::Workspaces | Lesson::Typing => [&[], &[]],
        }
    }

    fn draw_controllers(&self, anchor: RigidPose, shown: f32, output: &mut OverlayFrameOutput) {
        use ControllerPart as P;
        let late = self.clock - self.since > LATE_S && self.busy <= 0.0;
        let pulse = if self.busy >= 1.0 {
            1.0
        } else if late {
            0.65 + 0.35 * (self.clock * 6.0).sin()
        } else {
            0.45 + 0.18 * (self.clock * 3.4).sin()
        };
        let press = self.to_press();
        if self.phase != Phase::End && !self.bare_hands {
            for hand in [LEFT, RIGHT] {
                let (Some(pose), Some(input)) = (self.aims[hand], self.held[hand]) else {
                    continue;
                };
                // Whichever hand moves the screen or the laser, its own
                // buttons are the ones to press.
                let parts = if self.hand == LEFT && !press[RIGHT].is_empty() {
                    match self.lesson() {
                        Some(Lesson::Move | Lesson::Typing) => press[1 - hand],
                        Some(Lesson::Zen) if self.second => press[1 - hand],
                        _ => press[hand],
                    }
                } else {
                    press[hand]
                };
                let mut lit = [0.0; P::COUNT];
                for part in parts {
                    lit[*part as usize] = pulse;
                }
                output.controllers.push(ControllerModel {
                    right: hand == RIGHT,
                    pose: compose(anchor, pose),
                    scale: 1.0,
                    ghost: false,
                    opacity: shown,
                    input,
                    lit,
                });
            }
        }
        for hand in [LEFT, RIGHT] {
            let guide = self.guides[hand];
            if guide.shown <= 0.01 {
                continue;
            }
            let right = hand == RIGHT;
            let act = self.act.as_ref().filter(|act| act.right == right);
            let mut lit = [0.0; P::COUNT];
            let parts: &[P] = match (self.phase, right) {
                (Phase::End, false) => &[P::Menu, P::Grip],
                (Phase::End, true) => &[P::Stick],
                _ => act.map_or(&[], |act| &act.lit),
            };
            for part in parts {
                lit[*part as usize] = guide.act_down;
            }
            output.controllers.push(ControllerModel {
                right,
                pose: compose(
                    anchor,
                    RigidPose {
                        position: guide.position,
                        orientation: guide.orientation,
                    },
                ),
                scale: GUIDE_SCALE,
                ghost: true,
                opacity: guide.shown * shown,
                input: act.map_or(ControllerInputSnapshot::ZERO, |act| act.input),
                lit,
            });
        }
    }

    fn draw_lasers(
        &self,
        anchor: RigidPose,
        eye: Vec3,
        shown: f32,
        output: &mut OverlayFrameOutput,
    ) {
        let mut laser = |layers: [usize; 2], from: Vec3, to: Vec3, opacity: f32| {
            if opacity <= 0.05 {
                return;
            }
            if let Some((pose, length)) = geometry::beam_pose(from, to, eye) {
                output.foreground_quads.push(
                    OverlayQuad::new(
                        layers[0],
                        compose(anchor, pose),
                        [super::BEAM_WIDTH, length],
                    )
                    .with_opacity(opacity),
                );
            }
            if let Some(dot) = geometry::billboard(to, eye) {
                let normal = geometry::rotate(dot.orientation, [0.0, 0.0, 1.0]);
                let dot = RigidPose {
                    position: geometry::add(
                        dot.position,
                        geometry::scale(normal, super::CURSOR_LIFT),
                    ),
                    ..dot
                };
                output.foreground_quads.push(
                    OverlayQuad::new(layers[1], compose(anchor, dot), [super::CURSOR_SIZE; 2])
                        .with_opacity(opacity),
                );
            }
        };
        let act = self.act.as_ref();
        if let Some((to, strength)) = act.and_then(|act| act.laser) {
            let guide = self.guides[RIGHT];
            laser(
                [super::BEAM_2, super::CURSOR_2],
                guide.position,
                to,
                strength * guide.shown * shown,
            );
        }
        let held = self.grab.and_then(|grab| {
            self.aims[grab.hand].map(|aim| (aim, geometry::add(self.screen, grab.offset)))
        });
        let own = held.or_else(|| self.aims[self.hand].zip(self.hit.map(|hit| hit.point)));
        if let Some((aim, to)) = own.filter(|_| self.phase != Phase::Leaving) {
            laser([super::BEAM, super::CURSOR], aim.position, to, shown);
        }
    }

    /// The tag of the guide's controller and the ring of a hold.
    #[allow(clippy::too_many_arguments)]
    fn draw_marks(
        &self,
        anchor: RigidPose,
        eye: Vec3,
        shown: f32,
        tag_layer: usize,
        ring_ready: bool,
        painted_tag: Option<Tag>,
        output: &mut OverlayFrameOutput,
    ) {
        let mut mark = |layer: usize, at: Vec3, size: [f32; 2], opacity: f32| {
            if let Some(pose) = geometry::billboard(at, eye).filter(|_| opacity > 0.05) {
                output.foreground_quads.push(
                    OverlayQuad::new(layer, compose(anchor, pose), size).with_opacity(opacity),
                );
            }
        };
        let ring = [super::RING_DIAMETER; 2];
        if let Some(act) = self.act.as_ref() {
            let guide = self.guides[if act.right { RIGHT } else { LEFT }];
            let spot = |part: ControllerPart| {
                let local = geometry::scale(guide::part_place(part, act.right), GUIDE_SCALE);
                geometry::add(guide.position, geometry::rotate(guide.orientation, local))
            };
            // Its marks go with it: gone while the user is at it.
            let level = ease(guide.shown, 0.5, 0.95) * shown;
            if act.tag.is_some() && act.tag == painted_tag {
                let (place, shift) = match act.spot {
                    Spot::Laser => (
                        act.laser.map_or(guide.position, |(to, _)| to),
                        [-0.5 * TAG_WIDTH_M - 0.02, 0.0, 0.02],
                    ),
                    Spot::Part(part) => {
                        let down = match part {
                            ControllerPart::Stick => 0.065,
                            ControllerPart::Menu => 0.055,
                            _ => 0.045,
                        };
                        (spot(part), [0.0, -down, 0.05])
                    }
                };
                mark(
                    tag_layer,
                    geometry::add(place, shift),
                    [TAG_WIDTH_M, height(TAG_WIDTH_M, TAG_PX)],
                    level,
                );
            }
            if act.ring.is_some() && self.stick_ring.is_none() && ring_ready {
                let at = geometry::add(spot(ControllerPart::Stick), [0.0, 0.055, 0.02]);
                mark(super::RING, at, ring, level);
            }
        }
        if let Some(aim) = self.aims[RIGHT].filter(|_| self.stick_ring.is_some() && ring_ready) {
            let at = geometry::add(aim.position, [0.0, super::RING_LIFT, 0.0]);
            mark(super::RING, at, ring, shown);
        }
    }
}

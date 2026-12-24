//! The controller watch (plan `BUBBLE_MENU_ROCIO_PLAN.md`, §5, BUB-7): a
//! liquid face with the local time and date, a separate drop with the
//! headset battery and a «Monitor» drop, floating over the top of the
//! controller of the watch hand.
//!
//! This module is pure and runs on the XR thread: the look-at-the-watch
//! gesture, where the watch floats, its pop-in and pop-out, hover and the
//! laser hit test, and the [`GooScene`] of its «Gota» layer. The face
//! pictures (digits, battery ring, monitor icon) are painted once a minute by
//! the watch thread ([`super::watch_face`]).
//!
//! Coordinates are metres on the watch plane, origin at the centre of the
//! face, `x` towards the outside of the watch hand and `y` down.

use snail_openxr_client::RigidPose;
use snail_ui::motion::{Spring, SpringParams, HOVER_SCALE};
use snail_ui::{Appearance, GooField, GooScene, GooShape, GooSprite, Point, Rect};

use super::geometry;
use super::pointer::{LEFT, RIGHT};
use super::watch_face::{
    self, FaceLayout, WatchDashboardAction, CONTENT_DIAMETER, DASHBOARD_RECT, VOL_MUTE_TAP_Y,
};
use crate::settings::{WatchHand, WatchLayout, WatchMode, WatchSettings};

impl WatchHand {
    /// `[left, right]` index of the controller wearing the watch.
    pub(crate) const fn index(self) -> usize {
        match self {
            Self::Right => RIGHT,
            Self::Left => LEFT,
        }
    }

    /// The other hand, whose laser operates the watch.
    pub(crate) const fn laser(self) -> usize {
        match self {
            Self::Right => LEFT,
            Self::Left => RIGHT,
        }
    }
}

// ------------------------------------------------------------------ Layout

/// The «Gota» layer of the watch: pixels per metre, size, and centre on the watch plane.
pub(crate) const WATCH_PX_PER_M: f32 = 2400.0;
pub(crate) const WATCH_SIZE_PX: (u32, u32) = (720, 680);
pub(crate) const WATCH_SIZE_M: [f32; 2] = [
    WATCH_SIZE_PX.0 as f32 / WATCH_PX_PER_M,
    WATCH_SIZE_PX.1 as f32 / WATCH_PX_PER_M,
];
/// Layer centre relative to the collapsed Watch capsule center `(360, 480)` on the watch plane.
const LAYER_CENTER: Point = Point::new(
    (WATCH_SIZE_PX.0 as f32 * 0.5 - 360.0) / WATCH_PX_PER_M,
    (WATCH_SIZE_PX.1 as f32 * 0.5 - 480.0) / WATCH_PX_PER_M,
);

/// Collapsed Watch outer capsule in layer pixels (`464 × 92 px`, centered horizontally).
pub(crate) const COLLAPSED_SHELL: Rect = Rect::new(128.0, 434.0, 464.0, 92.0);
const COLLAPSED_RX: f32 = 46.0;
/// Expanded Menú B outer shell in layer pixels (`544 × 536 px`).
const EXPANDED_SHELL: Rect = Rect::new(88.0, 56.0, 544.0, 536.0);
const EXPANDED_RX: f32 = 34.0;
/// Inner Menú B dashboard origin inside `WATCH_SIZE_PX` (`544 × 536 px`).
pub(crate) const DASHBOARD_ORIGIN_PX: Point = Point::new(88.0, 56.0);

/// Volume B floating liquid bubble coordinates (legacy only).
const VOL_CX: f32 = 656.0;
const VOL_NECK_X: f32 = 600.0;
const VOL_IDLE_CY: f32 = 232.0;
const VOL_BAR_BOTTOM_Y: f32 = 268.0;
const VOL_IDLE_DIAMETER: f32 = 76.0;
const VOL_BAR_WIDTH: f32 = 72.0;
const VOL_BAR_HEIGHT: f32 = 216.0;

/// Room bubble (passthrough), a second drop hanging under Volume B (legacy only).
const ROOM_CY: f32 = 328.0;
const ROOM_DIAMETER: f32 = 72.0;
/// The accent liquid filling the bubble when it is switched on.
const ROOM_FILL_SPRING: SpringParams = SpringParams::new(2.30, 0.55);

/// Center of Watch v2's integrated Monitor button on the watch plane (metres).
#[cfg(test)]
pub(crate) const MONITOR_CENTER: Point = Point::new(152.0 / WATCH_PX_PER_M, 0.0);
/// Clip drop (RFC-0010 R8), to the left of Standard Watch, only while clips are on.
#[cfg(test)]
pub(crate) const CLIP_CENTER: Point = Point::new((114.0 - 360.0) / WATCH_PX_PER_M, 0.0);
const CLIP_RADIUS: f32 = 30.0 / WATCH_PX_PER_M;

/// Liquid smoothness in metres (`14.4 px` at `2400 px/m`).
const SMOOTHNESS: f32 = 0.006;
const HIT_MARGIN_PX: f32 = 12.0;

/// Morph, Notifications bubble, and Watch appear/hover springs (disciplined Apple visionOS damping).
const WATCH_APPEAR_SPRING: SpringParams = SpringParams::new(3.4, 0.96);
const WATCH_HIDE_SPRING: SpringParams = SpringParams::new(4.2, 1.0);
const WATCH_HOVER_SPRING: SpringParams = SpringParams::new(4.5, 0.95);
const MORPH_OPEN_SPRING: SpringParams = SpringParams::new(3.1, 0.92);
const MORPH_CLOSE_SPRING: SpringParams = SpringParams::new(3.8, 1.0);
const INBOX_OPEN_SPRING: SpringParams = SpringParams::new(3.8, 0.96);
const INBOX_CLOSE_SPRING: SpringParams = SpringParams::new(4.8, 1.0);
const PERF_OPEN_SPRING: SpringParams = SpringParams::new(4.4, 0.96);
const PERF_CLOSE_SPRING: SpringParams = SpringParams::new(5.0, 1.0);
const REDUCE_FADE_S: f64 = 0.14;
const VOL_POP_SPRING: SpringParams = SpringParams::new(2.30, 0.62);
const VOL_LEAVE_GRACE_S: f64 = 0.22;
const MEDIA_ISLAND_LEAVE_GRACE_S: f64 = 0.40;

fn smooth_fade(from: f32, to: f32, started_at: f64, now: f64) -> f32 {
    if started_at == f64::NEG_INFINITY {
        return to;
    }
    let t = ((now - started_at) / REDUCE_FADE_S).clamp(0.0, 1.0) as f32;
    let s = t * t * (3.0 - 2.0 * t);
    from + (to - from) * s
}

/// Distance from the watch capsule centre `(308, 486)` to the Notifications button centre in layer px.
const INBOX_ANCHOR_PX: Point =
    Point::new(DASHBOARD_ORIGIN_PX.x + 398.0, DASHBOARD_ORIGIN_PX.y + 272.0);
const INBOX_FULL_CENTER_PX: Point = Point::new(
    DASHBOARD_ORIGIN_PX.x
        + watch_face::INBOX_BUBBLE_ORIGIN_LOCAL.x
        + watch_face::INBOX_BUBBLE_RECT.w * 0.5,
    DASHBOARD_ORIGIN_PX.y
        + watch_face::INBOX_BUBBLE_ORIGIN_LOCAL.y
        + watch_face::INBOX_BUBBLE_RECT.h * 0.5,
);

/// The parts of the collapsed Watch layer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WatchDrop {
    Face,
    Room,
    Monitor,
    MediaPrev,
    MediaPlayPause,
    MediaNext,
    Clip,
}

impl WatchDrop {
    const ALL: [Self; 7] = [
        Self::Face,
        Self::Room,
        Self::Monitor,
        Self::MediaPrev,
        Self::MediaPlayPause,
        Self::MediaNext,
        Self::Clip,
    ];

    const fn index(self) -> usize {
        self as usize
    }

    /// Pop-in delay after the face.
    const fn stagger(self) -> f32 {
        match self {
            Self::Clip => 0.10,
            _ => 0.0,
        }
    }
}

/// A watch on a bare hand floats this far off the wrist joint, out of the
/// back of the hand: about 3 cm clear of the skin, so the other finger
/// presses it in the air before it hits the real arm…
const WRIST_LIFT_M: f32 = 0.055;
/// …and this little up the forearm, right by the hand.
const WRIST_BACK_M: f32 = 0.02;

/// The menu of a watch on a bare wrist leaves the hand (camera tracking is
/// too shaky to read a menu riding on it) and floats this far ahead along
/// the gaze…
const FLOAT_AHEAD_M: f32 = 0.54;
/// …this far out to the side of the watch arm…
const FLOAT_SIDE_M: f32 = 0.2;
/// …and this far below the eyes: about 0.6 m from the eyes in all.
const FLOAT_DROP_M: f32 = 0.16;
/// Lazy follow: the floating menu stays put until the head leaves it this
/// far from where it belongs (about 20° of head turn)…
const FLOAT_LEAVE_M: f32 = 0.24;
/// …then glides there with this time constant, and rests again this close.
const FLOAT_GLIDE_S: f32 = 0.3;
const FLOAT_SETTLE_M: f32 = 0.01;
/// Closing, it glides back onto the wrist in this long.
const FLOAT_RETURN_S: f64 = 0.35;

/// Where the menu of a bare-wrist watch floats (see [`FLOAT_AHEAD_M`]).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Afloat {
    plane: RigidPose,
    /// Gliding to its place; otherwise resting where it is.
    moving: bool,
    last: f64,
    /// Closing: when it started back to the wrist, and the pose it left from.
    returning_from: Option<(f64, RigidPose)>,
}

/// Normalised blend from `a` to `b` by `t`, the short way round.
fn nlerp(a: geometry::Quat, b: geometry::Quat, t: f32) -> geometry::Quat {
    let sign = if a.iter().zip(&b).map(|(a, b)| a * b).sum::<f32>() < 0.0 {
        -1.0
    } else {
        1.0
    };
    geometry::normalize_quat(core::array::from_fn(|i| a[i] * (1.0 - t) + b[i] * sign * t))
}

// ------------------------------------------------------------------ Gesture

/// WristXR glance thresholds: shows when wrist rolls within ~50°, face within
/// ~66°, and eyes within ~52° of watch; keeps open until ~61°, ~81°, and ~70°.
const GLANCE_SHOW_ROLL: f32 = 0.64;
const GLANCE_SHOW_FACING: f32 = 0.40;
const GLANCE_SHOW_LOOKING: f32 = 0.62;
const GLANCE_KEEP_ROLL: f32 = 0.48;
const GLANCE_KEEP_FACING: f32 = 0.15;
const GLANCE_KEEP_LOOKING: f32 = 0.34;
const GLANCE_HOLD_S: f64 = 0.30;

/// One WristXR glance-at-the-watch sample (all cosines in `-1.0..=1.0`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct GazeSample {
    /// Wrist roll around the forearm (`+X` of watch plane) toward the eyes.
    pub roll: f32,
    /// Watch normal (`+Z` of watch plane) · unit direction from watch to eyes.
    pub facing: f32,
    /// Head forward (`-Z` of head) · unit direction from eyes to watch.
    pub looking: f32,
}

impl GazeSample {
    pub(crate) fn measure(watch_plane: RigidPose, head: RigidPose) -> Option<Self> {
        let to_eye = geometry::sub(head.position, watch_plane.position);
        let d = geometry::length(to_eye);
        if d < 1e-4 {
            return Some(Self {
                roll: 1.0,
                facing: 1.0,
                looking: 1.0,
            });
        }
        let to_eye = geometry::scale(to_eye, 1.0 / d);
        let arm = geometry::rotate(watch_plane.orientation, [1.0, 0.0, 0.0]);
        let across = geometry::sub(to_eye, geometry::scale(arm, geometry::dot(to_eye, arm)));
        let toward = if geometry::length(across) > 0.2 {
            geometry::normalize(across).unwrap_or(to_eye)
        } else {
            to_eye
        };
        let normal = geometry::rotate(watch_plane.orientation, [0.0, 0.0, 1.0]);
        let forward = geometry::rotate(head.orientation, [0.0, 0.0, -1.0]);
        Some(Self {
            roll: geometry::dot(normal, toward),
            facing: geometry::dot(normal, to_eye),
            looking: -geometry::dot(forward, to_eye),
        })
    }

    fn passes(self, min_roll: f32, min_facing: f32, min_looking: f32) -> bool {
        self.roll > min_roll && self.facing > min_facing && self.looking > min_looking
    }
}

/// WristXR glance detector: shows at once on a glance, widens hysteresis
/// while open, and holds at least [`GLANCE_HOLD_S`] before hiding on a dip.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct GazeGesture {
    shown: bool,
    hide_since: Option<f64>,
}

impl GazeGesture {
    /// Whether the watch is shown after `sample` (`None`: not tracked).
    pub(crate) fn update(&mut self, sample: Option<GazeSample>, now: f64) -> bool {
        let Some(sample) = sample else {
            self.shown = false;
            self.hide_since = None;
            return false;
        };
        let want = if self.shown {
            sample.passes(GLANCE_KEEP_ROLL, GLANCE_KEEP_FACING, GLANCE_KEEP_LOOKING)
        } else {
            sample.passes(GLANCE_SHOW_ROLL, GLANCE_SHOW_FACING, GLANCE_SHOW_LOOKING)
        };
        if want {
            self.shown = true;
            self.hide_since = None;
        } else if self.shown {
            let since = *self.hide_since.get_or_insert(now);
            if now - since >= GLANCE_HOLD_S {
                self.shown = false;
                self.hide_since = None;
            }
        }
        self.shown
    }
}

// ------------------------------------------------------------------ Watch

/// Pop-out: seconds after which every drop is surely gone.
const HIDE_SECONDS: f32 = 0.24;
/// Scale error under which a spring counts as settled.
const SETTLED: f32 = 0.001;
/// Scale under which a drop is not drawn.
const MIN_SCALE: f32 = 0.02;

/// What the watch looks like this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WatchFrame {
    /// Pose of the «Gota» layer quad.
    pub layer_pose: RigidPose,
    /// Pose of the watch plane (origin at the face centre).
    pub plane: RigidPose,
}

/// Visibility, morph, pop-in, Volume B hover and the scene of the watch.
pub(crate) struct Watch {
    config: WatchSettings,
    gaze: GazeGesture,
    shown: bool,
    /// When `shown` last changed, and each part's scale then.
    changed_at: f64,
    from: [f32; 7],
    hover: [Spring; 7],
    hovered: Option<WatchDrop>,
    expanded: bool,
    morph: Spring,
    vol_pop: Spring,
    vol_hovered: bool,
    vol_leave_at: Option<f64>,
    /// Whether the room bubble is on; `None` without passthrough.
    room: Option<bool>,
    room_fill: Spring,
    room_hover: Spring,
    inbox_open: bool,
    perf_open: bool,
    perf_pinned: bool,
    perf_anim: Spring,
    inbox_anim: Spring,
    media_island_open: bool,
    media_island_leave_at: Option<f64>,
    media_island_anim: Spring,
    media_island_fade: (f32, f32, f64),
    appear_fade: (f32, f32, f64),
    morph_fade: (f32, f32, f64),
    inbox_fade: (f32, f32, f64),
    hovered_action: Option<WatchDashboardAction>,
    reduce_motion: bool,
    afloat: Option<Afloat>,
}

impl Watch {
    pub(crate) fn new(config: WatchSettings) -> Self {
        Self {
            config,
            gaze: GazeGesture::default(),
            shown: false,
            changed_at: f64::NEG_INFINITY,
            from: [0.0; 7],
            hover: [Spring::at_rest(WATCH_HOVER_SPRING, 1.0); 7],
            hovered: None,
            expanded: false,
            morph: Spring::at_rest(MORPH_OPEN_SPRING, 0.0),
            vol_pop: Spring::at_rest(VOL_POP_SPRING, 0.0),
            vol_hovered: false,
            vol_leave_at: None,
            room: None,
            room_fill: Spring::at_rest(ROOM_FILL_SPRING, 0.0),
            room_hover: Spring::at_rest(WATCH_HOVER_SPRING, 1.0),
            inbox_open: false,
            perf_open: false,
            perf_pinned: false,
            perf_anim: Spring::at_rest(PERF_OPEN_SPRING, 0.0),
            inbox_anim: Spring::at_rest(INBOX_OPEN_SPRING, 0.0),
            media_island_open: false,
            media_island_leave_at: None,
            media_island_anim: Spring::at_rest(PERF_OPEN_SPRING, 0.0),
            media_island_fade: (0.0, 0.0, f64::NEG_INFINITY),
            appear_fade: (0.0, 0.0, f64::NEG_INFINITY),
            morph_fade: (0.0, 0.0, f64::NEG_INFINITY),
            inbox_fade: (0.0, 0.0, f64::NEG_INFINITY),
            hovered_action: None,
            reduce_motion: false,
            afloat: None,
        }
    }

    pub(crate) fn config(&self) -> WatchSettings {
        self.config
    }

    pub(crate) fn set_reduce_motion(&mut self, on: bool) {
        if on && !self.reduce_motion {
            let ap = if self.shown { 1.0 } else { 0.0 };
            let mp = if self.expanded { 1.0 } else { 0.0 };
            let ip = if self.inbox_open { 1.0 } else { 0.0 };
            let pp = if self.perf_open { 1.0 } else { 0.0 };
            let mi = if self.media_island_open { 1.0 } else { 0.0 };
            self.morph.snap(mp);
            self.vol_pop.snap(if self.vol_hovered { 1.0 } else { 0.0 });
            self.inbox_anim.snap(ip);
            self.perf_anim.snap(pp);
            self.media_island_anim.snap(mi);
            self.media_island_leave_at = None;
            self.appear_fade = (ap, ap, f64::NEG_INFINITY);
            self.morph_fade = (mp, mp, f64::NEG_INFINITY);
            self.inbox_fade = (ip, ip, f64::NEG_INFINITY);
            self.media_island_fade = (mi, mi, f64::NEG_INFINITY);
            for spring in &mut self.hover {
                spring.snap(1.0);
            }
            self.room_fill.snap(self.room_fill.target());
            self.room_hover.snap(1.0);
        }
        self.reduce_motion = on;
    }

    pub(crate) fn quad_size(&self) -> [f32; 2] {
        WATCH_SIZE_M
    }

    pub(crate) fn is_expanded(&self) -> bool {
        self.expanded
    }

    pub(crate) fn is_perf_open(&self) -> bool {
        self.perf_open
    }

    pub(crate) fn is_perf_pinned(&self) -> bool {
        self.perf_pinned
    }

    pub(crate) fn set_perf_pinned(&mut self, perf_pinned: bool) {
        self.perf_pinned = perf_pinned;
    }

    pub(crate) fn set_perf_open(&mut self, perf_open: bool, now: f64) {
        if self.perf_open == perf_open {
            return;
        }
        self.perf_open = perf_open;
        let target = if perf_open { 1.0 } else { 0.0 };
        let params = if perf_open {
            PERF_OPEN_SPRING
        } else {
            PERF_CLOSE_SPRING
        };
        if self.reduce_motion {
            self.perf_anim.params = params;
            self.perf_anim.snap(target);
        } else {
            self.perf_anim.retarget(target, params, now);
        }
    }

    pub(crate) fn perf_progress(&self, now: f64) -> f32 {
        if self.reduce_motion || self.perf_anim.is_settled(now, SETTLED) {
            self.perf_anim.target()
        } else {
            self.perf_anim.value(now).clamp(0.0, 1.0)
        }
    }

    pub(crate) fn update_media_island(&mut self, hovered: bool, allowed: bool, now: f64) {
        let next_open = if !allowed {
            self.media_island_leave_at = None;
            Some(false)
        } else if hovered {
            self.media_island_leave_at = None;
            Some(true)
        } else if self.media_island_open {
            let since = *self.media_island_leave_at.get_or_insert(now);
            if now - since >= MEDIA_ISLAND_LEAVE_GRACE_S {
                self.media_island_leave_at = None;
                Some(false)
            } else {
                None
            }
        } else {
            None
        };

        if let Some(open) = next_open {
            if self.media_island_open != open {
                let cur = self.media_island_progress(now);
                self.media_island_open = open;
                let target = if open { 1.0 } else { 0.0 };
                let params = if open {
                    PERF_OPEN_SPRING
                } else {
                    PERF_CLOSE_SPRING
                };
                if self.reduce_motion {
                    self.media_island_anim.params = params;
                    self.media_island_anim.snap(target);
                    self.media_island_fade = (cur.clamp(0.0, 1.0), target, now);
                } else {
                    self.media_island_anim.retarget(target, params, now);
                }
            }
        }
    }

    pub(crate) fn media_island_progress(&self, now: f64) -> f32 {
        if self.reduce_motion {
            let (from, to, at) = self.media_island_fade;
            smooth_fade(from, to, at, now)
        } else if self.media_island_anim.is_settled(now, SETTLED) {
            self.media_island_anim.target()
        } else {
            self.media_island_anim.value(now).clamp(0.0, 1.0)
        }
    }

    pub(crate) fn morph_progress(&self, now: f64) -> f32 {
        if self.reduce_motion {
            let (from, to, at) = self.morph_fade;
            smooth_fade(from, to, at, now)
        } else if self.morph.is_settled(now, SETTLED) {
            self.morph.target()
        } else {
            self.morph.value(now).clamp(-0.03, 1.05)
        }
    }

    pub(crate) fn volume_progress(&self, now: f64) -> f32 {
        if self.reduce_motion || self.vol_pop.is_settled(now, SETTLED) {
            self.vol_pop.target()
        } else {
            self.vol_pop.value(now).clamp(-0.02, 1.08)
        }
    }

    pub(crate) fn inbox_progress(&self, now: f64) -> f32 {
        if self.reduce_motion {
            let (from, to, at) = self.inbox_fade;
            smooth_fade(from, to, at, now)
        } else if self.inbox_anim.is_settled(now, SETTLED) {
            self.inbox_anim.target()
        } else {
            self.inbox_anim.value(now).clamp(0.0, 1.05)
        }
    }

    pub(crate) fn set_expanded(&mut self, expanded: bool, now: f64) {
        if self.expanded == expanded {
            return;
        }
        let cur = self.morph_progress(now);
        self.expanded = expanded;
        let target = if expanded { 1.0 } else { 0.0 };
        let params = if expanded {
            MORPH_OPEN_SPRING
        } else {
            MORPH_CLOSE_SPRING
        };
        if self.reduce_motion {
            self.morph.params = params;
            self.morph.snap(target);
            self.morph_fade = (cur.clamp(0.0, 1.0), target, now);
        } else {
            self.morph.retarget(target, params, now);
        }
        if !expanded {
            self.set_inbox_open(false, now);
            self.hovered_action = None;
            self.vol_hovered = false;
            self.vol_leave_at = None;
            if self.reduce_motion {
                self.vol_pop.snap(0.0);
            } else {
                self.vol_pop.set_target(0.0, now);
            }
        }
    }

    pub(crate) fn toggle_expanded(&mut self, now: f64) {
        self.set_expanded(!self.expanded, now);
    }

    /// Updates Volume B hover state with a 220 ms leave grace window.
    /// Returns `true` when the expanded/collapsed hover state changed.
    pub(crate) fn update_volume_hover(&mut self, hovered: bool, dragging: bool, now: f64) -> bool {
        let was_hovered = self.vol_hovered;
        if !self.expanded {
            self.vol_hovered = false;
            self.vol_leave_at = None;
            return was_hovered;
        }
        if hovered || dragging {
            self.vol_leave_at = None;
            if !self.vol_hovered {
                self.vol_hovered = true;
                if self.reduce_motion {
                    self.vol_pop.snap(1.0);
                } else {
                    self.vol_pop.set_target(1.0, now);
                }
            }
        } else if self.vol_hovered {
            let leave_at = *self.vol_leave_at.get_or_insert(now + VOL_LEAVE_GRACE_S);
            if now >= leave_at {
                self.vol_hovered = false;
                self.vol_leave_at = None;
                if self.reduce_motion {
                    self.vol_pop.snap(0.0);
                } else {
                    self.vol_pop.set_target(0.0, now);
                }
            }
        }
        self.vol_hovered != was_hovered
    }

    pub(crate) fn is_inbox_open(&self) -> bool {
        self.inbox_open
    }

    pub(crate) fn set_inbox_open(&mut self, open: bool, now: f64) {
        if self.inbox_open == open {
            return;
        }
        let cur = self.inbox_progress(now);
        self.inbox_open = open;
        let target = if open { 1.0 } else { 0.0 };
        let params = if open {
            INBOX_OPEN_SPRING
        } else {
            INBOX_CLOSE_SPRING
        };
        if self.reduce_motion {
            self.inbox_anim.params = params;
            self.inbox_anim.snap(target);
            self.inbox_fade = (cur.clamp(0.0, 1.0), target, now);
        } else {
            self.inbox_anim.retarget(target, params, now);
        }
    }

    pub(crate) fn hovered_action(&self) -> Option<WatchDashboardAction> {
        self.hovered_action
    }

    pub(crate) fn set_hovered_action(&mut self, action: Option<WatchDashboardAction>, now: f64) {
        self.hovered_action = action;
        let target = if action == Some(WatchDashboardAction::RoomBubble) {
            1.08
        } else {
            1.0
        };
        if self.reduce_motion {
            self.room_hover.snap(target);
        } else if (self.room_hover.target() - target).abs() > f32::EPSILON {
            self.room_hover.set_target(target, now);
        }
    }

    /// Shows the room bubble and whether it is on; `None` hides it.
    pub(crate) fn set_room(&mut self, room: Option<bool>, now: f64) {
        if self.room == room {
            return;
        }
        // Appearing with the state it already has: nothing to pour.
        let appearing = self.room.is_none();
        self.room = room;
        let target = if room == Some(true) { 1.0 } else { 0.0 };
        if self.reduce_motion || appearing {
            self.room_fill.snap(target);
        } else {
            self.room_fill.set_target(target, now);
        }
    }

    /// New settings from the menu (BUB-8). Moving it to the other hand
    /// starts over: hidden, then popping in on that hand if wanted.
    pub(crate) fn set_config(&mut self, config: WatchSettings) {
        if config.hand != self.config.hand {
            self.gaze = GazeGesture::default();
            self.shown = false;
            self.changed_at = f64::NEG_INFINITY;
            self.hovered = None;
            self.expanded = false;
            self.inbox_open = false;
            self.hovered_action = None;
            self.vol_hovered = false;
            self.vol_leave_at = None;
            self.morph.snap(0.0);
            self.vol_pop.snap(0.0);
            self.inbox_anim.snap(0.0);
            self.media_island_open = false;
            self.media_island_leave_at = None;
            self.media_island_anim.snap(0.0);
            self.media_island_fade = (0.0, 0.0, f64::NEG_INFINITY);
            self.afloat = None;
            for spring in &mut self.hover {
                spring.snap(1.0);
            }
        }
        self.config = config;
    }

    /// Where the appearance wave starts: the watch capsule centre in layer pixels.
    pub(crate) fn wave_center(&self) -> Point {
        self.to_layer(Point::default())
    }

    #[cfg(test)]
    pub(crate) fn shown(&self) -> bool {
        self.shown
    }

    /// WristXR rigid wrist attachment: 16 cm behind `anchor` (`aim/pose`) along
    /// the forearm, 4 cm out toward the back of the wrist (`-X` left / `+X` right),
    /// and 4.8 cm up (`-Y` controller / `+Y` watch) away from the thumb onto the top
    /// of the wrist, with zero head billboarding.
    pub(crate) fn place(&self, anchor: RigidPose, _head: RigidPose) -> Option<WatchFrame> {
        use core::f32::consts::FRAC_PI_2;
        let turn = match self.config.hand {
            WatchHand::Left => FRAC_PI_2,
            WatchHand::Right => -FRAC_PI_2,
        };
        let to_back = geometry::roll_rotation(turn);
        let face_up = geometry::pitch_rotation(-FRAC_PI_2);
        let along_arm = geometry::roll_rotation(turn);
        let local_rot = geometry::normalize_quat(geometry::mul_quat(
            to_back,
            geometry::mul_quat(face_up, along_arm),
        ));
        let local_pos = self.controller_offset();
        let center = geometry::add(
            anchor.position,
            geometry::rotate(anchor.orientation, local_pos),
        );
        let orientation =
            geometry::normalize_quat(geometry::mul_quat(anchor.orientation, local_rot));
        Some(self.frame_at(RigidPose {
            position: center,
            orientation,
        }))
    }

    /// The controller anchor ([`Self::place`]) that puts the watch on a bare
    /// wrist: its face [`WRIST_LIFT_M`] off the back of the hand and
    /// [`WRIST_BACK_M`] up the forearm, where a real watch sits.
    ///
    /// `wrist` is the OpenXR wrist joint (`-Z` to the fingers, `+Y` out of
    /// the back of the hand). A hand holding a controller has its back
    /// turned sideways (`-X` left / `+X` right of the aim pose), so the hand
    /// is rolled a quarter turn into the controller's frame.
    pub(crate) fn anchor_from_wrist(&self, wrist: RigidPose) -> RigidPose {
        use core::f32::consts::FRAC_PI_2;
        let roll = match self.config.hand {
            WatchHand::Left => -FRAC_PI_2,
            WatchHand::Right => FRAC_PI_2,
        };
        let orientation = geometry::normalize_quat(geometry::mul_quat(
            wrist.orientation,
            geometry::roll_rotation(roll),
        ));
        let center = geometry::add(
            wrist.position,
            geometry::rotate(wrist.orientation, [0.0, WRIST_LIFT_M, WRIST_BACK_M]),
        );
        let local = self.controller_offset();
        RigidPose {
            position: geometry::sub(center, geometry::rotate(orientation, local)),
            orientation,
        }
    }

    /// Watch centre in the controller's aim frame (see [`Self::place`]).
    fn controller_offset(&self) -> geometry::Vec3 {
        let turn = match self.config.hand {
            WatchHand::Left => core::f32::consts::FRAC_PI_2,
            WatchHand::Right => -core::f32::consts::FRAC_PI_2,
        };
        geometry::add(
            geometry::rotate(geometry::roll_rotation(turn), [0.0, 0.04, 0.16]),
            [0.0, -0.048, 0.0],
        )
    }

    /// Updates visibility at `now`. `anchor`/`head` are `None` when not tracked;
    /// with the menu open or expanded dashboard open, keeps showing.
    pub(crate) fn update(
        &mut self,
        anchor: Option<RigidPose>,
        head: Option<RigidPose>,
        menu_open: bool,
        now: f64,
    ) {
        let tracked = anchor.zip(head);
        // Floating free, the menu needs no wrist: only the head.
        let afloat = self.afloat.is_some() && head.is_some();
        let wanted = match self.config.mode {
            WatchMode::Off => false,
            WatchMode::Always => tracked.is_some() || afloat,
            WatchMode::Gaze => {
                let sample = tracked.and_then(|(anchor, head)| {
                    let frame = self.place(anchor, head)?;
                    GazeSample::measure(frame.plane, head)
                });
                let gaze = self.gaze.update(sample, now);
                (tracked.is_some() && (gaze || menu_open || self.expanded))
                    || (afloat && self.expanded)
            }
        };
        if wanted != self.shown {
            let cur_appear = self.appear_scale(WatchDrop::Face, now);
            self.from = WatchDrop::ALL.map(|drop| self.appear_scale(drop, now));
            self.shown = wanted;
            self.changed_at = now;
            if self.reduce_motion {
                self.appear_fade = (
                    cur_appear.clamp(0.0, 1.0),
                    if wanted { 1.0 } else { 0.0 },
                    now,
                );
            }
            if !wanted {
                self.set_hovered(None, now);
                self.set_expanded(false, now);
                self.morph.snap(0.0);
                self.vol_pop.snap(0.0);
                self.inbox_anim.snap(0.0);
                self.morph_fade = (0.0, 0.0, f64::NEG_INFINITY);
                self.inbox_fade = (0.0, 0.0, f64::NEG_INFINITY);
                self.afloat = None;
            }
        }
    }

    /// The menu floats free of the wrist ([`Self::follow`]).
    pub(crate) fn is_afloat(&self) -> bool {
        self.afloat.is_some()
    }

    /// Where the watch is drawn this frame: `wrist` ([`Self::place`]), or,
    /// while the menu of a watch on a `bare` wrist is open, floating by the
    /// side of the watch arm about 0.6 m away and lazily following the head:
    /// it rests until the head turns away from it, then glides back into
    /// place, always facing the eyes. Opening, it glides out of the wrist;
    /// closing, back onto it.
    pub(crate) fn follow(
        &mut self,
        wrist: Option<WatchFrame>,
        head: Option<RigidPose>,
        bare: bool,
        now: f64,
    ) -> Option<WatchFrame> {
        if self.afloat.is_none() && self.expanded && bare {
            if let Some(head) = head {
                let plane = match wrist {
                    Some(wrist) => wrist.plane,
                    None => self.float_plane(self.float_target(head), head),
                };
                self.afloat = Some(Afloat {
                    plane,
                    moving: true,
                    last: now,
                    returning_from: None,
                });
            }
        }
        let Some(mut afloat) = self.afloat else {
            return wrist;
        };
        let Some(head) = head else {
            return Some(self.frame_at(afloat.plane));
        };
        let dt = (now - afloat.last).clamp(0.0, 0.1) as f32;
        afloat.last = now;
        let glide = if self.reduce_motion {
            1.0
        } else {
            1.0 - (-dt / FLOAT_GLIDE_S).exp()
        };
        let plane = if self.expanded {
            if afloat.returning_from.take().is_some() {
                afloat.moving = true;
            }
            let target = self.float_target(head);
            let off = geometry::length(geometry::sub(target, afloat.plane.position));
            if !afloat.moving && off > FLOAT_LEAVE_M {
                afloat.moving = true;
            }
            let position = if afloat.moving {
                geometry::lerp_vec3(afloat.plane.position, target, glide)
            } else {
                afloat.plane.position
            };
            if geometry::length(geometry::sub(target, position)) < FLOAT_SETTLE_M {
                afloat.moving = false;
            }
            self.float_plane(position, head)
        } else {
            let (since, from) = *afloat.returning_from.get_or_insert((now, afloat.plane));
            let Some(wrist) = wrist.filter(|_| !self.reduce_motion) else {
                self.afloat = None;
                return wrist;
            };
            let t = ((now - since) / FLOAT_RETURN_S).clamp(0.0, 1.0) as f32;
            if t >= 1.0 {
                self.afloat = None;
                return Some(wrist);
            }
            let ease = t * t * (3.0 - 2.0 * t);
            RigidPose {
                position: geometry::lerp_vec3(from.position, wrist.plane.position, ease),
                orientation: nlerp(from.orientation, wrist.plane.orientation, ease),
            }
        };
        afloat.plane = plane;
        self.afloat = Some(afloat);
        Some(self.frame_at(plane))
    }

    /// Where the floating menu belongs: ahead along the gaze, out to the
    /// side of the watch arm and a little below the eyes.
    fn float_target(&self, head: RigidPose) -> geometry::Vec3 {
        let ahead = geometry::gaze_direction(head);
        let right = geometry::normalize(geometry::cross(ahead, geometry::UP))
            .unwrap_or_else(|| geometry::rotate(head.orientation, [1.0, 0.0, 0.0]));
        let up = geometry::cross(right, ahead);
        let side = match self.config.hand {
            WatchHand::Left => -FLOAT_SIDE_M,
            WatchHand::Right => FLOAT_SIDE_M,
        };
        geometry::add(
            head.position,
            geometry::add(
                geometry::scale(ahead, FLOAT_AHEAD_M),
                geometry::add(
                    geometry::scale(right, side),
                    geometry::scale(up, -FLOAT_DROP_M),
                ),
            ),
        )
    }

    /// The floating plane at `position`, facing the eyes, upright (tilting
    /// with the head only lying down).
    fn float_plane(&self, position: geometry::Vec3, head: RigidPose) -> RigidPose {
        let orientation = geometry::screen_facing_head_with_roll(position, head)
            .or_else(|| geometry::billboard(position, head.position).map(|pose| pose.orientation))
            .unwrap_or(head.orientation);
        RigidPose {
            position,
            orientation,
        }
    }

    /// The layer quad of the watch plane `plane`.
    fn frame_at(&self, plane: RigidPose) -> WatchFrame {
        let layer = self.layer_center();
        WatchFrame {
            layer_pose: RigidPose {
                position: geometry::add(
                    plane.position,
                    geometry::rotate(plane.orientation, [layer.x, -layer.y, 0.0]),
                ),
                orientation: plane.orientation,
            },
            plane,
        }
    }

    /// Something is drawn (shown, or still popping out / fading out).
    pub(crate) fn drawn(&self, now: f64) -> bool {
        if self.reduce_motion {
            self.shown || self.appear_scale(WatchDrop::Face, now) > 0.02
        } else {
            self.shown || (now - self.changed_at) < f64::from(HIDE_SECONDS)
        }
    }

    /// Any spring, fade, or leave-grace timer is active at `now` (used to skip repacking
    /// GPU uniforms while settled).
    pub(crate) fn animating(&self, now: f64) -> bool {
        if self.reduce_motion {
            let active_fade =
                |(_, _, at): (f32, f32, f64)| at != f64::NEG_INFINITY && (now - at) < REDUCE_FADE_S;
            return active_fade(self.appear_fade)
                || active_fade(self.morph_fade)
                || active_fade(self.inbox_fade)
                || active_fade(self.media_island_fade);
        }
        let settle = if self.shown { 2.0 } else { HIDE_SECONDS };
        (now - self.changed_at) < f64::from(settle)
            || !self.morph.is_settled(now, SETTLED)
            || !self.vol_pop.is_settled(now, SETTLED)
            || !self.inbox_anim.is_settled(now, SETTLED)
            || !self.perf_anim.is_settled(now, SETTLED)
            || !self.media_island_anim.is_settled(now, SETTLED)
            || self.media_island_leave_at.is_some()
            || !self.room_fill.is_settled(now, SETTLED)
            || !self.room_hover.is_settled(now, SETTLED)
            || self.vol_leave_at.is_some()
            || self
                .hover
                .iter()
                .any(|spring| !spring.is_settled(now, SETTLED))
    }

    /// Pop-in (calm visionOS arrive spring) or asymmetric fast pop-out of `drop`.
    fn appear_scale(&self, drop: WatchDrop, now: f64) -> f32 {
        if self.reduce_motion {
            let (from, to, at) = self.appear_fade;
            return smooth_fade(from, to, at, now);
        }
        let from = self.from[drop.index()];
        let t = (now - self.changed_at) as f32;
        if self.shown {
            let t = t - drop.stagger();
            if t <= 0.0 {
                return from;
            }
            // Snapped once settled, so the uniforms (and the GPU) rest.
            if WATCH_APPEAR_SPRING.envelope(from - 1.0, 0.0, t) < SETTLED {
                return 1.0;
            }
            (1.0 + WATCH_APPEAR_SPRING.solve(from - 1.0, 0.0, t).0).clamp(0.0, 1.05)
        } else if t >= HIDE_SECONDS {
            0.0
        } else {
            WATCH_HIDE_SPRING.solve(from, 0.0, t).0.max(0.0)
        }
    }

    /// Hover growth of `drop`, snapped to its target once settled.
    fn hover_scale(&self, drop: WatchDrop, now: f64) -> f32 {
        if self.reduce_motion {
            return 1.0;
        }
        let spring = &self.hover[drop.index()];
        if spring.is_settled(now, SETTLED) {
            spring.target()
        } else {
            spring.value(now)
        }
    }

    pub(crate) fn appear_progress(&self, now: f64) -> f32 {
        self.appear_scale(WatchDrop::Face, now).clamp(0.0, 1.0)
    }

    pub(crate) fn hovered(&self) -> Option<WatchDrop> {
        self.hovered
    }

    pub(crate) fn set_hovered(&mut self, drop: Option<WatchDrop>, now: f64) {
        if drop == self.hovered {
            return;
        }
        if !self.reduce_motion {
            if let Some(old) = self.hovered {
                self.hover[old.index()].set_target(1.0, now);
            }
            if let Some(new) = drop {
                self.hover[new.index()].set_target(HOVER_SCALE, now);
            }
        }
        self.hovered = drop;
    }

    fn layer_center(&self) -> Point {
        LAYER_CENTER
    }

    /// Layer pixels from `local` (`[-w/2..w/2, -h/2..h/2]` metres on `WATCH_SIZE_M`).
    pub(crate) fn local_to_layer(&self, local: [f32; 2]) -> Point {
        Point::new(
            (local[0] / WATCH_SIZE_M[0] + 0.5) * WATCH_SIZE_PX.0 as f32,
            (0.5 - local[1] / WATCH_SIZE_M[1]) * WATCH_SIZE_PX.1 as f32,
        )
    }

    fn clip_center_layer(&self, now: f64) -> (Point, f32) {
        if self.config.layout == WatchLayout::Recording {
            return (Point::new(360.0, 480.0), 0.0);
        }
        let half_w = match self.config.layout {
            WatchLayout::Standard => 198.0,
            WatchLayout::Music | WatchLayout::Recording => 232.0,
            WatchLayout::Compact => 55.0,
        };
        let offset = half_w + 48.0;
        let x = if self.config.hand == WatchHand::Right {
            360.0 - offset
        } else {
            360.0 + offset
        };
        let base = Point::new(x, 480.0);
        let scale = self.appear_scale(WatchDrop::Clip, now);
        let morph_fade = (1.0 - self.morph_progress(now).clamp(0.0, 1.0) * 2.0).clamp(0.0, 1.0);
        let radius = (CLIP_RADIUS * WATCH_PX_PER_M)
            * scale
            * self.hover_scale(WatchDrop::Clip, now)
            * morph_fade;
        (base, radius)
    }

    fn watch_capsule_rect(&self, now: f64) -> (Rect, f32) {
        let m = self.morph_progress(now);
        let lerp = |a: f32, b: f32| a + (b - a) * m;
        let appear = self.appear_scale(WatchDrop::Face, now);
        let scale = if self.reduce_motion {
            1.0
        } else if self.expanded || m > 0.25 {
            appear.min(1.0)
        } else {
            appear
        };
        let w = lerp(COLLAPSED_SHELL.w, EXPANDED_SHELL.w) * scale;
        let h = lerp(COLLAPSED_SHELL.h, EXPANDED_SHELL.h) * scale;
        let cx = lerp(COLLAPSED_SHELL.center().x, EXPANDED_SHELL.center().x);
        let cy = lerp(COLLAPSED_SHELL.center().y, EXPANDED_SHELL.center().y);
        let rx = (lerp(COLLAPSED_RX, EXPANDED_RX) * scale).min(w.min(h) * 0.5);
        (Rect::new(cx - w * 0.5, cy - h * 0.5, w, h), rx)
    }

    /// How far the drops beside the dashboard have grown: they sprout at the
    /// end of the morph and retract while Notifications opens.
    fn side_bubble_scale(&self, now: f64) -> f32 {
        let m = self.morph_progress(now);
        let ib = self.inbox_progress(now);
        ((m - 0.55) / 0.45).clamp(0.0, 1.0) * (1.0 - ib * 1.8).clamp(0.0, 1.0)
    }

    /// Centre, radius and growth of the room bubble.
    fn room_bubble(&self, now: f64) -> (Point, f32, f32) {
        let bm = self.side_bubble_scale(now);
        let hover = if self.reduce_motion {
            self.room_hover.target()
        } else {
            self.room_hover.value(now)
        };
        (
            Point::new(VOL_CX, ROOM_CY),
            ROOM_DIAMETER * 0.5 * bm * hover.clamp(0.9, 1.12),
            bm,
        )
    }

    /// Whether `local` is over the room bubble while the dashboard is open.
    fn room_hit(&self, local: [f32; 2], now: f64) -> bool {
        if self.room.is_none()
            || !self.shown
            || self.morph_progress(now) < 0.65
            || self.inbox_open
            || self.inbox_progress(now) > 0.35
        {
            return false;
        }
        let px = self.local_to_layer(local);
        let (center, _, bm) = self.room_bubble(now);
        bm >= 0.3 && (px.x - center.x).hypot(px.y - center.y) <= ROOM_DIAMETER * 0.5 + 8.0
    }

    fn volume_bubble_rect(&self, now: f64) -> (Rect, f32, f32) {
        let bm = self.side_bubble_scale(now);
        let vp = self.volume_progress(now);
        let lerp = |a: f32, b: f32| a + (b - a) * vp;
        let vw = lerp(VOL_IDLE_DIAMETER, VOL_BAR_WIDTH) * bm;
        let vh = lerp(VOL_IDLE_DIAMETER, VOL_BAR_HEIGHT) * bm;
        let y_bot = VOL_IDLE_CY + (VOL_BAR_BOTTOM_Y - VOL_IDLE_CY) * bm;
        let rect = Rect::new(VOL_CX - vw * 0.5, y_bot - vh, vw, vh);
        let rx = (vw.min(vh) * 0.5).max(1.0);
        (rect, rx, bm)
    }

    /// The drop under `point` (watch plane, metres) at `now` while collapsed.
    pub(crate) fn target(
        &self,
        point: Point,
        has_media: bool,
        clip: bool,
        now: f64,
    ) -> Option<WatchDrop> {
        if !self.shown || self.morph_progress(now) >= 0.5 {
            return None;
        }
        let px = self.to_layer(point);
        if clip && self.config.layout != WatchLayout::Recording {
            let (clip_c, clip_r) = self.clip_center_layer(now);
            if clip_r > 2.0 && (px.x - clip_c.x).hypot(px.y - clip_c.y) <= clip_r + HIT_MARGIN_PX {
                return Some(WatchDrop::Clip);
            }
        }
        if super::vision_watch::ENABLED {
            let face_local = Point::new(
                px.x - (COLLAPSED_SHELL.x - 12.0),
                px.y - (COLLAPSED_SHELL.y - 12.0),
            );
            let media_island_open = self.media_island_progress(now) > 0.05;
            return super::vision_watch::collapsed_hit_test(
                face_local,
                has_media,
                media_island_open,
                self.perf_pinned,
                self.config.layout,
                self.room.is_some(),
            );
        }
        let (shell, _) = self.watch_capsule_rect(now);
        let hit_shell = Rect::new(
            shell.x - HIT_MARGIN_PX,
            shell.y - HIT_MARGIN_PX,
            shell.w + 2.0 * HIT_MARGIN_PX,
            shell.h + 2.0 * HIT_MARGIN_PX,
        );
        if !hit_shell.contains(px) {
            return None;
        }
        if self.config.layout != WatchLayout::Compact {
            let mon_rect = Rect::new(
                shell.x + 10.0 + 236.0 - 4.0,
                shell.y + 10.0 + 4.0,
                84.0,
                84.0,
            );
            if mon_rect.contains(px) {
                return Some(WatchDrop::Monitor);
            }
        }
        Some(WatchDrop::Face)
    }

    /// Watch-plane point under a hit on the layer quad (`local` in metres
    /// from its centre, `+y` up, as `geometry::QuadHit::local`).
    pub(crate) fn plane_point(&self, local: [f32; 2]) -> Point {
        let center = self.layer_center();
        Point::new(local[0] + center.x, -local[1] + center.y)
    }

    /// Whether `local` (`[-w/2..w/2, -h/2..h/2]` metres) is over the Volume B
    /// hover sensor / expanded bar when expanded.
    pub(crate) fn volume_hit(&self, local: [f32; 2], now: f64) -> Option<f32> {
        if super::vision_watch::ENABLED {
            return None;
        }
        if !self.shown
            || self.morph_progress(now) < 0.65
            || self.inbox_open
            || self.inbox_progress(now) > 0.35
        {
            return None;
        }
        let px = self.local_to_layer(local);
        let (rect, _, bm) = self.volume_bubble_rect(now);
        if bm < 0.3 {
            return None;
        }
        let hit = Rect::new(rect.x - 10.0, rect.y - 8.0, rect.w + 20.0, rect.h + 16.0);
        hit.contains(px).then_some(px.y)
    }

    /// Hit-tests `local` (`[-w/2..w/2, -h/2..h/2]` metres on `WATCH_SIZE_M`)
    /// when expanded: checks Volume B bubble first, then Menú B controls.
    pub(crate) fn dashboard_target(
        &self,
        local: [f32; 2],
        now: f64,
    ) -> Option<WatchDashboardAction> {
        if !self.shown || !self.expanded || self.morph_progress(now) < 0.55 {
            return None;
        }
        if super::vision_watch::ENABLED {
            let pt = self.dashboard_local_point(local);
            let action =
                watch_face::dashboard_hit_test_in(pt.x, pt.y, self.inbox_open, self.perf_open)?;
            if action == WatchDashboardAction::RoomBubble && self.room.is_none() {
                return None;
            }
            return Some(action);
        }
        if self.volume_hit(local, now).is_some() {
            return Some(WatchDashboardAction::VolumeBubble);
        }
        if self.room_hit(local, now) {
            return Some(WatchDashboardAction::RoomBubble);
        }
        let pt = self.dashboard_local_point(local);
        watch_face::dashboard_hit_test(pt.x, pt.y, self.inbox_open)
    }

    /// Point in Menú B local dashboard coords (`[0..DASHBOARD_RECT.w, 0..DASHBOARD_RECT.h]`).
    pub(crate) fn dashboard_local_point(&self, local: [f32; 2]) -> Point {
        let px = self.local_to_layer(local);
        Point::new(px.x - DASHBOARD_ORIGIN_PX.x, px.y - DASHBOARD_ORIGIN_PX.y)
    }

    /// Whether `local` (`[-w/2..w/2, -h/2..h/2]` metres) lies over the expanded
    /// Menú B capsule (or Volume B bubble) rather than outer transparent margin.
    pub(crate) fn contains_expanded_point(&self, local: [f32; 2], now: f64) -> bool {
        if !self.shown || !self.expanded || self.morph_progress(now) < 0.55 {
            return false;
        }
        if self.volume_hit(local, now).is_some() || self.room_hit(local, now) {
            return true;
        }
        let px = self.local_to_layer(local);
        let hit_shell = Rect::new(
            EXPANDED_SHELL.x - HIT_MARGIN_PX,
            EXPANDED_SHELL.y - HIT_MARGIN_PX,
            EXPANDED_SHELL.w + 2.0 * HIT_MARGIN_PX,
            EXPANDED_SHELL.h + 2.0 * HIT_MARGIN_PX,
        );
        hit_shell.contains(px)
    }

    /// Whether `layer_y` falls on the bottom speaker tap region (or still-collapsed
    /// Volume B orb) so a tap toggles mute while dragging smoothly adjusts volume.
    pub(crate) fn is_volume_mute_zone(&self, layer_y: f32, now: f64) -> bool {
        if super::vision_watch::ENABLED {
            return super::vision_watch::is_volume_mute_zone(layer_y, self.perf_open);
        }
        self.volume_progress(now) <= 0.65 || layer_y >= VOL_MUTE_TAP_Y
    }

    fn to_layer(&self, point: Point) -> Point {
        let center = self.layer_center();
        Point::new(
            (point.x - center.x) * WATCH_PX_PER_M + WATCH_SIZE_PX.0 as f32 * 0.5,
            (point.y - center.y) * WATCH_PX_PER_M + WATCH_SIZE_PX.1 as f32 * 0.5,
        )
    }

    /// The «Gota» layer at `now`; `None` when nothing is visible.
    pub(crate) fn scene(
        &self,
        appearance: Appearance,
        face: &FaceLayout,
        now: f64,
    ) -> Option<GooScene> {
        let m = self.morph_progress(now).clamp(-0.03, 1.05);
        let appear = self.appear_scale(WatchDrop::Face, now);
        let min_w = COLLAPSED_SHELL.w * MIN_SCALE;
        let (shell, rx) = self.watch_capsule_rect(now);
        if shell.w < min_w || (!self.shown && !self.drawn(now)) {
            return None;
        }

        let mut field = GooField::new(SMOOTHNESS * WATCH_PX_PER_M);
        if !super::vision_watch::ENABLED {
            field.push(GooShape::rounded_rect(shell, rx));
        }

        // Optional Clip drop when collapsed.
        let clip_info = face.clip.and_then(|source| {
            let (clip_c, clip_r) = self.clip_center_layer(now);
            (clip_r >= MIN_SCALE * CLIP_RADIUS * WATCH_PX_PER_M).then_some((source, clip_c, clip_r))
        });
        if !super::vision_watch::ENABLED {
            if let Some((_, clip_c, clip_r)) = clip_info {
                field.push(GooShape::circle(clip_c, clip_r));
            }
        }

        // Volume B fused right-hand drop when expanded.
        let (vol_rect, vol_rx, bm) = self.volume_bubble_rect(now);
        if !super::vision_watch::ENABLED && bm > 0.03 {
            field.push(GooShape::circle(
                Point::new(VOL_NECK_X, VOL_IDLE_CY),
                18.0 * bm,
            ));
            field.push(GooShape::rounded_rect(vol_rect, vol_rx));
        }

        // The room bubble, a second drop under Volume B.
        let room = self
            .room
            .and(face.room)
            .map(|sources| (sources, self.room_bubble(now)))
            .filter(|(_, (_, _, bm))| *bm > 0.03);
        if !super::vision_watch::ENABLED {
            if let Some((_, (center, radius, bm))) = room {
                field.push(GooShape::circle(Point::new(VOL_NECK_X, ROOM_CY), 18.0 * bm));
                field.push(GooShape::circle(center, radius));
            }
        }

        let mut scene = GooScene::new(field, appearance.liquid());

        if !super::vision_watch::ENABLED {
            if let Some(((off, on), (center, radius, bm))) = room {
                let size = off.w * radius / (ROOM_DIAMETER * 0.5);
                scene.push_sprite(
                    GooSprite::new(off, center)
                        .sized(size, size)
                        .with_opacity(bm),
                );
                // Liquid pouring in from the middle, with the spring's bounce.
                let fill = if self.reduce_motion || self.room_fill.is_settled(now, SETTLED) {
                    self.room_fill.target()
                } else {
                    self.room_fill.value(now).clamp(0.0, 1.12)
                };
                if fill > 0.02 {
                    let poured = size * (0.25 + 0.75 * fill);
                    scene.push_sprite(
                        GooSprite::new(on, center)
                            .sized(poured, poured)
                            .with_opacity((fill * 2.0).min(1.0) * bm),
                    );
                }
            }
        }

        // Collapsed Watch sprite, materializing cleanly without scale(0) and cross-dissolving into Control Center.
        let appear_clamped = appear.clamp(0.0, 1.0);
        let w_op = (1.0 - m * 1.85).clamp(0.0, 1.0) * appear_clamped;
        if w_op > 0.02 {
            let visual_scale = if self.reduce_motion {
                1.0
            } else if super::vision_watch::ENABLED {
                0.90 + 0.10 * appear_clamped
            } else if self.expanded || m > 0.25 {
                appear_clamped
            } else {
                appear
            };
            let rise_y = if super::vision_watch::ENABLED && !self.reduce_motion {
                (1.0 - appear_clamped) * 8.0
            } else {
                0.0
            };
            let expand_scale = if super::vision_watch::ENABLED && !self.reduce_motion {
                visual_scale * (1.0 + 0.04 * m.clamp(0.0, 1.0))
            } else {
                visual_scale
            };
            let wy = if self.reduce_motion {
                0.0
            } else {
                -12.0 * (1.0 - w_op) + rise_y
            };
            let dy_face = if super::vision_watch::ENABLED {
                30.0 * expand_scale
            } else {
                0.0
            };
            let center = Point::new(shell.center().x, shell.center().y + wy + dy_face);
            scene.push_sprite(
                GooSprite::new(face.face, center)
                    .sized(face.face.w * expand_scale, face.face.h * expand_scale)
                    .with_opacity(w_op),
            );
        }

        // Clip drop sprite.
        if let Some((source, clip_c, clip_r)) = clip_info {
            let base_px = CLIP_RADIUS * WATCH_PX_PER_M;
            let sprite_size = 2.0 * clip_r * source.w / CONTENT_DIAMETER;
            let op = (clip_r / base_px).min(1.0) * (1.0 - m * 2.0).clamp(0.0, 1.0);
            if op > 0.02 {
                scene.push_sprite(
                    GooSprite::new(source, clip_c)
                        .sized(sprite_size, sprite_size)
                        .with_opacity(op),
                );
            }
        }

        // Expanded Control Center + dedicated Notifications sheet (cross-fading at full GPU smoothness).
        let m_op = if self.reduce_motion {
            m.clamp(0.0, 1.0) * appear_clamped
        } else {
            ((m - 0.18) / 0.62).clamp(0.0, 1.0) * appear_clamped
        };
        let ib = self.inbox_progress(now).clamp(0.0, 1.05);
        if super::vision_watch::ENABLED {
            let ib_clamped = ib.clamp(0.0, 1.0);
            let dash_op = if self.reduce_motion {
                m_op * (1.0 - ib_clamped)
            } else {
                m_op * (1.0 - ib_clamped * 1.35).clamp(0.0, 1.0)
            };
            if let Some(dashboard) = face.dashboard {
                if dash_op > 0.02 {
                    let sc = if self.reduce_motion {
                        1.0
                    } else {
                        (0.93 + 0.07 * m_op) * (1.0 - 0.03 * ib_clamped)
                    };
                    let my = if self.reduce_motion {
                        0.0
                    } else {
                        (1.0 - m_op) * 12.0 - 6.0 * ib_clamped
                    };
                    let center = Point::new(
                        DASHBOARD_ORIGIN_PX.x + DASHBOARD_RECT.w * 0.5,
                        DASHBOARD_ORIGIN_PX.y + DASHBOARD_RECT.h * 0.5 + my,
                    );
                    scene.push_sprite(
                        GooSprite::new(dashboard, center)
                            .sized(dashboard.w * sc, dashboard.h * sc)
                            .with_opacity(dash_op),
                    );
                }
            }
            if let Some(vision_inbox) = face.vision_inbox {
                let inbox_op = m_op
                    * if self.reduce_motion {
                        ib_clamped
                    } else {
                        ((ib_clamped - 0.10) / 0.90).clamp(0.0, 1.0)
                    };
                if inbox_op > 0.02 {
                    let sc = if self.reduce_motion {
                        1.0
                    } else {
                        (0.93 + 0.07 * m_op) * (0.94 + 0.06 * ib_clamped)
                    };
                    let my = if self.reduce_motion {
                        0.0
                    } else {
                        (1.0 - m_op) * 12.0 + (1.0 - ib_clamped) * 18.0
                    };
                    let center = Point::new(
                        DASHBOARD_ORIGIN_PX.x + DASHBOARD_RECT.w * 0.5,
                        DASHBOARD_ORIGIN_PX.y + DASHBOARD_RECT.h * 0.5 + my,
                    );
                    scene.push_sprite(
                        GooSprite::new(vision_inbox, center)
                            .sized(vision_inbox.w * sc, vision_inbox.h * sc)
                            .with_opacity(inbox_op),
                    );
                }
            }
        } else {
            if let Some(dashboard) = face.dashboard {
                if m_op > 0.02 {
                    let sc = 0.93 + 0.07 * m_op;
                    let my = (1.0 - m_op) * 12.0;
                    let center = Point::new(
                        DASHBOARD_ORIGIN_PX.x + DASHBOARD_RECT.w * 0.5,
                        DASHBOARD_ORIGIN_PX.y + DASHBOARD_RECT.h * 0.5 + my,
                    );
                    scene.push_sprite(
                        GooSprite::new(dashboard, center)
                            .sized(dashboard.w * sc, dashboard.h * sc)
                            .with_opacity(m_op),
                    );
                }
            }

            // Attached Notifications bubble springing directly out of the Notifications button (legacy only).
            if ib > 0.01 && m_op > 0.02 {
                if let Some(inbox_bubble) = face.inbox_bubble {
                    let sc = (0.14 + 0.86 * ib).clamp(0.05, 1.05);
                    let center = Point::new(
                        INBOX_ANCHOR_PX.x + (INBOX_FULL_CENTER_PX.x - INBOX_ANCHOR_PX.x) * ib,
                        INBOX_ANCHOR_PX.y + (INBOX_FULL_CENTER_PX.y - INBOX_ANCHOR_PX.y) * ib,
                    );
                    let op = (ib / 0.28).clamp(0.0, 1.0) * m_op;
                    scene.push_sprite(
                        GooSprite::new(inbox_bubble, center)
                            .sized(inbox_bubble.w * sc, inbox_bubble.h * sc)
                            .with_opacity(op),
                    );
                }
            }
        }

        // Volume B sprites (legacy only; Bento has integrated vertical volume slider).
        if !super::vision_watch::ENABLED && bm > 0.03 {
            let vp = self.volume_progress(now);
            if let Some(vol_idle) = face.vol_idle {
                let idle_op = (1.0 - vp * 2.4).clamp(0.0, 1.0) * bm;
                if idle_op > 0.02 {
                    let idle_c = Point::new(VOL_CX, vol_rect.bottom() - 38.0 * bm);
                    scene.push_sprite(
                        GooSprite::new(vol_idle, idle_c)
                            .sized(vol_idle.w * bm, vol_idle.h * bm)
                            .with_opacity(idle_op),
                    );
                }
            }
            if let Some(vol_bar) = face.vol_bar {
                let bar_op = ((vp - 0.25) / 0.65).clamp(0.0, 1.0) * bm;
                if bar_op > 0.02 {
                    let bar_c = Point::new(VOL_CX, VOL_BAR_BOTTOM_Y - VOL_BAR_HEIGHT * 0.5);
                    scene.push_sprite(
                        GooSprite::new(vol_bar, bar_c)
                            .sized(vol_bar.w * bm, vol_bar.h * bm)
                            .with_opacity(bar_op),
                    );
                }
            }
        }

        Some(scene)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::menu::watch_face::{self, FaceContent};
    use snail_ui::Fonts;

    const HEAD: RigidPose = RigidPose {
        position: [0.0, 1.6, 0.0],
        orientation: [0.0, 0.0, 0.0, 1.0],
    };

    /// Wrist anchor rotated across the chest with back-of-wrist turned toward the head when `facing`,
    /// or pointing straight ahead upright (back of right wrist facing right, not toward head) otherwise.
    fn grip(facing: bool) -> RigidPose {
        let position = [0.05, 1.22, -0.25];
        let orientation = if facing {
            // Pronated right forearm held across chest: fingers (-Z) point left (-X_world),
            // back of wrist (+X_local) turns up/back toward HEAD, pinky (-Y_local) tilts up-away.
            let to_eye = geometry::normalize(geometry::sub(HEAD.position, position)).unwrap();
            let neg_z = [-1.0, 0.0, 0.0];
            let x = to_eye;
            let z = geometry::scale(neg_z, -1.0);
            let y = geometry::normalize(geometry::cross(z, x)).unwrap();
            geometry::from_axes(x, y, z)
        } else {
            RigidPose::IDENTITY.orientation
        };
        RigidPose {
            position,
            orientation,
        }
    }

    /// The head looking down at `target`.
    fn looking_at(target: geometry::Vec3) -> RigidPose {
        let back = geometry::normalize(geometry::sub(HEAD.position, target)).unwrap();
        let x = geometry::normalize(geometry::cross([0.0, 1.0, 0.0], back)).unwrap();
        RigidPose {
            orientation: geometry::from_axes(x, geometry::cross(back, x), back),
            ..HEAD
        }
    }

    #[test]
    fn gaze_shows_at_once_and_holds_before_hiding() {
        let mut gaze = GazeGesture::default();
        let raised = GazeSample {
            roll: 0.9,
            facing: 0.9,
            looking: 0.95,
        };
        assert!(gaze.update(Some(raised), 0.0));
        // Between GLANCE_KEEP and GLANCE_SHOW stays visible.
        let between = GazeSample {
            roll: 0.55,
            facing: 0.25,
            looking: 0.45,
        };
        assert!(gaze.update(Some(between), 1.0));
        let away = GazeSample {
            looking: 0.2,
            ..raised
        };
        assert!(gaze.update(Some(away), 2.0));
        assert!(gaze.update(Some(away), 2.2));
        assert!(
            gaze.update(Some(raised), 2.25),
            "looking back resets hide timer"
        );
        // Must stay shown at least GLANCE_HOLD_S (0.30s) while looking away before hiding.
        assert!(gaze.update(Some(away), 2.60));
        assert!(!gaze.update(Some(away), 2.95));
        // Losing tracking hides at once.
        assert!(!gaze.update(None, 3.0));
    }

    #[test]
    fn the_hands_at_rest_or_unwatched_do_not_show_the_watch() {
        let watch = Watch::new(WatchSettings {
            hand: WatchHand::Right,
            ..WatchSettings::default()
        });
        let facing = grip(true);
        let frame = watch.place(facing, HEAD).unwrap();
        let watched = looking_at(frame.plane.position);
        let sample = GazeSample::measure(frame.plane, watched).unwrap();
        assert!(
            sample.passes(GLANCE_SHOW_ROLL, GLANCE_SHOW_FACING, GLANCE_SHOW_LOOKING),
            "{sample:?}"
        );
        // Looking straight ahead instead of at the wrist.
        let ahead = GazeSample::measure(frame.plane, HEAD).unwrap();
        assert!(
            !ahead.passes(GLANCE_SHOW_ROLL, GLANCE_SHOW_FACING, GLANCE_SHOW_LOOKING),
            "{ahead:?}"
        );
        // Controller at rest pointing forward: back of wrist points sideways (+X), not toward eyes.
        let level = grip(false);
        let frame = watch.place(level, HEAD).unwrap();
        let level = GazeSample::measure(frame.plane, looking_at(frame.plane.position)).unwrap();
        assert!(
            !level.passes(GLANCE_SHOW_ROLL, GLANCE_SHOW_FACING, GLANCE_SHOW_LOOKING),
            "{level:?}"
        );
    }

    #[test]
    fn watch_is_rigidly_attached_to_back_of_wrist_without_billboarding() {
        let anchor = grip(false);
        let other_head = RigidPose {
            position: [1.5, 2.2, 0.8],
            orientation: geometry::yaw_rotation(1.0),
        };
        let right = Watch::new(WatchSettings {
            hand: WatchHand::Right,
            ..WatchSettings::default()
        });
        let frame_r = right.place(anchor, HEAD).unwrap();
        // Head position must NOT rotate or move the rigid wrist-worn watch!
        assert_eq!(right.place(anchor, other_head).unwrap(), frame_r);
        let r_offset = geometry::sub(frame_r.plane.position, anchor.position);
        assert!(
            (r_offset[0] - 0.04).abs() < 1e-4
                && (r_offset[1] + 0.048).abs() < 1e-4
                && (r_offset[2] - 0.16).abs() < 1e-4,
            "right wrist offset: {r_offset:?}"
        );
        let r_normal = geometry::rotate(frame_r.plane.orientation, [0.0, 0.0, 1.0]);
        assert!(
            (r_normal[0] - 1.0).abs() < 1e-4,
            "right watch faces out +X back of wrist: {r_normal:?}"
        );

        let left = Watch::new(WatchSettings {
            hand: WatchHand::Left,
            ..WatchSettings::default()
        });
        let frame_l = left.place(anchor, HEAD).unwrap();
        let l_offset = geometry::sub(frame_l.plane.position, anchor.position);
        assert!(
            (l_offset[0] + 0.04).abs() < 1e-4
                && (l_offset[1] + 0.048).abs() < 1e-4
                && (l_offset[2] - 0.16).abs() < 1e-4,
            "left wrist offset: {l_offset:?}"
        );
        let l_normal = geometry::rotate(frame_l.plane.orientation, [0.0, 0.0, 1.0]);
        assert!(
            (l_normal[0] + 1.0).abs() < 1e-4,
            "left watch faces out -X back of wrist: {l_normal:?}"
        );

        // Layer shifts by LAYER_CENTER relative to watch plane axes.
        let shift = geometry::sub(frame_r.layer_pose.position, frame_r.plane.position);
        let x = geometry::rotate(frame_r.plane.orientation, [1.0, 0.0, 0.0]);
        let y = geometry::rotate(frame_r.plane.orientation, [0.0, 1.0, 0.0]);
        assert!((geometry::dot(shift, x) - LAYER_CENTER.x).abs() < 1e-5);
        assert!((geometry::dot(shift, y) + LAYER_CENTER.y).abs() < 1e-5);
        assert_eq!(WatchHand::Left.laser(), RIGHT);
        assert_eq!(WatchHand::Right.laser(), LEFT);
    }

    #[test]
    fn a_bare_wrist_wears_the_watch_on_its_back_on_both_hands() {
        // Forearm turned so the back of the hand looks up and a little toward the head.
        let tilt = geometry::normalize_quat(geometry::mul_quat(
            geometry::yaw_rotation(0.6),
            geometry::pitch_rotation(-0.4),
        ));
        let wrist = RigidPose {
            position: [0.1, 1.2, -0.3],
            orientation: tilt,
        };
        let back_of_hand = geometry::rotate(tilt, [0.0, 1.0, 0.0]);
        let forearm = geometry::rotate(tilt, [0.0, 0.0, 1.0]);
        for hand in [WatchHand::Left, WatchHand::Right] {
            let watch = Watch::new(WatchSettings {
                hand,
                ..WatchSettings::default()
            });
            let frame = watch.place(watch.anchor_from_wrist(wrist), HEAD).unwrap();
            let normal = geometry::rotate(frame.plane.orientation, [0.0, 0.0, 1.0]);
            assert!(
                geometry::dot(normal, back_of_hand) > 0.999,
                "{hand:?}: the face looks out of the back of the hand"
            );
            let along = geometry::rotate(frame.plane.orientation, [1.0, 0.0, 0.0]);
            assert!(
                geometry::dot(along, forearm).abs() > 0.999,
                "{hand:?}: the watch lies along the forearm"
            );
            let offset = geometry::sub(frame.plane.position, wrist.position);
            assert!((geometry::dot(offset, back_of_hand) - WRIST_LIFT_M).abs() < 1e-4);
            assert!((geometry::dot(offset, forearm) - WRIST_BACK_M).abs() < 1e-4);
            assert!(
                geometry::length(offset) < 0.065,
                "within reach of the other hand"
            );
        }
    }

    #[test]
    fn drops_pop_in_with_a_bounce_and_pop_out() {
        let mut watch = Watch::new(WatchSettings {
            mode: WatchMode::Always,
            ..WatchSettings::default()
        });
        let grip = Some(grip(false));
        watch.update(grip, Some(HEAD), false, 10.0);
        assert!(watch.shown());
        assert_eq!(
            watch.appear_scale(WatchDrop::Clip, 10.02),
            0.0,
            "clip staggered"
        );
        let peak = (0..60)
            .map(|step| watch.appear_scale(WatchDrop::Face, 10.0 + f64::from(step) * 0.01))
            .fold(0.0_f32, f32::max);
        assert!(
            (0.99..=1.05).contains(&peak),
            "calm visionOS settle, peak {peak}"
        );
        assert!((watch.appear_scale(WatchDrop::Clip, 12.0) - 1.0).abs() < 1e-3);
        assert!(!watch.animating(12.0));
        // Settled drops are exactly still: the layer is not redrawn.
        let face = FaceLayout {
            face: watch_face::FACE_SPRITE_RECT,
            clip: None,
            dashboard: None,
            vol_idle: None,
            vol_bar: None,
            inbox_bubble: None,
            vision_inbox: None,
            room: None,
        };
        let scene = |now| {
            watch
                .scene(Appearance::Nacar, &face, now)
                .unwrap()
                .uniforms()
        };
        assert_eq!(scene(12.1), scene(13.0));
        assert_ne!(scene(10.1), scene(10.12), "still materializing");

        // Tracking lost: closes quickly, then nothing is drawn.
        watch.update(None, Some(HEAD), false, 20.0);
        assert!(!watch.shown());
        assert!(watch.drawn(20.08) && watch.animating(20.08));
        assert!(watch.appear_scale(WatchDrop::Face, 20.08) < 0.7);
        assert!(!watch.drawn(20.28));

        // Off never shows, not even with the menu open.
        let mut off = Watch::new(WatchSettings {
            mode: WatchMode::Off,
            ..WatchSettings::default()
        });
        off.update(grip, Some(HEAD), true, 1.0);
        assert!(!off.shown());
        // Gaze mode shows with the menu open.
        let mut gaze = Watch::new(WatchSettings::default());
        gaze.update(grip, Some(HEAD), true, 1.0);
        assert!(gaze.shown());
    }

    #[test]
    fn laser_targets_follow_watch_b_monitor_and_clip_and_menu_b_volume() {
        let mut watch = Watch::new(WatchSettings {
            mode: WatchMode::Always,
            hand: WatchHand::Right,
            ..WatchSettings::default()
        });
        assert_eq!(
            watch.target(MONITOR_CENTER, true, false, 0.0),
            None,
            "hidden"
        );
        watch.update(Some(grip(false)), Some(HEAD), false, 0.0);
        let now = 5.0;
        assert_eq!(
            watch.target(MONITOR_CENTER, true, false, now),
            Some(WatchDrop::Monitor)
        );
        assert_eq!(
            watch.target(Point::new(-0.02, 0.0), true, false, now),
            Some(WatchDrop::Face)
        );
        let outside_x = if super::super::vision_watch::ENABLED {
            -0.115
        } else {
            -0.09
        };
        assert_eq!(
            watch.target(Point::new(outside_x, 0.0), true, false, now),
            None
        );
        // Clip drop on right hand (left edge) and left hand (mirrored right edge).
        assert_eq!(
            watch.target(CLIP_CENTER, true, true, now),
            Some(WatchDrop::Clip)
        );
        assert_ne!(
            watch.target(CLIP_CENTER, true, false, now),
            Some(WatchDrop::Clip)
        );
        assert_eq!(watch.plane_point([0.0, 0.0]), LAYER_CENTER);
        let monitor = Point::new(
            MONITOR_CENTER.x - LAYER_CENTER.x,
            LAYER_CENTER.y - MONITOR_CENTER.y,
        );
        assert_eq!(
            watch.target(watch.plane_point([monitor.x, monitor.y]), true, false, now),
            Some(WatchDrop::Monitor)
        );

        let mut left = Watch::new(WatchSettings {
            mode: WatchMode::Always,
            hand: WatchHand::Left,
            ..WatchSettings::default()
        });
        left.update(Some(grip(false)), Some(HEAD), false, 0.0);
        let left_clip_x = 360.0 + (198.0 + 48.0);
        let clip_right_px = Point::new((left_clip_x - 360.0) / WATCH_PX_PER_M, 0.0);
        assert_eq!(
            left.target(clip_right_px, true, true, now),
            Some(WatchDrop::Clip)
        );

        // Expand Watch B -> Menú B and check Volume B hover + 220 ms leave grace.
        watch.set_expanded(true, 10.0);
        assert!(watch.animating(10.1));
        assert!(watch.morph_progress(12.0) > 0.99);
        assert!(!watch.animating(12.0));

        let vol_local = if super::super::vision_watch::ENABLED {
            let v_center = super::super::vision_watch::volume_rect(false).center();
            let px = DASHBOARD_ORIGIN_PX.x + v_center.x;
            let py = DASHBOARD_ORIGIN_PX.y + v_center.y;
            [
                (px / WATCH_SIZE_PX.0 as f32 - 0.5) * WATCH_SIZE_M[0],
                (0.5 - py / WATCH_SIZE_PX.1 as f32) * WATCH_SIZE_M[1],
            ]
        } else {
            [
                (VOL_CX / WATCH_SIZE_PX.0 as f32 - 0.5) * WATCH_SIZE_M[0],
                (0.5 - VOL_IDLE_CY / WATCH_SIZE_PX.1 as f32) * WATCH_SIZE_M[1],
            ]
        };
        assert_eq!(
            watch.dashboard_target(vol_local, 12.0),
            Some(WatchDashboardAction::VolumeBubble)
        );
        watch.update_volume_hover(true, false, 12.0);
        assert!(watch.volume_progress(13.0) > 0.99);
        // Brief pointer exit inside 220 ms stays open.
        watch.update_volume_hover(false, false, 13.1);
        assert!(watch.vol_hovered);
        watch.update_volume_hover(false, false, 13.35);
        assert!(!watch.vol_hovered);
        assert!(watch.volume_progress(15.0) < 0.01);
    }

    #[test]
    fn room_bubble_hangs_under_volume_only_with_passthrough() {
        let mut watch = Watch::new(WatchSettings {
            mode: WatchMode::Always,
            ..WatchSettings::default()
        });
        watch.update(Some(grip(false)), Some(HEAD), false, 0.0);
        watch.set_expanded(true, 1.0);
        let local = |x: f32, y: f32| {
            [
                (x / WATCH_SIZE_PX.0 as f32 - 0.5) * WATCH_SIZE_M[0],
                (0.5 - y / WATCH_SIZE_PX.1 as f32) * WATCH_SIZE_M[1],
            ]
        };
        let room = if super::super::vision_watch::ENABLED {
            let r_center = super::super::vision_watch::room_rect(false).center();
            local(
                DASHBOARD_ORIGIN_PX.x + r_center.x,
                DASHBOARD_ORIGIN_PX.y + r_center.y,
            )
        } else {
            local(VOL_CX, ROOM_CY)
        };
        assert_eq!(watch.dashboard_target(room, 3.0), None);
        watch.set_room(Some(false), 3.0);
        assert_eq!(
            watch.dashboard_target(room, 3.0),
            Some(WatchDashboardAction::RoomBubble)
        );
        assert!(watch.contains_expanded_point(room, 3.0));
        // Switching it on pours the liquid in, then rests.
        watch.set_room(Some(true), 4.0);
        assert!(watch.animating(4.1));
        assert!(!watch.animating(8.0));
        // The open volume bar never steals the bubble's presses.
        watch.update_volume_hover(true, false, 8.0);
        assert_eq!(
            watch.dashboard_target(room, 10.0),
            Some(WatchDashboardAction::RoomBubble)
        );
        // Notifications covers both drops.
        watch.set_inbox_open(true, 11.0);
        assert_ne!(
            watch.dashboard_target(room, 13.0),
            Some(WatchDashboardAction::RoomBubble)
        );
    }

    #[test]
    fn scene_stays_inside_the_layer_across_morph_and_volume_springs_in_both_hands() {
        let mut fonts = Fonts::with_set(Appearance::Nacar.font_category().set()).unwrap();
        let collapsed_content = FaceContent {
            clip: Some(watch_face::ClipBadge {
                recording: true,
                paused: false,
                saving: true,
                buffered_s: 30,
            }),
            ..FaceContent::sample()
        };
        let (atlas, collapsed_layout) =
            watch_face::paint(&mut fonts, Appearance::Nacar, &collapsed_content);
        let expanded_content = FaceContent {
            expanded: true,
            desktop_open: true,
            room: Some(watch_face::RoomBadge {
                on: true,
                mix_percent: 25,
                window: false,
            }),
            ..FaceContent::sample()
        };
        let (_, expanded_layout) =
            watch_face::paint(&mut fonts, Appearance::Nacar, &expanded_content);
        for hand in [WatchHand::Right, WatchHand::Left] {
            let mut watch = Watch::new(WatchSettings {
                mode: WatchMode::Always,
                hand,
                ..WatchSettings::default()
            });
            watch.update(Some(grip(false)), Some(HEAD), false, 0.0);
            watch.set_hovered(Some(WatchDrop::Clip), 0.1);
            let (width, height) = (WATCH_SIZE_PX.0 as f32, WATCH_SIZE_PX.1 as f32);

            let assert_bounds = |scene: &GooScene, tag: &str| {
                let bounds = scene.field.cull_bounds();
                assert!(
                    bounds.x >= 0.0
                        && bounds.y >= 0.0
                        && bounds.right() <= width
                        && bounds.bottom() <= height,
                    "{hand:?} {tag}: {bounds:?}"
                );
                for sprite in scene.sprites() {
                    let b = sprite.bounds();
                    assert!(
                        b.x >= 0.0 && b.right() <= width && b.y >= 0.0 && b.bottom() <= height,
                        "{hand:?} {tag}: sprite {b:?}"
                    );
                }
            };

            // Collapsed pop-in frames.
            for step in 1..=80 {
                let t = step as f64 * 0.02;
                if let Some(scene) = watch.scene(Appearance::Nacar, &collapsed_layout, t) {
                    assert_bounds(&scene, &format!("collapsed t={t:.2}"));
                }
            }

            // Expanded Menú B + Volume B hover + Notifications bubble spring frames.
            watch.set_expanded(true, 3.0);
            watch.set_room(Some(false), 3.0);
            watch.set_room(Some(true), 3.1);
            watch.update_volume_hover(true, false, 3.2);
            for step in 1..=60 {
                let t = 3.0 + step as f64 * 0.02;
                if let Some(scene) = watch.scene(Appearance::Nacar, &expanded_layout, t) {
                    assert_bounds(&scene, &format!("expanded t={t:.2}"));
                }
            }
            watch.set_inbox_open(true, 4.3);
            for step in 1..=45 {
                let t = 4.3 + step as f64 * 0.02;
                if let Some(scene) = watch.scene(Appearance::Nacar, &expanded_layout, t) {
                    assert_bounds(&scene, &format!("inbox t={t:.2}"));
                }
            }
            let settled = watch
                .scene(Appearance::Nacar, &expanded_layout, 6.0)
                .unwrap();
            preview(&settled, &atlas, &format!("watch_{hand:?}"));
        }

        let mut watch = Watch::new(WatchSettings {
            mode: WatchMode::Always,
            ..WatchSettings::default()
        });
        watch.update(Some(grip(false)), Some(HEAD), false, 0.0);
        watch.set_expanded(true, 3.0);
        assert_eq!(watch.quad_size(), WATCH_SIZE_M);
        let play_rect = watch_face::dashboard_buttons(false)
            .into_iter()
            .find(|(_, a)| *a == WatchDashboardAction::MediaPlayPause)
            .unwrap()
            .0;
        let px = play_rect.center().x + DASHBOARD_ORIGIN_PX.x;
        let py = play_rect.center().y + DASHBOARD_ORIGIN_PX.y;
        let local = [
            (px / WATCH_SIZE_PX.0 as f32 - 0.5) * WATCH_SIZE_M[0],
            (0.5 - py / WATCH_SIZE_PX.1 as f32) * WATCH_SIZE_M[1],
        ];
        assert_eq!(
            watch.dashboard_target(local, 5.0),
            Some(WatchDashboardAction::MediaPlayPause)
        );
    }

    /// With `SNAIL_ROCIO_PREVIEW=dir`, writes the watch as a PPM.
    fn preview(scene: &GooScene, atlas: &snail_ui::Canvas, name: &str) {
        let Some(dir) = std::env::var_os("SNAIL_ROCIO_PREVIEW") else {
            return;
        };
        let mut canvas = snail_ui::Canvas::new(WATCH_SIZE_PX.0, WATCH_SIZE_PX.1);
        canvas.goo_scene(scene, atlas);
        std::fs::create_dir_all(&dir).expect("preview directory");
        let path = std::path::Path::new(&dir).join(format!("{name}.ppm"));
        std::fs::write(
            path,
            snail_ui::encode_ppm(&canvas, snail_ui::Color::hex(0x2B3036)),
        )
        .expect("write");
    }

    /// Opened on a bare wrist the menu leaves the hand, floats ~0.6 m away
    /// by the watch arm, rests through small head turns, follows big ones
    /// facing the eyes, does not mind losing the wrist, and goes back on
    /// closing. A controller watch never floats.
    #[test]
    fn a_bare_wrist_menu_floats_by_the_arm_and_lazily_follows_the_head() {
        let mut watch = Watch::new(WatchSettings {
            mode: WatchMode::Always,
            hand: WatchHand::Right,
            ..WatchSettings::default()
        });
        let anchor = grip(true);
        let wrist = watch.place(anchor, HEAD);
        watch.update(Some(anchor), Some(HEAD), false, 0.0);
        assert_eq!(watch.follow(wrist, Some(HEAD), false, 0.0), wrist);
        watch.set_expanded(true, 0.0);
        assert_eq!(
            watch.follow(wrist, Some(HEAD), false, 0.0),
            wrist,
            "a controller never floats"
        );
        assert!(!watch.is_afloat());

        // It leaves from the wrist itself…
        let first = watch.follow(wrist, Some(HEAD), true, 0.0).unwrap();
        assert_eq!(first.plane.position, wrist.unwrap().plane.position);
        // …and glides to its place, out to the right and a bit low.
        let mut now = 0.0;
        let mut frame = first;
        while now < 3.0 {
            now += 1.0 / 72.0;
            frame = watch.follow(wrist, Some(HEAD), true, now).unwrap();
        }
        let offset = geometry::sub(frame.plane.position, HEAD.position);
        let distance = geometry::length(offset);
        assert!(
            (0.5..=0.7).contains(&distance),
            "{distance} m from the eyes"
        );
        assert!(
            offset[0] > 0.1 && offset[1] < -0.1 && offset[2] < -0.5,
            "{offset:?}"
        );
        let normal = geometry::rotate(frame.plane.orientation, [0.0, 0.0, 1.0]);
        let to_eye = geometry::normalize(geometry::scale(offset, -1.0)).unwrap();
        assert!(geometry::dot(normal, to_eye) > 0.999, "faces the eyes");

        // A small head turn (10°) leaves it where it is, even with the wrist lost.
        let turned = |yaw: f32| RigidPose {
            orientation: geometry::yaw_rotation(yaw),
            ..HEAD
        };
        let rest = frame.plane.position;
        for _ in 0..72 {
            now += 1.0 / 72.0;
            watch.update(None, Some(turned(0.17)), false, now);
            frame = watch.follow(None, Some(turned(0.17)), true, now).unwrap();
        }
        assert!(geometry::length(geometry::sub(frame.plane.position, rest)) < 1e-4);
        assert!(watch.is_expanded(), "losing the wrist keeps it open");
        // A big one (45°) brings it along, gliding rather than jumping.
        now += 1.0 / 72.0;
        let step = watch.follow(None, Some(turned(0.8)), true, now).unwrap();
        let moved = geometry::length(geometry::sub(step.plane.position, rest));
        assert!(moved > 0.0 && moved < 0.05, "{moved} m in one frame");
        for _ in 0..216 {
            now += 1.0 / 72.0;
            frame = watch.follow(None, Some(turned(0.8)), true, now).unwrap();
        }
        let target = watch.float_target(turned(0.8));
        assert!(geometry::length(geometry::sub(frame.plane.position, target)) < FLOAT_SETTLE_M);

        // Closing, it goes back onto the wrist and is a watch again.
        watch.set_expanded(false, now);
        let leaving = watch.follow(wrist, Some(HEAD), true, now).unwrap();
        assert_eq!(leaving.plane.position, frame.plane.position);
        // Re-expanding halfway through the return glides smoothly from the
        // midway position instead of snapping back to where it started closing.
        now += FLOAT_RETURN_S * 0.5;
        let midway = watch.follow(wrist, Some(HEAD), true, now).unwrap();
        watch.set_expanded(true, now);
        now += 1.0 / 72.0;
        let reversed = watch.follow(wrist, Some(HEAD), true, now).unwrap();
        let jump = geometry::length(geometry::sub(
            reversed.plane.position,
            midway.plane.position,
        ));
        assert!(jump < 0.05, "re-expanding mid-return jumped {jump} m");

        // Closing again completes the return onto the wrist.
        watch.set_expanded(false, now);
        let _ = watch.follow(wrist, Some(HEAD), true, now).unwrap();
        now += FLOAT_RETURN_S + 0.01;
        assert_eq!(watch.follow(wrist, Some(HEAD), true, now), wrist);
        assert!(!watch.is_afloat());
    }

    #[test]
    fn inbox_sheet_crossfades_smoothly_and_reduce_motion_uses_opacity_only() {
        let mut watch = Watch::new(WatchSettings {
            mode: WatchMode::Always,
            ..WatchSettings::default()
        });
        let grip = Some(RigidPose {
            position: [0.05, 1.22, -0.25],
            orientation: [0.0, 0.0, 0.0, 1.0],
        });
        watch.update(grip, Some(HEAD), false, 0.0);
        watch.set_expanded(true, 1.0);
        let layout = FaceLayout {
            face: watch_face::FACE_SPRITE_RECT,
            clip: None,
            dashboard: Some(watch_face::DASHBOARD_SPRITE_RECT),
            vol_idle: None,
            vol_bar: None,
            inbox_bubble: None,
            vision_inbox: Some(watch_face::VISION_INBOX_SPRITE_RECT),
            room: None,
        };
        watch.set_inbox_open(true, 3.0);
        let mid = watch.scene(Appearance::Nacar, &layout, 3.10).unwrap();
        assert_eq!(
            mid.sprites().len(),
            2,
            "dashboard & inbox cross-fade mid-transition"
        );
        let end = watch.scene(Appearance::Nacar, &layout, 5.0).unwrap();
        assert_eq!(
            end.sprites().len(),
            1,
            "settled inbox shows only the inbox sheet"
        );

        // Reduce motion: fades opacity at fixed scale instead of 1-frame snap or spatial zoom.
        let mut rm = Watch::new(WatchSettings {
            mode: WatchMode::Always,
            ..WatchSettings::default()
        });
        rm.set_reduce_motion(true);
        rm.update(grip, Some(HEAD), false, 10.0);
        assert!(rm.animating(10.05));
        let fade_in = rm.scene(Appearance::Nacar, &layout, 10.07).unwrap();
        assert_eq!(fade_in.sprites().len(), 1);
        let sprite = &fade_in.sprites()[0];
        assert!(sprite.opacity > 0.2 && sprite.opacity < 0.8);
        assert!((sprite.width - watch_face::FACE_SPRITE_RECT.w).abs() < 1e-3);
        rm.set_expanded(true, 11.0);
        assert!(rm.animating(11.05));
        rm.set_inbox_open(true, 12.0);
        assert!(rm.animating(12.05));
        assert!(!rm.animating(12.20));
    }
}

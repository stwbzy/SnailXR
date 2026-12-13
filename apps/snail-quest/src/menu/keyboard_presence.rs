//! Presence state machine for the virtual keyboard and its collapsed bubble
//! (PR #67, `KEYBOARD_BUBBLE_PLAN.md`; motion redone in
//! `KEYBOARD_FIXES_PLAN.md`).
//!
//! Pure logic running on the XR thread, sampled every display frame:
//!
//! ```text
//! Shown ──hide / 15 s idle──▶ Hiding ──▶ Hidden (floating bubble)
//!   ▲                                       │ tap, or laser after an idle close
//!   └──────────────── Showing ◀─────────────┘
//! ```
//!
//! Every transition is driven by one «openness» value `v` (`0` = bubble,
//! `1` = keyboard): the keyboard's shape is a pure function of `v`, and each
//! transition only retimes `v`. So a `hide()` in the middle of a show (or the
//! other way round) continues from the exact current shape, without a jump.
//!
//! The shape is liquid: closing, the keyboard first flattens into a band, then
//! that band rolls into the drop; opening, the drop swells and bursts, the
//! band stretches out sideways first and then fills downward, overshooting a
//! little like jelly. Only `Shown` accepts key presses; only `Hidden` accepts
//! bubble taps.

use snail_ui::motion::{idle_float, Spring, SpringParams};

/// Seconds without the laser on the keyboard before it closes by itself.
pub(crate) const AUTO_HIDE_IDLE_S: f32 = 15.0;
/// Last seconds of that wait in which the keyboard dims, so the close is
/// announced and a glance with the laser keeps it open.
pub(crate) const DOZE_S: f32 = 3.0;
/// Opacity lost at full doze (just before the idle close).
const DOZE_DIM: f32 = 0.45;
/// How fast the doze dim follows its target (1/s): waking is quick, dozing
/// already eases in over [`DOZE_S`].
const DOZE_RATE: f32 = 9.0;
/// Laser dwell on the bubble that reopens a keyboard closed for inactivity.
pub(crate) const HOVER_REOPEN_S: f32 = 0.24;

/// Duration of a close asked for (Hide key, toolbar, watch).
pub(crate) const HIDE_DURATION_S: f32 = 0.40;
/// Duration of the slower, softer close after [`AUTO_HIDE_IDLE_S`].
pub(crate) const AUTO_HIDE_DURATION_S: f32 = 0.75;
/// Duration of the opening from the bubble.
pub(crate) const SHOW_DURATION_S: f32 = 0.46;
/// The bubble swells and bursts during the first part of the opening.
pub(crate) const BUBBLE_BURST_S: f32 = 0.20;
/// Openness below which the bubble starts to form while closing, so the
/// keyboard pours into a drop that is already there.
const BUBBLE_EMERGE_V: f32 = 0.30;

/// Bubble scale factor while hovered by a controller laser.
pub(crate) const BUBBLE_HOVER_SCALE: f32 = 1.12;
/// How much the bubble swells while bursting open.
const BUBBLE_BURST_SWELL: f32 = 0.30;

/// Smallest keyboard width and height, as a fraction of the full size, at
/// `v = 0` (about the bubble's size, so the keyboard ends inside the drop).
const MIN_SCALE_X: f32 = 0.07;
const MIN_SCALE_Y: f32 = 0.025;
/// Openness at which the keyboard is fully wide; height starts filling at
/// [`FILL_Y_FROM`]. The width leading the height is what makes it read as
/// liquid spreading out of the drop.
const SPREAD_X_UNTIL: f32 = 0.70;
const FILL_Y_FROM: f32 = 0.18;
/// Openness at which the keyboard is fully opaque.
const OPAQUE_FROM: f32 = 0.6;
/// Openness below which the keyboard is fully transparent.
const OPAQUE_UNTIL: f32 = 0.05;
/// Overshoot past `v = 1` stretches the height more than the width: jelly.
const JELLY_X: f32 = 0.45;
const JELLY_Y: f32 = 1.10;
/// Spring of the opening: starts from rest (no first-frame jump), bursts, and
/// overshoots ~4 % (jelly) before settling inside [`SHOW_DURATION_S`].
const SHOW_SPRING: SpringParams = SpringParams::new(2.4, 0.72);
/// Depth of the short inhale that opens a requested close.
const HIDE_INHALE: f32 = 0.06;

/// Pop-in spring of the bubble after a requested close: snappy, bouncy.
const BUBBLE_POP_SPRING: SpringParams = SpringParams::new(3.2, 0.50);
/// Pop-in spring after an idle close: slower and calm, it is going to sleep.
const BUBBLE_SLEEP_SPRING: SpringParams = SpringParams::new(2.0, 0.78);
/// Spring driving the centered orb → pill hover expansion.
const BUBBLE_MORPH_SPRING: SpringParams = SpringParams::new(2.4, 0.66);
/// Initial non-zero scale when the bubble spawns so the quad is valid on its
/// first frame and grows smoothly from tiny to full size.
const BUBBLE_POP_START_SCALE: f32 = 0.10;
/// Deterministic seed for `snail_ui::motion::idle_float`.
const BUBBLE_FLOAT_ID: u32 = 0x4B42_4442;

/// Per-frame visual transform of the keyboard quad.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct KeyboardVisualTransform {
    /// Width and height scale factors applied to the keyboard quad.
    pub scale: [f32; 2],
    /// Position blend toward the bubble anchor (`0.0` = keyboard, `1.0` = bubble).
    pub slide: f32,
    /// Layer opacity (`0.0..=1.0`).
    pub opacity: f32,
}

/// Per-frame visual transform of the collapsed keyboard bubble quad.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BubbleVisualTransform {
    /// Scale relative to the bubble's base diameter.
    pub scale: f32,
    /// Layer opacity (`0.0..=1.0`).
    pub opacity: f32,
    /// Local-plane idle float offset `[dx, dy]` in metres (`+y` up).
    pub float_offset: [f32; 2],
    /// Whether the bubble texture should paint its accent hover ring.
    pub hovered: bool,
    /// Orb (`0.0`) → expanded pill (`1.0`) hover morph factor.
    pub hover_morph: f32,
}

/// Result of advancing [`KeyboardPresence`] by one frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PresenceFrame {
    pub keyboard: Option<KeyboardVisualTransform>,
    pub bubble: Option<BubbleVisualTransform>,
    /// True only while fully `Shown` (keys cannot be pressed during transitions).
    pub accepts_keyboard_input: bool,
    /// True only while `Hidden` (bubble cannot be double-tapped while reabsorbing).
    pub accepts_bubble_input: bool,
}

/// Why the keyboard is closing: it sets the pace and the bubble's landing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HideStyle {
    /// Hide key, toolbar or watch: quick, with an inhale and a bouncy drop.
    Asked,
    /// [`AUTO_HIDE_IDLE_S`] without use: slow and soft, like falling asleep.
    Idle,
}

#[derive(Clone, Copy, Debug)]
enum State {
    Shown,
    Hiding {
        /// Openness when the close started.
        from: f32,
        elapsed: f32,
        style: HideStyle,
        /// Doze dim carried into the close so the opacity does not jump.
        dim: f32,
        /// The bubble forming under the keyboard, once `v` < [`BUBBLE_EMERGE_V`].
        pop: Option<Spring>,
    },
    Hidden {
        pop: Spring,
        hover: Spring,
        hover_morph: Spring,
        hovered: bool,
        /// Closed for inactivity: the laser alone reopens it.
        idle_closed: bool,
        /// Seconds the laser has rested on the bubble.
        dwell: f32,
    },
    Showing {
        /// Openness when the opening started.
        from: f32,
        elapsed: f32,
        /// Doze dim still showing when the opening started; fades out.
        dim: f32,
        bubble_start_scale: f32,
        bubble_hovered: bool,
        bubble_morph: f32,
    },
}

/// Manages visibility and transition animations between the virtual keyboard
/// and its bubble below the screen.
#[derive(Clone, Copy, Debug)]
pub(crate) struct KeyboardPresence {
    state: State,
    reduce_motion: bool,
    /// Seconds since the keyboard was last used while `Shown`.
    idle: f32,
    /// Smoothed doze dim (`0` awake … `1` about to close).
    doze: f32,
}

impl Default for KeyboardPresence {
    fn default() -> Self {
        Self::new()
    }
}

impl KeyboardPresence {
    pub(crate) fn new() -> Self {
        Self {
            state: State::Shown,
            reduce_motion: false,
            idle: 0.0,
            doze: 0.0,
        }
    }

    pub(crate) fn set_reduce_motion(&mut self, reduce_motion: bool) {
        self.reduce_motion = reduce_motion;
    }

    pub(crate) fn is_showing_or_shown(&self) -> bool {
        matches!(self.state, State::Shown | State::Showing { .. })
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn is_shown(&self) -> bool {
        matches!(self.state, State::Shown)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn is_hidden(&self) -> bool {
        matches!(self.state, State::Hidden { .. })
    }

    /// The laser is on the keyboard, or a key was used: restart the idle wait.
    pub(crate) fn note_activity(&mut self) {
        self.idle = 0.0;
    }

    /// Snaps straight to `Shown` without playing a transition animation.
    pub(crate) fn show_immediate(&mut self) {
        self.state = State::Shown;
        self.wake();
    }

    /// Finishes any in-flight transition cleanly (used when the host desktop
    /// screen closes so nothing animates invisibly or stays mid-fade).
    pub(crate) fn snap_settled(&mut self) {
        match self.state {
            State::Shown | State::Showing { .. } => {
                self.state = State::Shown;
                self.wake();
            }
            State::Hiding { style, .. } => {
                self.state = Self::hidden_at_rest(style == HideStyle::Idle);
            }
            State::Hidden { idle_closed, .. } => {
                self.state = Self::hidden_at_rest(idle_closed);
            }
        }
    }

    /// Starts closing the keyboard into the bubble. Calling while mid-show
    /// continues from the current shape.
    pub(crate) fn hide(&mut self) {
        self.begin_hide(HideStyle::Asked);
    }

    /// Starts opening the keyboard from the bubble. Calling while mid-hide
    /// continues from the current shape.
    pub(crate) fn show(&mut self, now: f64) {
        match self.state {
            State::Hidden {
                pop,
                hover,
                hover_morph,
                hovered,
                ..
            } => {
                let (pop_s, hover_s, bubble_morph) = if self.reduce_motion {
                    let hover_s = if hovered { BUBBLE_HOVER_SCALE } else { 1.0 };
                    (1.0, hover_s, if hovered { 1.0 } else { 0.0 })
                } else {
                    (
                        pop.value(now).max(0.0),
                        hover.value(now),
                        hover_morph.value(now).clamp(0.0, 1.0),
                    )
                };
                self.state = State::Showing {
                    from: 0.0,
                    elapsed: 0.0,
                    dim: 0.0,
                    bubble_start_scale: (pop_s * hover_s).max(0.0),
                    bubble_hovered: hovered,
                    bubble_morph,
                };
            }
            State::Hiding { dim, pop, .. } => {
                let from = self.openness();
                let bubble_start_scale = pop.map_or(0.0, |p| {
                    if self.reduce_motion {
                        1.0
                    } else {
                        p.value(now).max(BUBBLE_POP_START_SCALE)
                    }
                });
                self.state = State::Showing {
                    from,
                    elapsed: 0.0,
                    dim,
                    bubble_start_scale,
                    bubble_hovered: false,
                    bubble_morph: 0.0,
                };
            }
            State::Shown | State::Showing { .. } => {}
        }
        self.wake();
    }

    /// Toggles between shown and hidden, returning `true` if now showing.
    pub(crate) fn toggle(&mut self, now: f64) -> bool {
        if self.is_showing_or_shown() {
            self.hide();
            false
        } else {
            self.show(now);
            true
        }
    }

    /// Updates whether any controller laser is currently hovering the bubble.
    pub(crate) fn set_bubble_hovered(&mut self, hovered: bool, now: f64) {
        if let State::Hidden {
            hover,
            hover_morph,
            hovered: current,
            dwell,
            ..
        } = &mut self.state
        {
            if !hovered {
                *dwell = 0.0;
            }
            if *current != hovered {
                *current = hovered;
                let target = if hovered { BUBBLE_HOVER_SCALE } else { 1.0 };
                let morph_target = if hovered { 1.0 } else { 0.0 };
                if self.reduce_motion {
                    hover.snap(target);
                    hover_morph.snap(morph_target);
                } else {
                    hover.set_target(target, now);
                    hover_morph.set_target(morph_target, now);
                }
            }
        }
    }

    /// Advances the presence state machine by `dt` seconds at display time `now`.
    pub(crate) fn step(&mut self, dt: f32, now: f64, opacity_supported: bool) -> PresenceFrame {
        let dt = if dt.is_finite() && dt > 0.0 { dt } else { 0.0 };
        match self.state {
            State::Shown => {
                self.idle += dt;
                if self.idle >= AUTO_HIDE_IDLE_S {
                    self.begin_hide(HideStyle::Idle);
                    return self.step(0.0, now, opacity_supported);
                }
                let doze_target =
                    smoothstep(AUTO_HIDE_IDLE_S - DOZE_S, AUTO_HIDE_IDLE_S, self.idle);
                let blend = 1.0 - (-DOZE_RATE * dt).exp();
                self.doze += (doze_target - self.doze) * blend;
                let mut keyboard = shape(1.0, self.reduce_motion, opacity_supported);
                keyboard.opacity *= 1.0 - DOZE_DIM * self.doze;
                PresenceFrame {
                    keyboard: Some(keyboard),
                    bubble: None,
                    accepts_keyboard_input: true,
                    accepts_bubble_input: false,
                }
            }
            State::Hiding {
                from,
                ref mut elapsed,
                style,
                dim,
                ref mut pop,
            } => {
                *elapsed += dt;
                let elapsed = *elapsed;
                let duration = hide_duration(style, from);
                let v = hide_openness(style, from, elapsed / duration, self.reduce_motion);
                if pop.is_none() && v < BUBBLE_EMERGE_V {
                    *pop = Some(Self::new_pop(style, now, self.reduce_motion));
                }
                let pop = *pop;
                if elapsed >= duration {
                    self.state = State::Hidden {
                        pop: pop.unwrap_or_else(|| Self::new_pop(style, now, self.reduce_motion)),
                        hover: Spring::at_rest(SpringParams::HOVER, 1.0),
                        hover_morph: Spring::at_rest(BUBBLE_MORPH_SPRING, 0.0),
                        hovered: false,
                        idle_closed: style == HideStyle::Idle,
                        dwell: 0.0,
                    };
                    return self.sample_hidden(now);
                }
                let mut keyboard = shape(v, self.reduce_motion, opacity_supported);
                keyboard.opacity *= 1.0 - DOZE_DIM * dim;
                let bubble = pop.map(|pop| BubbleVisualTransform {
                    scale: pop.value(now).max(BUBBLE_POP_START_SCALE),
                    opacity: 1.0,
                    float_offset: [0.0, 0.0],
                    hovered: false,
                    hover_morph: 0.0,
                });
                PresenceFrame {
                    keyboard: Some(keyboard),
                    bubble,
                    accepts_keyboard_input: false,
                    accepts_bubble_input: false,
                }
            }
            State::Hidden {
                hovered,
                idle_closed,
                ref mut dwell,
                ..
            } => {
                if hovered && idle_closed {
                    *dwell += dt;
                    if *dwell >= HOVER_REOPEN_S {
                        self.show(now);
                        return self.step(0.0, now, opacity_supported);
                    }
                }
                self.sample_hidden(now)
            }
            State::Showing {
                from,
                ref mut elapsed,
                dim,
                bubble_start_scale,
                bubble_hovered,
                bubble_morph,
            } => {
                *elapsed += dt;
                let elapsed = *elapsed;
                let duration = SHOW_DURATION_S;
                if elapsed >= duration {
                    self.state = State::Shown;
                    self.wake();
                    return PresenceFrame {
                        keyboard: Some(shape(1.0, self.reduce_motion, opacity_supported)),
                        bubble: None,
                        accepts_keyboard_input: true,
                        accepts_bubble_input: false,
                    };
                }
                let p = elapsed / duration;
                let v = show_openness(from, elapsed, self.reduce_motion);
                let mut keyboard = shape(v, self.reduce_motion, opacity_supported);
                keyboard.opacity *= 1.0 - DOZE_DIM * dim * (1.0 - ease_out_cubic(p));
                let bubble = (bubble_start_scale > 0.0 && elapsed < BUBBLE_BURST_S)
                    .then(|| {
                        let q = elapsed / BUBBLE_BURST_S;
                        let swell = if self.reduce_motion {
                            1.0
                        } else {
                            1.0 + BUBBLE_BURST_SWELL * ease_out_cubic(q)
                        };
                        BubbleVisualTransform {
                            scale: bubble_start_scale * swell,
                            opacity: 1.0 - smoothstep(0.25, 1.0, q),
                            float_offset: [0.0, 0.0],
                            hovered: bubble_hovered,
                            hover_morph: bubble_morph,
                        }
                    })
                    .filter(|b| b.opacity > 0.01);
                PresenceFrame {
                    keyboard: Some(keyboard),
                    bubble,
                    accepts_keyboard_input: false,
                    accepts_bubble_input: false,
                }
            }
        }
    }

    fn begin_hide(&mut self, style: HideStyle) {
        match self.state {
            State::Shown => {
                self.state = State::Hiding {
                    from: 1.0,
                    elapsed: 0.0,
                    style,
                    dim: self.doze,
                    pop: None,
                };
            }
            State::Showing { dim, .. } => {
                let from = self.openness();
                self.state = State::Hiding {
                    from,
                    elapsed: 0.0,
                    style,
                    dim,
                    pop: None,
                };
            }
            State::Hiding { .. } | State::Hidden { .. } => {}
        }
    }

    /// Current openness `v` of an in-flight transition (`1` when shown).
    fn openness(&self) -> f32 {
        match self.state {
            State::Shown => 1.0,
            State::Hidden { .. } => 0.0,
            State::Hiding {
                from,
                elapsed,
                style,
                ..
            } => hide_openness(
                style,
                from,
                elapsed / hide_duration(style, from),
                self.reduce_motion,
            )
            .clamp(0.0, 1.0),
            State::Showing { from, elapsed, .. } => {
                show_openness(from, elapsed, self.reduce_motion).clamp(0.0, 1.0)
            }
        }
    }

    fn wake(&mut self) {
        self.idle = 0.0;
        self.doze = 0.0;
    }

    fn new_pop(style: HideStyle, now: f64, reduce_motion: bool) -> Spring {
        let params = match style {
            HideStyle::Asked => BUBBLE_POP_SPRING,
            HideStyle::Idle => BUBBLE_SLEEP_SPRING,
        };
        let mut pop = Spring::at_rest(params, BUBBLE_POP_START_SCALE);
        if reduce_motion {
            pop.snap(1.0);
        } else {
            pop.set_target(1.0, now);
        }
        pop
    }

    fn hidden_at_rest(idle_closed: bool) -> State {
        State::Hidden {
            pop: Spring::at_rest(BUBBLE_POP_SPRING, 1.0),
            hover: Spring::at_rest(SpringParams::HOVER, 1.0),
            hover_morph: Spring::at_rest(BUBBLE_MORPH_SPRING, 0.0),
            hovered: false,
            idle_closed,
            dwell: 0.0,
        }
    }

    fn sample_hidden(&self, now: f64) -> PresenceFrame {
        let State::Hidden {
            pop,
            hover,
            hover_morph,
            hovered,
            ..
        } = self.state
        else {
            unreachable!();
        };
        let (pop_scale, hover_scale, hover_morph, float_offset, breath) = if self.reduce_motion {
            (
                1.0,
                if hovered { BUBBLE_HOVER_SCALE } else { 1.0 },
                if hovered { 1.0 } else { 0.0 },
                [0.0, 0.0],
                1.0,
            )
        } else {
            let pop_scale = pop.value(now).max(BUBBLE_POP_START_SCALE);
            let hover_scale = hover.value(now);
            let hover_morph = hover_morph.value(now).clamp(0.0, 1.0);
            let hover_progress = ((hover_scale - 1.0) / (BUBBLE_HOVER_SCALE - 1.0)).clamp(0.0, 1.0);
            let float = idle_float(BUBBLE_FLOAT_ID, now, 1.0 - hover_progress);
            (
                pop_scale,
                hover_scale,
                hover_morph,
                [float.offset.x, -float.offset.y],
                float.breath,
            )
        };
        PresenceFrame {
            keyboard: None,
            bubble: Some(BubbleVisualTransform {
                scale: (pop_scale * hover_scale * breath).max(0.01),
                opacity: 1.0,
                float_offset,
                hovered,
                hover_morph,
            }),
            accepts_keyboard_input: false,
            accepts_bubble_input: true,
        }
    }
}

/// The keyboard's shape at openness `v` (may pass `1` slightly: jelly).
fn shape(v: f32, reduce_motion: bool, opacity_supported: bool) -> KeyboardVisualTransform {
    let u = v.clamp(0.0, 1.0);
    if reduce_motion {
        // A plain cross-fade in place with a hint of scale.
        let s = 0.94 + 0.06 * u;
        return KeyboardVisualTransform {
            scale: [s, s],
            slide: 0.0,
            opacity: if opacity_supported {
                u
            } else {
                f32::from(u8::from(u > 0.5))
            },
        };
    }
    let over = (v - 1.0).max(0.0);
    let spread = smoothstep(0.0, SPREAD_X_UNTIL, u);
    let fill = smoothstep(FILL_Y_FROM, 1.0, u);
    let opacity = if opacity_supported {
        smoothstep(OPAQUE_UNTIL, OPAQUE_FROM, u)
    } else {
        // Without layer alpha it simply shrinks into the drop.
        f32::from(u8::from(u > 0.02))
    };
    KeyboardVisualTransform {
        scale: [
            MIN_SCALE_X + (1.0 - MIN_SCALE_X) * spread + over * JELLY_X,
            MIN_SCALE_Y + (1.0 - MIN_SCALE_Y) * fill + over * JELLY_Y,
        ],
        slide: 1.0 - smoothstep(0.0, 0.85, u),
        opacity,
    }
}

fn hide_duration(style: HideStyle, from: f32) -> f32 {
    let full = match style {
        HideStyle::Asked => HIDE_DURATION_S,
        HideStyle::Idle => AUTO_HIDE_DURATION_S,
    };
    full * (0.35 + 0.65 * from.clamp(0.0, 1.0))
}

/// Openness `p` (`0..=1`) of the way through a close that started at `from`.
fn hide_openness(style: HideStyle, from: f32, p: f32, reduce_motion: bool) -> f32 {
    let p = p.clamp(0.0, 1.0);
    let eased = if reduce_motion {
        p
    } else {
        match style {
            // A short inhale (v slightly above `from`), then it pours in
            // and settles into the drop without a hard stop.
            HideStyle::Asked => {
                smoothstep(0.0, 1.0, p)
                    - HIDE_INHALE * (core::f32::consts::PI * p).sin() * (1.0 - p)
            }
            HideStyle::Idle => ease_in_out_sine(p),
        }
    };
    from * (1.0 - eased)
}

/// Openness `elapsed` seconds into an opening that started at `from`.
fn show_openness(from: f32, elapsed: f32, reduce_motion: bool) -> f32 {
    let p = (elapsed / SHOW_DURATION_S).clamp(0.0, 1.0);
    if reduce_motion {
        return from + (1.0 - from) * smoothstep(0.0, 1.0, p);
    }
    let (offset, _) = SHOW_SPRING.solve(from - 1.0, 0.0, elapsed.max(0.0));
    // The spring is all but settled by the end; fade out its last sliver so
    // the hand-off to `Shown` is exact.
    1.0 + offset * (1.0 - smoothstep(0.7, 1.0, p))
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

fn ease_in_out_sine(t: f32) -> f32 {
    0.5 - 0.5 * (core::f32::consts::PI * t.clamp(0.0, 1.0)).cos()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: f32 = 1.0 / 90.0;

    /// Steps `p` for `seconds` at 90 Hz, returning every frame.
    fn run(p: &mut KeyboardPresence, now: &mut f64, seconds: f32) -> Vec<PresenceFrame> {
        let frames = (seconds / FRAME).round() as usize;
        (0..frames)
            .map(|_| {
                *now += f64::from(FRAME);
                p.step(FRAME, *now, true)
            })
            .collect()
    }

    fn area(k: KeyboardVisualTransform) -> f32 {
        k.scale[0] * k.scale[1]
    }

    #[test]
    fn hide_pours_into_the_bubble_and_show_bursts_back_out() {
        let mut p = KeyboardPresence::new();
        let mut now = 10.0;

        let shown = p.step(FRAME, now, true);
        assert!(shown.accepts_keyboard_input);
        assert_eq!(shown.keyboard.unwrap().scale, [1.0, 1.0]);
        assert_eq!(shown.keyboard.unwrap().opacity, 1.0);
        assert!(shown.bubble.is_none());

        p.hide();
        let hiding = run(&mut p, &mut now, HIDE_DURATION_S - 0.02);
        assert!(hiding.iter().all(|f| !f.accepts_keyboard_input));
        // A tiny inhale first, then it shrinks toward the bubble.
        let first = hiding[1].keyboard.unwrap();
        assert!(first.scale[0] >= 1.0, "inhale: {first:?}");
        let mid = hiding[hiding.len() / 2].keyboard.unwrap();
        assert!(
            mid.scale[1] < mid.scale[0],
            "height collapses first: {mid:?}"
        );
        assert!(mid.slide > 0.0 && mid.slide < 1.0);
        // The bubble is already forming before the keyboard is gone.
        let last = hiding.last().unwrap();
        assert!(last.keyboard.is_some() && last.bubble.is_some(), "{last:?}");
        assert!(area(last.keyboard.unwrap()) < 0.05);

        run(&mut p, &mut now, 0.05);
        assert!(p.is_hidden());

        // Bubble pops in with a spring overshoot above 1.0.
        let peak = run(&mut p, &mut now, 0.6)
            .iter()
            .map(|f| f.bubble.unwrap().scale)
            .fold(0.0_f32, f32::max);
        assert!(peak > 1.05, "bubble pop should bounce: {peak}");

        // Hover grows the bubble and morphs orb → pill.
        p.set_bubble_hovered(true, now);
        let hovered = run(&mut p, &mut now, 0.6).last().unwrap().bubble.unwrap();
        assert!(hovered.hovered);
        assert!(
            (hovered.scale - BUBBLE_HOVER_SCALE).abs() < 0.03,
            "{hovered:?}"
        );
        assert!((hovered.hover_morph - 1.0).abs() < 0.05, "{hovered:?}");
        assert!(
            p.is_hidden(),
            "after a requested close, hover alone never reopens"
        );

        // Tap: the bubble swells and bursts, the keyboard spreads out of it.
        p.show(now);
        let showing = run(&mut p, &mut now, SHOW_DURATION_S - 0.02);
        let early = showing[3];
        assert!(early.bubble.unwrap().scale > hovered.scale, "bubble swells");
        let k = early.keyboard.unwrap();
        assert!(k.scale[0] > k.scale[1], "width leads the height: {k:?}");
        assert!(showing.iter().skip(20).all(|f| f.bubble.is_none()));
        let peak_y = showing
            .iter()
            .map(|f| f.keyboard.unwrap().scale[1])
            .fold(0.0_f32, f32::max);
        assert!(peak_y > 1.0 && peak_y < 1.08, "jelly overshoot: {peak_y}");

        let back = run(&mut p, &mut now, 0.05).last().copied().unwrap();
        assert!(p.is_shown());
        assert!(back.accepts_keyboard_input);
        assert_eq!(back.keyboard.unwrap().scale, [1.0, 1.0]);
        assert_eq!(back.keyboard.unwrap().slide, 0.0);
    }

    #[test]
    fn every_frame_of_a_transition_moves_a_little() {
        // Smoothness: no frame-to-frame jump big enough to read as a stutter.
        let mut p = KeyboardPresence::new();
        let mut now = 1.0;
        p.hide();
        let mut frames = run(&mut p, &mut now, 0.4);
        p.show(now);
        frames.extend(run(&mut p, &mut now, 0.5));
        let keyboards: Vec<_> = frames.iter().filter_map(|f| f.keyboard).collect();
        for pair in keyboards.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            assert!((a.scale[0] - b.scale[0]).abs() < 0.25, "{a:?} → {b:?}");
            assert!((a.scale[1] - b.scale[1]).abs() < 0.25, "{a:?} → {b:?}");
            assert!((a.slide - b.slide).abs() < 0.2, "{a:?} → {b:?}");
            assert!((a.opacity - b.opacity).abs() < 0.3, "{a:?} → {b:?}");
        }
    }

    #[test]
    fn mid_animation_inversion_keeps_the_shape_continuous() {
        let mut p = KeyboardPresence::new();
        let mut now = 5.0;
        p.hide();
        let hiding = run(&mut p, &mut now, 0.15)
            .last()
            .unwrap()
            .keyboard
            .unwrap();
        p.show(now);
        let inverted = p.step(0.0, now, true).keyboard.unwrap();
        for (a, b) in [
            (hiding.scale[0], inverted.scale[0]),
            (hiding.scale[1], inverted.scale[1]),
            (hiding.slide, inverted.slide),
            (hiding.opacity, inverted.opacity),
        ] {
            assert!(
                (a - b).abs() < 1e-4,
                "hide→show jumped: {hiding:?} vs {inverted:?}"
            );
        }

        let showing = run(&mut p, &mut now, 0.1).last().unwrap().keyboard.unwrap();
        p.hide();
        let back = p.step(0.0, now, true).keyboard.unwrap();
        for (a, b) in [
            (showing.scale[0], back.scale[0]),
            (showing.scale[1], back.scale[1]),
            (showing.slide, back.slide),
        ] {
            assert!(
                (a - b).abs() < 0.02,
                "show→hide jumped: {showing:?} vs {back:?}"
            );
        }
    }

    #[test]
    fn idle_keyboard_dozes_then_closes_by_itself_and_the_laser_reopens_it() {
        let mut p = KeyboardPresence::new();
        let mut now = 100.0;

        // Awake until the doze window, dimming inside it, still usable.
        let awake = run(&mut p, &mut now, AUTO_HIDE_IDLE_S - DOZE_S - 0.1);
        assert!(awake.iter().all(|f| f.keyboard.unwrap().opacity > 0.99));
        let dozing = run(&mut p, &mut now, DOZE_S - 0.3).last().copied().unwrap();
        assert!(dozing.accepts_keyboard_input);
        let dim = dozing.keyboard.unwrap().opacity;
        assert!(dim < 0.8, "dozing dims the keyboard: {dim}");

        // Using it wakes it back up smoothly.
        p.note_activity();
        let woken = run(&mut p, &mut now, 0.4).last().copied().unwrap();
        assert!(woken.keyboard.unwrap().opacity > 0.97);

        // Left alone for the full wait: a slow close, starting from the dim.
        let frames = run(&mut p, &mut now, AUTO_HIDE_IDLE_S - 0.4 + 0.3);
        assert!(!p.is_shown());
        let first_closing = frames
            .iter()
            .position(|f| !f.accepts_keyboard_input)
            .expect("closed by itself");
        let before = frames[first_closing - 1].keyboard.unwrap().opacity;
        let after = frames[first_closing].keyboard.unwrap().opacity;
        assert!(before < 0.7, "fully dozing right before: {before}");
        assert!((after - before).abs() < 0.05, "no jump: {before} → {after}");
        run(&mut p, &mut now, AUTO_HIDE_DURATION_S);
        assert!(p.is_hidden());
        run(&mut p, &mut now, 1.0);

        // Passing the laser over the bubble reopens it after a short dwell.
        p.set_bubble_hovered(true, now);
        run(&mut p, &mut now, HOVER_REOPEN_S * 0.5);
        assert!(p.is_hidden(), "a sweep across does not reopen it");
        p.set_bubble_hovered(false, now);
        run(&mut p, &mut now, HOVER_REOPEN_S * 0.7);
        p.set_bubble_hovered(true, now);
        run(&mut p, &mut now, HOVER_REOPEN_S * 0.7);
        assert!(p.is_hidden(), "dwell restarts when the laser leaves");
        run(&mut p, &mut now, HOVER_REOPEN_S * 0.5);
        assert!(p.is_showing_or_shown());
        run(&mut p, &mut now, SHOW_DURATION_S + 0.05);
        assert!(p.is_shown());

        // And the idle clock starts over.
        run(&mut p, &mut now, AUTO_HIDE_IDLE_S - 1.0);
        assert!(p.is_shown());
    }

    #[test]
    fn activity_keeps_the_keyboard_open_indefinitely() {
        let mut p = KeyboardPresence::new();
        let mut now = 0.0;
        for _ in 0..10 {
            run(&mut p, &mut now, AUTO_HIDE_IDLE_S * 0.6);
            p.note_activity();
        }
        assert!(p.is_shown());
    }

    #[test]
    fn reduce_motion_cross_fades_without_bounce_or_float() {
        let mut p = KeyboardPresence::new();
        p.set_reduce_motion(true);
        let mut now = 20.0;
        p.hide();
        let fading = run(&mut p, &mut now, HIDE_DURATION_S * 0.5)
            .last()
            .unwrap()
            .keyboard
            .unwrap();
        assert!(fading.opacity < 1.0 && fading.opacity > 0.0);
        assert_eq!(fading.slide, 0.0);
        run(&mut p, &mut now, HIDE_DURATION_S);
        let hidden = p.step(FRAME, now, true).bubble.unwrap();
        assert_eq!(hidden.scale, 1.0, "no pop-in bounce under reduce_motion");
        assert_eq!(hidden.float_offset, [0.0, 0.0], "no idle float");

        p.set_bubble_hovered(true, now);
        let hovered = p.step(FRAME, now + 0.01, true).bubble.unwrap();
        assert_eq!(hovered.scale, BUBBLE_HOVER_SCALE);
        assert_eq!(hovered.hover_morph, 1.0);

        p.show(now);
        let peak = run(&mut p, &mut now, SHOW_DURATION_S + 0.05)
            .iter()
            .filter_map(|f| f.keyboard)
            .map(|k| k.scale[1])
            .fold(0.0_f32, f32::max);
        assert!(peak <= 1.0, "no jelly overshoot: {peak}");
    }

    #[test]
    fn without_layer_opacity_the_keyboard_shrinks_into_the_drop() {
        let mut p = KeyboardPresence::new();
        p.hide();
        let mut now = 1.0;
        let mut frames = Vec::new();
        for _ in 0..30 {
            now += f64::from(FRAME);
            frames.push(p.step(FRAME, now, false));
        }
        let small = frames
            .iter()
            .filter_map(|f| f.keyboard)
            .filter(|k| k.opacity > 0.0)
            .map(area)
            .fold(1.0_f32, f32::min);
        assert!(small < 0.01, "it ends about the bubble's size: {small}");
    }

    #[test]
    fn showing_while_bubble_is_emerging_bursts_from_its_current_scale() {
        let mut p = KeyboardPresence::new();
        p.hide();
        let mut now = 1.0;
        let mut emerging_scale = None;
        for _ in 0..40 {
            now += f64::from(FRAME);
            let frame = p.step(FRAME, now, true);
            if frame.keyboard.is_some() {
                if let Some(bubble) = frame.bubble {
                    emerging_scale = Some(bubble.scale);
                    break;
                }
            }
        }
        let scale = emerging_scale.expect("bubble emerged while still hiding");
        p.show(now);
        let first = p.step(FRAME, now + f64::from(FRAME), true);
        let bursting = first
            .bubble
            .expect("emerging bubble should burst smoothly instead of vanishing");
        assert!(bursting.scale >= scale * 0.9, "{bursting:?} vs {scale}");
    }
}

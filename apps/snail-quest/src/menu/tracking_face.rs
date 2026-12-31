//! Pictures of the «Tracking» side drop (plan `TRACKING_BUBBLE_PLAN.md` §7),
//! painted into the side layer's atlas by [`super::side_face`].
//!
//! Two pages: Home (body source, then the estimator's or SlimeVR's controls)
//! and Proportions. [`layout`] places every control once, for the painter and
//! the laser hit test alike.

use snail_protocol::{
    tracker_place, BodyPart, BodyProportions, SlimeLink, SlimeReset, TrackerEntry, TrackerHealth,
    MAX_TRACKING_ENTRIES,
};
use snail_ui::{
    draw_icon, Appearance, Canvas, Color, Fonts, Icon, Language, Point, Rect, TextId, TextStyle,
    Weight,
};

use super::side_face::{BUBBLE_CONTENT, TRACKING_PANEL_PX};

/// Picture size: the panel, then the folded drop's cell below it.
pub(crate) const CANVAS_SIZE: (u32, u32) = (
    TRACKING_PANEL_PX.0 as u32,
    TRACKING_PANEL_PX.1 as u32 + 4 + 124,
);
const BUBBLE_CELL: Rect = Rect::new(0.0, TRACKING_PANEL_PX.1 + 4.0, 120.0, 120.0);
const W: f32 = TRACKING_PANEL_PX.0;
const H: f32 = TRACKING_PANEL_PX.1;
const PLATE_INSET: f32 = 6.0;
const PAD: f32 = 24.0;
const CHIPS_X: f32 = 170.0;
const TOGGLE_W: f32 = 64.0;
/// Proportion step, millimetres.
pub(crate) const PART_STEP_MM: i16 = 5;

/// Which page the panel shows.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub(crate) enum TrackingPage {
    #[default]
    Home,
    Proportions,
}

/// A control of the panel.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum TrackingControl {
    /// Folds the panel back into its drop.
    Fold,
    /// Proportions → Home.
    Back,
    /// Body source chip: 0 off, 1 estimated, 2 SlimeVR.
    Source(u8),
    AutoReal,
    /// Estimator tracker set chip: 0 three, 1 six, 2 eight.
    TrackerSet(u8),
    Calibrate,
    Floor,
    Feet,
    /// Steppers (`true` = up).
    Height(bool),
    Smoothing(bool),
    StepLength(bool),
    /// Sitting chip: 0 auto, 1 always, 2 never.
    Sit(u8),
    OpenProportions,
    /// SlimeVR reset: 0 yaw, 1 full, 2 mounting.
    Reset(u8),
    /// Reset delay chip: 0, 3 or 5 s.
    Delay(u8),
    Pause,
    /// Proportion group chip.
    Group(u8),
    /// Step a proportion row of the current group.
    Part {
        row: u8,
        up: bool,
    },
    ResetProportions,
}

/// Reset delays the chips offer, seconds.
pub(crate) const RESET_DELAYS: [u8; 3] = [0, 3, 5];

/// What the estimator reports, for the status line.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub(crate) struct BodyView {
    pub calibrated: bool,
    pub height_mm: u16,
    /// [`snail_protocol::BodyPosture`] as `u8`.
    pub posture: u8,
    pub publishing: u8,
}

/// Everything one picture of the panel shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TrackingContent {
    pub language: Language,
    pub page: TrackingPage,
    pub group: u8,
    pub source: u8,
    pub auto_real: bool,
    pub link: SlimeLink,
    /// Estimator tracker set: 1 three, 2 six, 3 eight.
    pub set: u8,
    pub body: Option<BodyView>,
    /// Calibration countdown seconds, or progress while calibrating.
    pub countdown: Option<u8>,
    pub calibrating: Option<u8>,
    /// 0 = from calibration.
    pub height_cm: u16,
    pub smoothing: u16,
    pub step_length: u16,
    pub sit: u8,
    pub trackers: [TrackerEntry; MAX_TRACKING_ENTRIES],
    pub tracker_count: u8,
    pub paused: bool,
    pub resetting: Option<(SlimeReset, u8)>,
    /// Index into [`RESET_DELAYS`].
    pub delay: u8,
    /// Proportions of the active source (estimator or SlimeVR).
    pub proportions: Option<BodyProportions>,
    pub hover: Option<TrackingControl>,
    pub notice: Option<(TextId, bool)>,
    pub busy: bool,
}

impl TrackingContent {
    #[cfg(test)]
    pub(crate) fn sample() -> Self {
        let mut trackers = [TrackerEntry::default(); MAX_TRACKING_ENTRIES];
        trackers[0] = TrackerEntry {
            role: tracker_place::WAIST,
            health: TrackerHealth::Ok,
            battery_percent: Some(80),
            tps: 100,
        };
        trackers[1] = TrackerEntry {
            role: tracker_place::LEFT_FOOT,
            health: TrackerHealth::Occluded,
            battery_percent: Some(15),
            tps: 0,
        };
        Self {
            language: Language::Spanish,
            page: TrackingPage::Home,
            group: 0,
            source: 2,
            auto_real: true,
            link: SlimeLink::Connected,
            set: 2,
            body: None,
            countdown: None,
            calibrating: None,
            height_cm: 0,
            smoothing: 50,
            step_length: 100,
            sit: 0,
            trackers,
            tracker_count: 2,
            paused: false,
            resetting: None,
            delay: 0,
            proportions: None,
            hover: None,
            notice: None,
            busy: false,
        }
    }

    /// Whether the active source is SlimeVR (its proportion parts).
    fn slime_parts(&self) -> bool {
        self.source == 2
    }
}

/// Proportion groups: chip label and parts, per source.
pub(crate) fn groups(slimevr: bool) -> &'static [(TextId, &'static [BodyPart])] {
    use BodyPart as P;
    const ESTIMATED: &[(TextId, &[BodyPart])] = &[
        (
            TextId::TrackingGroupTorso,
            &[P::Neck, P::Spine, P::ChestAlongSpine],
        ),
        (
            TextId::TrackingGroupLegs,
            &[
                P::HipsWidth,
                P::UpperLeg,
                P::LowerLeg,
                P::AnkleHeight,
                P::FootLength,
            ],
        ),
        (
            TextId::TrackingGroupArms,
            &[P::ShouldersWidth, P::ShoulderDrop, P::UpperArm, P::LowerArm],
        ),
    ];
    const SLIMEVR: &[(TextId, &[BodyPart])] = &[
        (
            TextId::TrackingGroupTorso,
            &[P::Head, P::Neck, P::UpperChest, P::Chest, P::Waist, P::Hip],
        ),
        (
            TextId::TrackingGroupLegs,
            &[P::HipsWidth, P::UpperLeg, P::LowerLeg, P::FootLength],
        ),
        (
            TextId::TrackingGroupArms,
            &[
                P::ShouldersWidth,
                P::ShouldersDistance,
                P::UpperArm,
                P::LowerArm,
            ],
        ),
        (
            TextId::TrackingGroupAdvanced,
            &[
                P::ChestOffset,
                P::HipOffset,
                P::SkeletonOffset,
                P::FootShift,
                P::ElbowOffset,
                P::HandY,
                P::HandZ,
            ],
        ),
    ];
    if slimevr {
        SLIMEVR
    } else {
        ESTIMATED
    }
}

/// Parts of `group` for `slimevr`.
pub(crate) fn group_parts(slimevr: bool, group: u8) -> &'static [BodyPart] {
    let groups = groups(slimevr);
    groups[usize::from(group).min(groups.len() - 1)].1
}

/// The estimator's spine is never set by hand.
pub(crate) fn part_editable(part: BodyPart, slimevr: bool) -> bool {
    slimevr || part != BodyPart::Spine
}

pub(crate) fn part_text(part: BodyPart) -> TextId {
    use BodyPart as P;
    match part {
        P::Head => TextId::PartHead,
        P::Neck => TextId::PartNeck,
        P::UpperChest => TextId::PartUpperChest,
        P::Chest => TextId::PartChest,
        P::Waist => TextId::PartWaist,
        P::Hip => TextId::PartHip,
        P::HipsWidth => TextId::PartHipsWidth,
        P::UpperLeg => TextId::PartUpperLeg,
        P::LowerLeg => TextId::PartLowerLeg,
        P::FootLength => TextId::PartFootLength,
        P::FootShift => TextId::PartFootShift,
        P::SkeletonOffset => TextId::PartSkeletonOffset,
        P::ShouldersDistance => TextId::PartShouldersDistance,
        P::ShouldersWidth => TextId::PartShouldersWidth,
        P::UpperArm => TextId::PartUpperArm,
        P::LowerArm => TextId::PartLowerArm,
        P::HandY => TextId::PartHandY,
        P::HandZ => TextId::PartHandZ,
        P::ElbowOffset => TextId::PartElbowOffset,
        P::ChestOffset => TextId::PartChestOffset,
        P::HipOffset => TextId::PartHipOffset,
        P::Spine => TextId::PartSpine,
        P::ChestAlongSpine => TextId::PartChestAlongSpine,
        P::AnkleHeight => TextId::PartAnkleHeight,
        P::ShoulderDrop => TextId::PartShoulderDrop,
    }
}

pub(crate) fn place_text(place: u8) -> TextId {
    use tracker_place as t;
    match place {
        t::HEAD => TextId::PlaceHead,
        t::NECK => TextId::PlaceNeck,
        t::UPPER_CHEST => TextId::PlaceUpperChest,
        t::CHEST => TextId::PlaceChest,
        t::WAIST => TextId::PlaceWaist,
        t::HIP => TextId::PlaceHip,
        t::LEFT_UPPER_LEG => TextId::PlaceLeftUpperLeg,
        t::RIGHT_UPPER_LEG => TextId::PlaceRightUpperLeg,
        t::LEFT_LOWER_LEG => TextId::PlaceLeftLowerLeg,
        t::RIGHT_LOWER_LEG => TextId::PlaceRightLowerLeg,
        t::LEFT_FOOT => TextId::PlaceLeftFoot,
        t::RIGHT_FOOT => TextId::PlaceRightFoot,
        t::LEFT_UPPER_ARM => TextId::PlaceLeftUpperArm,
        t::RIGHT_UPPER_ARM => TextId::PlaceRightUpperArm,
        t::LEFT_LOWER_ARM => TextId::PlaceLeftLowerArm,
        t::RIGHT_LOWER_ARM => TextId::PlaceRightLowerArm,
        t::LEFT_HAND => TextId::PlaceLeftHand,
        t::RIGHT_HAND => TextId::PlaceRightHand,
        t::LEFT_SHOULDER => TextId::PlaceLeftShoulder,
        t::RIGHT_SHOULDER => TextId::PlaceRightShoulder,
        _ => TextId::PlaceNone,
    }
}

// --------------------------------------------------------------- layout

const FOLD: Rect = Rect::new(W - 64.0, 10.0, 48.0, 44.0);
const BACK: Rect = Rect::new(12.0, 10.0, 48.0, 44.0);
const SOURCE_ROW: Rect = Rect::new(PAD, 72.0, W - 2.0 * PAD, 40.0);
const AUTO_ROW: Rect = Rect::new(PAD, 120.0, W - 2.0 * PAD, 36.0);
const DIVIDER_Y: f32 = 168.0;
// Estimated.
const SET_ROW: Rect = Rect::new(PAD, 180.0, W - 2.0 * PAD, 36.0);
const BODY_STATUS_Y: f32 = 240.0;
const CALIBRATE: Rect = Rect::new(PAD, 252.0, W - 2.0 * PAD, 46.0);
const FLOOR: Rect = Rect::new(PAD, 306.0, (W - 2.0 * PAD - 10.0) * 0.5, 40.0);
const FEET: Rect = Rect::new(
    PAD + (W - 2.0 * PAD + 10.0) * 0.5,
    306.0,
    (W - 2.0 * PAD - 10.0) * 0.5,
    40.0,
);
const HEIGHT_ROW: Rect = Rect::new(PAD, 356.0, W - 2.0 * PAD, 36.0);
const SMOOTH_ROW: Rect = Rect::new(PAD, 400.0, W - 2.0 * PAD, 36.0);
const STEP_ROW: Rect = Rect::new(PAD, 444.0, W - 2.0 * PAD, 36.0);
const SIT_ROW: Rect = Rect::new(PAD, 488.0, W - 2.0 * PAD, 36.0);
const EST_PROPORTIONS: Rect = Rect::new(PAD, 544.0, W - 2.0 * PAD, 44.0);
// SlimeVR.
const LINK_Y: f32 = 200.0;
const LIST_TOP: f32 = 214.0;
const LIST_ROW_H: f32 = 26.0;
const LIST_ROWS: usize = 8;
const RESETS_ROW: Rect = Rect::new(PAD, 432.0, W - 2.0 * PAD, 46.0);
const DELAY_ROW: Rect = Rect::new(PAD, 488.0, W - 2.0 * PAD, 36.0);
const PAUSE_ROW: Rect = Rect::new(PAD, 532.0, W - 2.0 * PAD, 36.0);
const SLIME_PROPORTIONS: Rect = Rect::new(PAD, 580.0, W - 2.0 * PAD, 44.0);
// Proportions page.
const PROP_INFO_Y: f32 = 92.0;
const GROUP_ROW: Rect = Rect::new(PAD, 104.0, W - 2.0 * PAD, 36.0);
const PART_TOP: f32 = 152.0;
const PART_ROW_H: f32 = 46.0;
const PART_HINT_Y: f32 = 630.0;
const RESET_PROPORTIONS: Rect = Rect::new(PAD, 646.0, W - 2.0 * PAD, 44.0);
const NOTICE_Y: f32 = 712.0;

fn toggle_rect(row: Rect) -> Rect {
    Rect::new(
        row.x + row.w - TOGGLE_W,
        row.y + (row.h - 32.0) * 0.5,
        TOGGLE_W,
        32.0,
    )
}

fn chips(row: Rect, count: usize, from_x: f32) -> impl Iterator<Item = Rect> {
    let gap = 6.0;
    let width = (row.x + row.w - from_x - gap * (count as f32 - 1.0)) / count as f32;
    (0..count).map(move |i| Rect::new(from_x + i as f32 * (width + gap), row.y, width, row.h))
}

/// `(minus, plus)` buttons of a stepper row.
fn stepper(row: Rect) -> (Rect, Rect) {
    let right = row.x + row.w;
    (
        Rect::new(right - 190.0, row.y, 44.0, row.h),
        Rect::new(right - 44.0, row.y, 44.0, row.h),
    )
}

fn part_row(row: usize) -> Rect {
    Rect::new(PAD, PART_TOP + row as f32 * PART_ROW_H, W - 2.0 * PAD, 38.0)
}

fn list_cell(index: usize) -> Rect {
    let column = index / LIST_ROWS;
    let row = index % LIST_ROWS;
    let w = (W - 2.0 * PAD - 12.0) * 0.5;
    Rect::new(
        PAD + column as f32 * (w + 12.0),
        LIST_TOP + row as f32 * LIST_ROW_H,
        w,
        LIST_ROW_H,
    )
}

/// Every control of `content`'s page with its rectangle.
pub(crate) fn layout(content: &TrackingContent) -> Vec<(Rect, TrackingControl)> {
    use TrackingControl as C;
    let mut out = vec![(FOLD, C::Fold)];
    match content.page {
        TrackingPage::Home => {
            for (i, chip) in chips(SOURCE_ROW, 4, 136.0).enumerate() {
                out.push((chip, C::Source(i as u8)));
            }
            out.push((AUTO_ROW, C::AutoReal));
            match content.source {
                1 => {
                    for (i, chip) in chips(SET_ROW, 3, CHIPS_X).enumerate() {
                        out.push((chip, C::TrackerSet(i as u8)));
                    }
                    out.push((CALIBRATE, C::Calibrate));
                    out.push((FLOOR, C::Floor));
                    out.push((FEET, C::Feet));
                    for (row, make) in [
                        (HEIGHT_ROW, C::Height as fn(bool) -> C),
                        (SMOOTH_ROW, C::Smoothing as fn(bool) -> C),
                        (STEP_ROW, C::StepLength as fn(bool) -> C),
                    ] {
                        let (minus, plus) = stepper(row);
                        out.push((minus, make(false)));
                        out.push((plus, make(true)));
                    }
                    for (i, chip) in chips(SIT_ROW, 3, CHIPS_X).enumerate() {
                        out.push((chip, C::Sit(i as u8)));
                    }
                    out.push((EST_PROPORTIONS, C::OpenProportions));
                }
                2 => {
                    for (i, chip) in chips(RESETS_ROW, 3, RESETS_ROW.x).enumerate() {
                        out.push((chip, C::Reset(i as u8)));
                    }
                    for (i, chip) in chips(DELAY_ROW, 3, CHIPS_X).enumerate() {
                        out.push((chip, C::Delay(i as u8)));
                    }
                    out.push((PAUSE_ROW, C::Pause));
                    out.push((SLIME_PROPORTIONS, C::OpenProportions));
                }
                _ => {}
            }
        }
        TrackingPage::Proportions => {
            out.push((BACK, C::Back));
            let slime = content.slime_parts();
            let count = groups(slime).len();
            for (i, chip) in chips(GROUP_ROW, count, GROUP_ROW.x).enumerate() {
                out.push((chip, C::Group(i as u8)));
            }
            for (row, part) in group_parts(slime, content.group).iter().enumerate() {
                if !part_editable(*part, slime) {
                    continue;
                }
                let (minus, plus) = stepper(part_row(row));
                out.push((
                    minus,
                    C::Part {
                        row: row as u8,
                        up: false,
                    },
                ));
                out.push((
                    plus,
                    C::Part {
                        row: row as u8,
                        up: true,
                    },
                ));
            }
            out.push((RESET_PROPORTIONS, C::ResetProportions));
        }
    }
    out
}

/// Where `control` is on `content`'s page.
#[cfg(test)]
pub(crate) fn control_rect(content: &TrackingContent, control: TrackingControl) -> Option<Rect> {
    layout(content)
        .into_iter()
        .find(|(_, c)| *c == control)
        .map(|(r, _)| r)
}

/// The control at `point` (panel pixels), if any.
pub(crate) fn hit(content: &TrackingContent, point: Point) -> Option<TrackingControl> {
    layout(content)
        .into_iter()
        .find(|(r, _)| {
            point.x >= r.x && point.x <= r.x + r.w && point.y >= r.y && point.y <= r.y + r.h
        })
        .map(|(_, control)| control)
}

// ---------------------------------------------------------------- paint

struct Painter<'a> {
    canvas: Canvas,
    fonts: &'a mut Fonts,
    appearance: Appearance,
    language: Language,
}

impl Painter<'_> {
    fn text(&self, id: TextId) -> &'static str {
        id.text(self.language)
    }

    fn label(
        &mut self,
        text: &str,
        x: f32,
        baseline: f32,
        size: f32,
        weight: Weight,
        color: Color,
    ) {
        let style = TextStyle::new(size, weight, color);
        self.fonts.draw(&mut self.canvas, style, x, baseline, text);
    }

    fn label_right(&mut self, text: &str, right: f32, baseline: f32, size: f32, color: Color) {
        let style = TextStyle::new(size, Weight::Medium, color);
        let width = self.fonts.measure(style, text);
        self.fonts
            .draw(&mut self.canvas, style, right - width, baseline, text);
    }

    fn centered(&mut self, text: &str, rect: Rect, size: f32, weight: Weight, color: Color) {
        let style = TextStyle::new(size, weight, color);
        let width = self.fonts.measure(style, text);
        let cap = self.fonts.line_metrics(style).cap_height;
        let baseline = (rect.y + (rect.h + cap) * 0.5).round();
        self.fonts.draw(
            &mut self.canvas,
            style,
            (rect.x + (rect.w - width) * 0.5).round(),
            baseline,
            text,
        );
    }

    fn baseline(row: Rect) -> f32 {
        (row.y + row.h * 0.5 + 6.0).round()
    }

    fn row_label(&mut self, id: TextId, row: Rect) {
        let theme = self.appearance.theme();
        let text = self.text(id);
        self.label(
            text,
            row.x,
            Self::baseline(row),
            18.0,
            Weight::Medium,
            theme.text,
        );
    }

    fn toggle(&mut self, row: Rect, on: bool, hovered: bool, enabled: bool) {
        let theme = self.appearance.theme();
        let rect = toggle_rect(row);
        let track = if on && enabled {
            theme.liquid[1]
        } else if on {
            theme.liquid[1].with_alpha(128)
        } else if hovered && enabled {
            theme.surface_hover
        } else {
            theme.surface
        };
        let rim = if enabled {
            theme.liquid_rim
        } else {
            theme.liquid_rim.with_alpha(128)
        };
        self.canvas.fill_rounded_rect(rect, rect.h * 0.5, track);
        self.canvas
            .stroke_rounded_rect(rect, rect.h * 0.5, 2.0, rim);
        let knob_x = if on {
            rect.x + rect.w - rect.h * 0.5
        } else {
            rect.x + rect.h * 0.5
        };
        let knob = match (on, enabled) {
            (true, true) => theme.liquid_ink,
            (true, false) => theme.liquid_ink.with_alpha(128),
            (false, true) => theme.text_dim,
            (false, false) => theme.text_dim.with_alpha(128),
        };
        self.canvas.fill_circle(
            Point::new(knob_x, rect.y + rect.h * 0.5),
            rect.h * 0.5 - 5.0,
            knob,
        );
    }

    /// A chip or button: `chosen` fills it with the liquid.
    fn chip(&mut self, rect: Rect, text: &str, chosen: bool, hovered: bool, enabled: bool) {
        let theme = self.appearance.theme();
        let fill = if chosen {
            theme.liquid[1]
        } else if hovered && enabled {
            theme.surface_hover
        } else {
            theme.surface
        };
        self.canvas.fill_rounded_rect(rect, 12.0, fill);
        if chosen {
            self.canvas
                .stroke_rounded_rect(rect, 12.0, 2.0, theme.liquid_rim);
        }
        let ink = if chosen {
            theme.liquid_ink
        } else if enabled {
            theme.text
        } else {
            theme.text_dim.with_alpha(128)
        };
        self.centered(text, rect, 17.0, Weight::Bold, ink);
    }

    /// A wide action button.
    fn button(&mut self, rect: Rect, text: &str, primary: bool, hovered: bool, enabled: bool) {
        let theme = self.appearance.theme();
        let (fill, ink) = match (primary && enabled, hovered && enabled) {
            (true, true) => (theme.accent_hover, theme.on_accent),
            (true, false) => (theme.accent, theme.on_accent),
            (false, true) => (theme.surface_hover, theme.text),
            (false, false) => (
                theme.surface,
                if enabled { theme.text } else { theme.text_dim },
            ),
        };
        self.canvas.fill_rounded_rect(rect, rect.h * 0.5, fill);
        self.centered(text, rect, 19.0, Weight::Bold, ink);
    }

    fn step_button(&mut self, rect: Rect, up: bool, hovered: bool, enabled: bool) {
        let theme = self.appearance.theme();
        let fill = if hovered && enabled {
            theme.surface_hover
        } else {
            theme.surface
        };
        self.canvas.fill_rounded_rect(rect, 12.0, fill);
        let ink = if enabled {
            theme.text
        } else {
            theme.text_dim.with_alpha(128)
        };
        let center = Point::new(rect.x + rect.w * 0.5, rect.y + rect.h * 0.5);
        draw_icon(
            &mut self.canvas,
            if up { Icon::Plus } else { Icon::Minus },
            center,
            18.0,
            ink,
        );
    }

    /// The value between a stepper's buttons.
    fn step_value(&mut self, row: Rect, text: &str, dim: bool) {
        let theme = self.appearance.theme();
        let (minus, plus) = stepper(row);
        let middle = Rect::new(minus.x + minus.w, row.y, plus.x - minus.x - minus.w, row.h);
        let ink = if dim { theme.text_dim } else { theme.text };
        self.centered(text, middle, 18.0, Weight::Bold, ink);
    }
}

fn cm(mm: i16) -> String {
    let value = f32::from(mm) / 10.0;
    format!("{value:.1} cm")
}

fn health_color(theme: &snail_ui::Theme, health: TrackerHealth) -> Color {
    match health {
        TrackerHealth::Ok => theme.accent,
        TrackerHealth::Busy | TrackerHealth::Occluded | TrackerHealth::Held => theme.warning,
        TrackerHealth::Error | TrackerHealth::TimedOut => theme.danger,
        TrackerHealth::Disconnected => theme.text_dim,
    }
}

/// Paints the panel and the folded drop.
pub(crate) fn paint(
    fonts: &mut Fonts,
    appearance: Appearance,
    content: &TrackingContent,
) -> Canvas {
    let mut p = Painter {
        canvas: Canvas::new(CANVAS_SIZE.0, CANVAS_SIZE.1),
        fonts,
        appearance,
        language: content.language,
    };
    let theme = appearance.theme();
    let hover = content.hover;
    let is = |control: TrackingControl| hover == Some(control);
    let right = W - PAD;

    let plate = Rect::new(
        PLATE_INSET,
        PLATE_INSET,
        W - 2.0 * PLATE_INSET,
        H - 2.0 * PLATE_INSET,
    );
    p.canvas
        .fill_rounded_rect(plate, 30.0, appearance.lens_plate());

    // Header.
    let title_x = match content.page {
        TrackingPage::Home => {
            draw_icon(
                &mut p.canvas,
                Icon::Body,
                Point::new(44.0, 34.0),
                28.0,
                theme.accent_ink,
            );
            70.0
        }
        TrackingPage::Proportions => {
            if is(TrackingControl::Back) {
                p.canvas.fill_circle(
                    Point::new(BACK.x + BACK.w * 0.5, BACK.y + BACK.h * 0.5),
                    20.0,
                    theme.surface_hover,
                );
            }
            draw_icon(
                &mut p.canvas,
                Icon::ArrowLeft,
                Point::new(BACK.x + BACK.w * 0.5, BACK.y + BACK.h * 0.5),
                20.0,
                theme.text,
            );
            70.0
        }
    };
    let title = match content.page {
        TrackingPage::Home => p.text(TextId::Tracking).to_owned(),
        TrackingPage::Proportions => {
            let source = if content.slime_parts() {
                TextId::TrackingSlimeVr
            } else {
                TextId::TrackingEstimated
            };
            format!(
                "{} · {}",
                p.text(TextId::TrackingProportions),
                p.text(source)
            )
        }
    };
    p.label(&title, title_x, 43.0, 24.0, Weight::Bold, theme.text);
    if is(TrackingControl::Fold) {
        p.canvas.fill_circle(
            Point::new(FOLD.x + FOLD.w * 0.5, FOLD.y + FOLD.h * 0.5),
            20.0,
            theme.surface_hover,
        );
    }
    draw_icon(
        &mut p.canvas,
        Icon::Close,
        Point::new(FOLD.x + FOLD.w * 0.5, FOLD.y + FOLD.h * 0.5),
        18.0,
        theme.text_dim,
    );

    match content.page {
        TrackingPage::Home => paint_home(&mut p, content),
        TrackingPage::Proportions => paint_proportions(&mut p, content),
    }

    if let Some((text, warn)) = content.notice {
        let color = if warn { theme.warning } else { theme.text_dim };
        let text = p.text(text);
        p.label(text, PAD, NOTICE_Y, 16.0, Weight::Medium, color);
    } else if content.busy {
        p.label("…", PAD, NOTICE_Y, 16.0, Weight::Bold, theme.text_dim);
    }
    let _ = right;

    // Folded drop: the figure, a dot while physical trackers are on.
    let center = Point::new(
        BUBBLE_CELL.x + BUBBLE_CELL.w * 0.5,
        BUBBLE_CELL.y + BUBBLE_CELL.h * 0.5,
    );
    draw_icon(
        &mut p.canvas,
        Icon::Body,
        center,
        52.0,
        appearance.on_liquid(),
    );
    let dot = BUBBLE_CONTENT * 0.5 * 0.62;
    if content.source != 0 {
        let color = if content.source == 2 {
            Color::hex(0x9b6bff)
        } else {
            theme.accent
        };
        p.canvas.fill_circle(
            Point::new(center.x + dot * 0.7, center.y - dot * 0.7),
            9.0,
            color,
        );
    }
    p.canvas
}

fn paint_home(p: &mut Painter<'_>, content: &TrackingContent) {
    use TrackingControl as C;
    let theme = p.appearance.theme();
    let hover = content.hover;
    let is = |control: TrackingControl| hover == Some(control);

    p.row_label(TextId::TrackingSource, SOURCE_ROW);
    let names = [
        p.text(TextId::TrackingOff),
        p.text(TextId::TrackingEstimated),
        p.text(TextId::TrackingSlimeVr),
        p.text(TextId::TrackingStandable),
    ];
    for (i, chip) in chips(SOURCE_ROW, 4, 136.0).enumerate() {
        p.chip(
            chip,
            names[i],
            usize::from(content.source) == i,
            is(C::Source(i as u8)),
            true,
        );
    }
    let auto = p.text(TextId::TrackingAutoReal);
    p.label(
        auto,
        AUTO_ROW.x,
        Painter::baseline(AUTO_ROW),
        16.0,
        Weight::Medium,
        theme.text,
    );
    p.toggle(AUTO_ROW, content.auto_real, is(C::AutoReal), true);
    p.canvas
        .fill_rect(Rect::new(PAD, DIVIDER_Y, W - 2.0 * PAD, 2.0), theme.border);

    match content.source {
        1 => paint_estimated(p, content),
        2 => paint_slimevr(p, content),
        3 => {
            let hint = p.text(TextId::TrackingStandableHint);
            p.label(hint, PAD, 212.0, 17.0, Weight::Medium, theme.text_dim);
        }
        4 => {
            let hint = p.text(TextId::TrackingMetaHint);
            p.label(hint, PAD, 212.0, 17.0, Weight::Medium, theme.text_dim);
        }
        _ => {
            let hint = p.text(TextId::TrackingOffHint);
            p.label(hint, PAD, 212.0, 17.0, Weight::Medium, theme.text_dim);
        }
    }
}

fn paint_estimated(p: &mut Painter<'_>, content: &TrackingContent) {
    use TrackingControl as C;
    let theme = p.appearance.theme();
    let hover = content.hover;
    let is = |control: TrackingControl| hover == Some(control);
    let right = W - PAD;

    p.row_label(TextId::TrackingTrackers, SET_ROW);
    for (i, chip) in chips(SET_ROW, 3, CHIPS_X).enumerate() {
        let label = ["3", "6", "8"][i];
        p.chip(
            chip,
            label,
            usize::from(content.set) == i + 1,
            is(C::TrackerSet(i as u8)),
            true,
        );
    }

    // State line.
    let state = match content.body {
        Some(body) => {
            let mut parts = vec![p
                .text(if body.calibrated {
                    TextId::BodyCalibrated
                } else {
                    TextId::BodyNotCalibrated
                })
                .to_owned()];
            if body.height_mm > 0 {
                parts.push(format!("{:.2} m", f32::from(body.height_mm) / 1000.0));
            }
            if let Some(posture) = posture_text(body.posture) {
                parts.push(p.text(posture).to_owned());
            }
            parts.push(format!(
                "{} {}",
                body.publishing,
                p.language.mid_sentence(p.text(TextId::TrackingTrackers))
            ));
            parts.join(" · ")
        }
        None => String::new(),
    };
    p.label(
        &state,
        PAD,
        BODY_STATUS_Y,
        16.0,
        Weight::Medium,
        theme.text_dim,
    );

    let calibrate = match (content.countdown, content.calibrating) {
        (Some(seconds), _) => TextId::BodyCalibrateIn.with(p.language, seconds),
        (None, Some(percent)) => format!("{} {percent} %", p.text(TextId::BodyCalibrating)),
        (None, None) => p.text(TextId::BodyCalibrate).to_owned(),
    };
    p.button(CALIBRATE, &calibrate, true, is(C::Calibrate), true);
    let floor = p.text(TextId::BodySetFloor);
    p.button(FLOOR, floor, false, is(C::Floor), true);
    let feet = p.text(TextId::BodyResetFeet);
    p.button(FEET, feet, false, is(C::Feet), true);

    let height = if content.height_cm == 0 {
        p.text(TextId::TrackingAuto).to_owned()
    } else {
        format!("{} cm", content.height_cm)
    };
    for (row, label, value, make) in [
        (
            HEIGHT_ROW,
            TextId::BodyHeight,
            height,
            C::Height as fn(bool) -> C,
        ),
        (
            SMOOTH_ROW,
            TextId::BodySmoothing,
            format!("{} %", content.smoothing),
            C::Smoothing as fn(bool) -> C,
        ),
        (
            STEP_ROW,
            TextId::BodyStepLength,
            format!("{} %", content.step_length),
            C::StepLength as fn(bool) -> C,
        ),
    ] {
        p.row_label(label, row);
        let (minus, plus) = stepper(row);
        p.step_button(minus, false, is(make(false)), true);
        p.step_button(plus, true, is(make(true)), true);
        p.step_value(row, &value, false);
    }

    p.row_label(TextId::TrackingSitMode, SIT_ROW);
    let sit = [
        p.text(TextId::TrackingSitAuto),
        p.text(TextId::TrackingSitAlways),
        p.text(TextId::TrackingSitNever),
    ];
    for (i, chip) in chips(SIT_ROW, 3, CHIPS_X).enumerate() {
        p.chip(
            chip,
            sit[i],
            usize::from(content.sit) == i,
            is(C::Sit(i as u8)),
            true,
        );
    }
    let props = p.text(TextId::TrackingProportions).to_owned();
    p.button(EST_PROPORTIONS, &props, false, is(C::OpenProportions), true);
    let _ = right;
}

fn posture_text(posture: u8) -> Option<TextId> {
    match posture {
        1 => Some(TextId::PostureStanding),
        2 => Some(TextId::PostureCrouching),
        3 => Some(TextId::PostureSitting),
        4 => Some(TextId::PostureLying),
        _ => None,
    }
}

fn paint_slimevr(p: &mut Painter<'_>, content: &TrackingContent) {
    use TrackingControl as C;
    let theme = p.appearance.theme();
    let hover = content.hover;
    let is = |control: TrackingControl| hover == Some(control);
    let connected = content.link == SlimeLink::Connected;

    let (link, color) = match content.link {
        SlimeLink::Disabled => (TextId::TrackingLinkDisabled, theme.warning),
        SlimeLink::NoServer => (TextId::TrackingLinkNoServer, theme.warning),
        SlimeLink::DriverOnly => (TextId::TrackingLinkDriverOnly, theme.text_dim),
        SlimeLink::Connected => (TextId::TrackingLinkConnected, theme.accent_ink),
    };
    let link = p.text(link);
    p.label(link, PAD, LINK_Y, 16.0, Weight::Bold, color);

    let count = usize::from(content.tracker_count).min(2 * LIST_ROWS);
    if count == 0 && connected {
        let none = p.text(TextId::TrackingNoTrackers);
        p.label(
            none,
            PAD,
            LIST_TOP + 20.0,
            16.0,
            Weight::Medium,
            theme.text_dim,
        );
    }
    for (index, entry) in content.trackers[..count].iter().enumerate() {
        let cell = list_cell(index);
        let mid = cell.y + cell.h * 0.5;
        p.canvas.fill_circle(
            Point::new(cell.x + 7.0, mid),
            6.0,
            health_color(&theme, entry.health),
        );
        let name = p.text(place_text(entry.role));
        p.label(
            name,
            cell.x + 20.0,
            mid + 6.0,
            16.0,
            Weight::Medium,
            theme.text,
        );
        if let Some(battery) = entry.battery_percent {
            let level = f32::from(battery) / 100.0;
            let color = snail_ui::battery_color(&theme, level);
            p.label_right(
                &format!("{battery} %"),
                cell.x + cell.w,
                mid + 6.0,
                15.0,
                color,
            );
        }
    }

    let names = [
        p.text(TextId::TrackingResetYaw),
        p.text(TextId::TrackingResetFull),
        p.text(TextId::TrackingResetMounting),
    ];
    for (i, chip) in chips(RESETS_ROW, 3, RESETS_ROW.x).enumerate() {
        let running = content
            .resetting
            .filter(|(kind, _)| *kind as usize == i)
            .map(|(_, percent)| percent);
        let label = match running {
            Some(percent) => format!("{} {percent} %", names[i]),
            None => names[i].to_owned(),
        };
        p.button(chip, &label, i == 0, is(C::Reset(i as u8)), connected);
    }
    p.row_label(TextId::TrackingDelay, DELAY_ROW);
    for (i, chip) in chips(DELAY_ROW, 3, CHIPS_X).enumerate() {
        let label = format!("{} s", RESET_DELAYS[i]);
        p.chip(
            chip,
            &label,
            usize::from(content.delay) == i,
            is(C::Delay(i as u8)),
            connected,
        );
    }
    let pause_color = if connected {
        theme.text
    } else {
        theme.text_dim.with_alpha(128)
    };
    let pause_label = p.text(TextId::TrackingPause);
    p.label(
        pause_label,
        PAUSE_ROW.x,
        Painter::baseline(PAUSE_ROW),
        18.0,
        Weight::Medium,
        pause_color,
    );
    p.toggle(PAUSE_ROW, content.paused, is(C::Pause), connected);
    let props = p.text(TextId::TrackingProportions).to_owned();
    p.button(
        SLIME_PROPORTIONS,
        &props,
        false,
        is(C::OpenProportions),
        connected,
    );
}

fn paint_proportions(p: &mut Painter<'_>, content: &TrackingContent) {
    use TrackingControl as C;
    let theme = p.appearance.theme();
    let hover = content.hover;
    let is = |control: TrackingControl| hover == Some(control);
    let slime = content.slime_parts();

    let height = content
        .proportions
        .map(|props| props.height_mm)
        .filter(|h| *h > 0)
        .map_or_else(String::new, |h| {
            format!(
                "{} {:.2} m",
                p.text(TextId::BodyHeight),
                f32::from(h) / 1000.0
            )
        });
    p.label(
        &height,
        PAD,
        PROP_INFO_Y,
        16.0,
        Weight::Medium,
        theme.text_dim,
    );

    let groups = groups(slime);
    let group = usize::from(content.group).min(groups.len() - 1);
    for (i, chip) in chips(GROUP_ROW, groups.len(), GROUP_ROW.x).enumerate() {
        let label = p.text(groups[i].0);
        p.chip(chip, label, i == group, is(C::Group(i as u8)), true);
    }
    for (row, part) in groups[group].1.iter().enumerate() {
        let rect = part_row(row);
        let label = p.text(part_text(*part));
        p.label(
            label,
            rect.x,
            Painter::baseline(rect),
            17.0,
            Weight::Medium,
            theme.text,
        );
        let entry = content.proportions.and_then(|props| props.get(*part));
        let editable = part_editable(*part, slime) && entry.is_some();
        let (minus, plus) = stepper(rect);
        if part_editable(*part, slime) {
            p.step_button(
                minus,
                false,
                is(C::Part {
                    row: row as u8,
                    up: false,
                }),
                editable,
            );
            p.step_button(
                plus,
                true,
                is(C::Part {
                    row: row as u8,
                    up: true,
                }),
                editable,
            );
        }
        let (value, dim) = match entry {
            Some(entry) => {
                let mut text = cm(entry.mm);
                if entry.derived && !slime {
                    text = format!("{text} · {}", p.text(TextId::TrackingAuto));
                }
                (text, entry.derived)
            }
            None => ("—".to_owned(), true),
        };
        p.step_value(rect, &value, dim);
    }
    let hint = p.text(if slime {
        TextId::TrackingSlimeKeeps
    } else {
        TextId::TrackingFromHeight
    });
    p.label(hint, PAD, PART_HINT_Y, 15.0, Weight::Medium, theme.text_dim);
    let reset = p.text(TextId::TrackingResetProportions);
    p.button(
        RESET_PROPORTIONS,
        reset,
        false,
        is(C::ResetProportions),
        content.proportions.is_some(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_page_fits_and_controls_do_not_overlap() {
        let mut content = TrackingContent::sample();
        for (page, source, groups_count) in [
            (TrackingPage::Home, 0, 1),
            (TrackingPage::Home, 1, 1),
            (TrackingPage::Home, 2, 1),
            (TrackingPage::Home, 3, 1),
            (TrackingPage::Proportions, 1, 3),
            (TrackingPage::Proportions, 2, 4),
        ] {
            for group in 0..groups_count {
                content.page = page;
                content.source = source;
                content.group = group;
                let controls = layout(&content);
                for (i, (a, ca)) in controls.iter().enumerate() {
                    assert!(
                        a.x >= 0.0 && a.y >= 0.0 && a.x + a.w <= W && a.y + a.h <= H,
                        "{ca:?}"
                    );
                    for (b, cb) in &controls[i + 1..] {
                        let overlap = a.x < b.x + b.w
                            && b.x < a.x + a.w
                            && a.y < b.y + b.h
                            && b.y < a.y + a.h;
                        assert!(
                            !overlap,
                            "{ca:?} overlaps {cb:?} ({page:?} source {source})"
                        );
                    }
                    let center = Point::new(a.x + a.w * 0.5, a.y + a.h * 0.5);
                    assert_eq!(hit(&content, center), Some(*ca));
                }
            }
        }
    }

    #[test]
    fn groups_cover_each_source_and_the_spine_is_read_only() {
        let estimated: Vec<BodyPart> = groups(false)
            .iter()
            .flat_map(|(_, p)| p.iter().copied())
            .collect();
        assert_eq!(estimated.len(), 12);
        assert!(!part_editable(BodyPart::Spine, false));
        let slime: Vec<BodyPart> = groups(true)
            .iter()
            .flat_map(|(_, p)| p.iter().copied())
            .collect();
        assert_eq!(slime.len(), 21);
        assert!(!slime.contains(&BodyPart::Spine));
        for group in groups(true) {
            assert!(group.1.len() <= 10, "fits the page");
        }
    }

    #[test]
    fn paints_every_page_in_both_languages() {
        let mut fonts = Fonts::with_set(Appearance::Nacar.font_category().set()).unwrap();
        let mut content = TrackingContent::sample();
        content.proportions = Some(BodyProportions::empty(
            snail_protocol::Sequence::new(0),
            snail_protocol::TrackingResult::Report,
            snail_protocol::ProportionSource::SlimeVr,
        ));
        for language in [Language::Spanish, Language::English] {
            for page in [TrackingPage::Home, TrackingPage::Proportions] {
                for source in 0..4 {
                    content.language = language;
                    content.page = page;
                    content.source = source;
                    content.link = SlimeLink::Connected;
                    let canvas = paint(&mut fonts, Appearance::Nacar, &content);
                    assert_eq!((canvas.width(), canvas.height()), CANVAS_SIZE);
                    // `SNAILXR_PREVIEW_DIR=…` writes the pictures for review.
                    if let Some(dir) = std::env::var_os("SNAILXR_PREVIEW_DIR") {
                        let name = format!("tracking_{language:?}_{page:?}_{source}.ppm");
                        let ppm = snail_ui::encode_ppm(&canvas, Color::hex(0x303030));
                        std::fs::write(std::path::Path::new(&dir).join(name), ppm).unwrap();
                    }
                }
            }
        }
        content.language = Language::Spanish;
        content.page = TrackingPage::Home;
        content.source = 2;
        content.link = SlimeLink::NoServer;
        let disconnected = paint(&mut fonts, Appearance::Nacar, &content);
        assert_eq!((disconnected.width(), disconnected.height()), CANVAS_SIZE);
    }
}

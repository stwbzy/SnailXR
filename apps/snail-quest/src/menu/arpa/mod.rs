//! The «Arpa» menu (plan `ARPA_MENU_PLAN.md`): a column of bubbles that never
//! move and, beside it, five rows that are always at the same height, each
//! with the selector of its kind.
//!
//! This module runs on the menu thread. [`build`] follows the two passes of
//! `snail_ui::Panel`: the interact pass hit-tests, edits the model, describes
//! the screen as a [`Scene`] and reports only the regions where it differs
//! from the one painted; the paint pass draws that scene. The strokes behind
//! are layers of their own ([`strokes`], [`stage`]).

mod alarm;
mod games;
mod languages;
mod pages;
mod rows;
pub(crate) mod stage;
pub(crate) mod strokes;
pub(super) mod vision_draw;

use snail_protocol::{BodyPart, ProportionSource, TrackingRequest};
use snail_ui::motion::SpringParams;
use snail_ui::{
    arpa as art, column_x, draw_icon, Align, Appearance, Canvas, Color, Fonts, Icon, Language,
    Point, Rect, Skin, TextId, TextStyle, ToastKind, Ui, Weight,
};

use super::model::{LatencyHistory, MenuModel, ScreenActions, Tab};
use super::screen;
use crate::remote_settings::{BodyOutcome, ClipSaveOutcome, TrackingOutcome, UpdateResult};
use alarm::{Card, Part};
pub(crate) use games::ICON_SIDE as GAME_ICON_SIDE;
use pages::Takeover;
pub(crate) use rows::Section;
use rows::{Back, Control, Edit, Page, RowId, RowView, ROWS};

/// Latency of a head movement that starts to be noticed.
const BAD_LATENCY_MS: f32 = 60.0;
/// Round trip a good Wi-Fi stays under.
const BAD_ROUND_TRIP_MS: f32 = 12.0;
/// Pictures per second under the refresh rate that count as a drop.
const REFRESH_SLACK: f32 = 10.0;

// ----------------------------------------------------------------- Geometry

/// Size of the panel in pixels, at 1280 px/m.
pub(crate) const PANEL_PX: (u32, u32) = (1376, 880);
/// Where the center of the layout (`x`, `y` of the plan) is on the panel.
pub(super) const ORIGIN: Point = Point::new(690.0, 440.0);

/// Left edge of the names, and right edge of everything.
pub(super) const TEXT_X: f32 = -398.0;
pub(super) const END_X: f32 = 618.0;
/// Every selector starts here.
pub(super) const CONTROL_X: f32 = -24.0;
/// The threads leave the column here.
const FAN_X: f32 = -540.0;
const ROW_TOP: f32 = -221.0;
pub(crate) const ROW_PITCH: f32 = 98.0;
/// Middle of the header, of the help and of the legend.
pub(super) const HEADER_Y: f32 = -368.0;
pub(super) const FOOT_Y: f32 = 308.0;
const LEGEND_Y: f32 = 407.0;
/// Distance between bubbles, and the first one.
const BUBBLE_TOP: f32 = -183.0;
const BUBBLE_PITCH: f32 = 62.0;
const BUBBLE_R: f32 = 33.0;
const BUBBLE_ACTIVE_R: f32 = 38.0;
/// The track of «how much» from the start of the selector.
pub(super) const TRACK: (f32, f32) = (62.0, 444.0);
pub(super) const PLUS_X: f32 = 480.0;
/// Inline slider geometry for a combined ToggleRange row (leaving room for the right-aligned switch).
pub(super) const TOGGLE_RANGE_TRACK: (f32, f32) = (62.0, 368.0);
pub(super) const TOGGLE_RANGE_PLUS_X: f32 = 406.0;
pub(super) const TOGGLE_RANGE_VALUE_END: f32 = 544.0;
pub(super) const ACTION_W: f32 = 240.0;
const PILL_GAP: f32 = 10.0;
/// How far the light of a selector reaches around it.
const CONTROL_GLOW: f32 = 12.0;
pub(super) const HISTORY_W: f32 = 470.0;
pub(super) const TABS_X: f32 = -418.0;
const CLOSE_R: f32 = 27.0;

/// Height of the bar with the way back, between the tabs and the rows.
const BACK_H: f32 = 44.0;

/// Where a row is, in layout coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Place {
    /// Its middle.
    pub y: f32,
    /// Half of its height.
    pub half: f32,
}

impl Place {
    /// An ordinary row on a page where all are.
    #[cfg(test)]
    pub(super) const fn row(index: usize) -> Self {
        Self {
            y: row_y(index),
            half: ROW_PITCH * 0.5,
        }
    }

    /// The rows of `page`, from the top down.
    fn all(page: &Page) -> Vec<Self> {
        let mut top = ROW_TOP - ROW_PITCH * 0.5;
        if page.back.is_some() {
            top += BACK_H;
        }
        page.rows
            .iter()
            .map(|row| {
                let half = ROW_PITCH * 0.5 * row.slots() as f32;
                let y = top + half;
                top = y + half;
                Self { y, half }
            })
            .collect()
    }
}

/// Middle of row `index` in layout coordinates.
pub(crate) const fn row_y(index: usize) -> f32 {
    ROW_TOP + ROW_PITCH * index as f32
}

pub(super) const fn at(x: f32, y: f32) -> Point {
    Point::new(ORIGIN.x + x, ORIGIN.y + y)
}

/// Rectangle of the layout, on the panel.
pub(super) const fn area(x0: f32, y0: f32, x1: f32, y1: f32) -> Rect {
    Rect::new(ORIGIN.x + x0, ORIGIN.y + y0, x1 - x0, y1 - y0)
}

pub(super) fn bubble_center(index: usize) -> Point {
    let y = BUBBLE_TOP + BUBBLE_PITCH * index as f32;
    let x = if vision_draw::ENABLED {
        -574.0
    } else {
        column_x(y)
    };
    at(x, y)
}

/// The bubble with its name: one target as tall as the distance between
/// them, so the column has no holes.
fn bubble_cell(index: usize) -> Rect {
    let center = bubble_center(index);
    if vision_draw::ENABLED {
        Rect::new(center.x - 96.0, center.y - 31.0, 192.0, BUBBLE_PITCH)
    } else {
        Rect::new(center.x - 72.0, center.y - 44.0, 144.0, BUBBLE_PITCH)
    }
}

/// What a bubble paints, its shadow included: more than its target.
pub(super) fn bubble_paint(index: usize) -> Rect {
    if vision_draw::ENABLED {
        bubble_cell(index).inset_xy(-4.0, -4.0)
    } else {
        bubble_cell(index).inset_xy(0.0, -18.0)
    }
}

/// Everything right of the column.
const PAGE: Rect = area(FAN_X - 6.0, -440.0, 686.0, 440.0);
pub(super) const HEADER: Rect = area(TEXT_X - 30.0, -420.0, 686.0, -276.0);
pub(super) const FOOT: Rect = area(TEXT_X - 30.0, 270.0, 686.0, 352.0);
/// Where the threads bend.
/// It only touches the rows: regions that overlap are painted as one.
const FAN: Rect = area(FAN_X - 6.0, -440.0, TEXT_X - 10.0, 440.0);

pub(super) fn row_rect(place: Place) -> Rect {
    let Place { y, half } = place;
    if vision_draw::ENABLED {
        area(TEXT_X - 28.0, y - half, 642.0, y + half)
    } else {
        area(TEXT_X - 10.0, y - half - 15.0, 686.0, y + half + 15.0)
    }
}

pub(super) fn control_rect(place: Place, from: f32, to: f32, half: f32) -> Rect {
    let y = place.y;
    area(CONTROL_X + from, y - half, CONTROL_X + to, y + half)
}

/// Width of each pill of `count` options.
fn option_width(count: usize) -> f32 {
    let count = count.max(1) as f32;
    let raw = (END_X - CONTROL_X - PILL_GAP * (count - 1.0)) / count;
    if vision_draw::ENABLED {
        raw.clamp(120.0, 176.0)
    } else {
        raw.min(200.0)
    }
}

pub(super) fn option_rect(row: Place, index: usize, count: usize) -> Rect {
    let width = option_width(count);
    if vision_draw::ENABLED {
        let total = width * count.max(1) as f32 + PILL_GAP * count.saturating_sub(1) as f32;
        let start = (END_X - CONTROL_X) - total;
        let x = start + (width + PILL_GAP) * index as f32;
        control_rect(row, x, x + width, 24.0)
    } else {
        let x = (width + PILL_GAP) * index as f32;
        control_rect(row, x, x + width, art::PILL * 0.5)
    }
}

/// Option hitbox matching the visual widget (`Quality` preset cards vs right-aligned segmented pills).
pub(super) fn option_rect_for(
    row_id: Option<RowId>,
    row: Place,
    index: usize,
    count: usize,
) -> Rect {
    if vision_draw::ENABLED && row_id == Some(RowId::Quality) {
        let gap = 10.0;
        let n = count.max(1) as f32;
        let card_w = (vision_draw::CONTENT_W - gap * count.saturating_sub(1) as f32) / n;
        let x = vision_draw::CONTENT_LEFT + (card_w + gap) * index as f32;
        Rect::new(x, 170.0, card_w, 84.0)
    } else if vision_draw::ENABLED && row_id == Some(RowId::Profile) {
        let (gap, high) = (16.0, row.half * 2.0 - 20.0);
        let width = (vision_draw::CONTENT_W - gap) * 0.5;
        let x = vision_draw::CONTENT_LEFT + (width + gap) * index as f32;
        Rect::new(x, ORIGIN.y + row.y - high * 0.5, width, high)
    } else if vision_draw::ENABLED && row_id == Some(RowId::BodyParts) {
        // Squares, as wide as three of them can be.
        let gap = 24.0;
        let side = (vision_draw::CONTENT_W - gap * 2.0) / 3.0;
        let x = vision_draw::CONTENT_LEFT + (side + gap) * index as f32;
        Rect::new(x, ORIGIN.y + row.y - side * 0.5, side, side)
    } else {
        option_rect(row, index, count)
    }
}

pub(super) fn toggle_hit_rect(place: Place) -> Rect {
    if vision_draw::ENABLED {
        control_rect(
            place,
            (END_X - CONTROL_X) - 210.0,
            (END_X - CONTROL_X) + 6.0,
            44.0,
        )
    } else {
        control_rect(place, -8.0, 340.0, 50.0)
    }
}

pub(super) fn toggle_range_switch_hit_rect(place: Place) -> Rect {
    if vision_draw::ENABLED {
        control_rect(
            place,
            (END_X - CONTROL_X) - 86.0,
            (END_X - CONTROL_X) + 6.0,
            44.0,
        )
    } else {
        control_rect(
            place,
            (END_X - CONTROL_X) - art::TOGGLE - 8.0,
            (END_X - CONTROL_X) + 8.0,
            50.0,
        )
    }
}

pub(super) fn action_rect(place: Place) -> Rect {
    if vision_draw::ENABLED {
        control_rect(
            place,
            (END_X - CONTROL_X) - ACTION_W,
            END_X - CONTROL_X,
            24.0,
        )
    } else {
        control_rect(place, 0.0, ACTION_W, art::PILL * 0.5)
    }
}

/// The arrow back to the page before and the name of this one: one target.
pub(super) const BACK: Rect = Rect::new(vision_draw::CONTENT_LEFT, 163.0, 300.0, BACK_H);

pub(super) fn tab_rect(index: usize, count: usize) -> Rect {
    if vision_draw::ENABLED {
        let gap = 8.0;
        let width = match count {
            0..=3 => 140.0,
            4..=5 => 136.0,
            _ => (vision_draw::CONTENT_W - gap * count.saturating_sub(1) as f32) / count as f32,
        };
        let x = TABS_X + (width + gap) * index as f32;
        area(x, -330.0, x + width, -286.0)
    } else {
        let (width, gap) = match count {
            0..=3 => (130.0, 10.0),
            4..=5 => (124.0, 8.0),
            _ => (101.0, 8.0),
        };
        let x = TABS_X + (width + gap) * index as f32;
        area(x, HEADER_Y - 27.0, x + width, HEADER_Y + 27.0)
    }
}

pub(super) const fn close_center() -> Point {
    at(END_X - CLOSE_R, HEADER_Y)
}

/// Where the drop of a range sits at `stop`.
pub(super) fn stop_x(stop: u32, last: u32) -> f32 {
    let t = stop.min(last) as f32 / last.max(1) as f32;
    ORIGIN.x + CONTROL_X + TRACK.0 + (TRACK.1 - TRACK.0) * t
}

/// Where the drop of an inline ToggleRange slider sits at `stop`.
pub(super) fn toggle_range_stop_x(stop: u32, last: u32) -> f32 {
    let t = stop.min(last) as f32 / last.max(1) as f32;
    ORIGIN.x + CONTROL_X + TOGGLE_RANGE_TRACK.0 + (TOGGLE_RANGE_TRACK.1 - TOGGLE_RANGE_TRACK.0) * t
}

// -------------------------------------------------------------------- State

/// Something the laser can be on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Spot {
    Section(usize),
    Page(usize),
    Close,
    /// From a part of the body to the three of them.
    Back,
    Undo,
    Row(usize),
    Minus(usize),
    Plus(usize),
    Track(usize),
    Option(usize, usize),
    Switch(usize),
    Button(usize),
    /// A key of the number pad, and a button of its page.
    Key(usize),
    PageButton(usize),
    /// A VR game of the PC: its place and its `app_id`.
    Game(usize, u32),
    /// Something on the card of the alarms or of the languages.
    Card(Part),
}

impl Spot {
    const fn row(self) -> Option<usize> {
        match self {
            Self::Row(row)
            | Self::Minus(row)
            | Self::Plus(row)
            | Self::Track(row)
            | Self::Option(row, _)
            | Self::Switch(row)
            | Self::Button(row) => Some(row),
            _ => None,
        }
    }
}

/// What the controller says about a gesture; the strongest of a frame wins.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum Touch {
    /// A drag moved one step.
    Step,
    /// The laser is on something else.
    Point,
    /// Pressed something that cannot be used.
    Refuse,
    Press,
    /// Undo, or another color.
    Back,
}

impl Touch {
    /// Amplitude and milliseconds.
    pub(crate) const fn pulse(self) -> (f32, u64) {
        match self {
            Self::Step => (0.10, 4),
            Self::Point => (0.15, 6),
            Self::Refuse => (0.25, 60),
            Self::Press => (0.40, 20),
            Self::Back => (0.40, 30),
        }
    }
}

/// The last 45 s of what Pulse shows besides the latency.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Histories {
    frames: LatencyHistory,
    round_trip: LatencyHistory,
    late: LatencyHistory,
}

/// The last change, to put it back.
#[derive(Clone, Debug, PartialEq)]
struct Undo {
    row: RowId,
    section: Section,
    page: usize,
    part: Option<u8>,
    back: Back,
    /// The old value, in words.
    was: String,
    /// Steps of one gesture are one change until this time.
    merge_until: f64,
}

/// A `−` or `+` held down.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Held {
    /// The row, or a part of the alarm's time after them.
    row: usize,
    up: bool,
    next: f64,
    repeats: u32,
}

/// What the buttons of the controllers asked for, done in the next frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Commands {
    pub undo: bool,
    pub next_color: bool,
    pub section: Option<Section>,
    /// B while the alarm rings.
    pub dismiss: bool,
}

impl Commands {
    pub(crate) fn any(self) -> bool {
        self != Self::default()
    }
}

/// What the menu remembers between frames and openings.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ArpaState {
    section: Section,
    /// Page and row each theme was left on.
    page: [usize; 6],
    focus: [usize; 6],
    /// The part of the body that is open, on its page.
    part: Option<u8>,
    hover: Option<Spot>,
    down: Option<Spot>,
    held: Option<Held>,
    undo: Option<Undo>,
    /// The card of the alarms is open over the menu, on one of them.
    alarms_open: Option<usize>,
    /// The card of the languages is open, on this page.
    languages_open: Option<usize>,
    /// A line that takes the place of the help for a while.
    notice: Option<(TextId, bool, f64)>,
    pub commands: Commands,
    pub history: Histories,
    first_server: usize,
    /// Index into the delays of a SlimeVR reset.
    reset_delay: u8,
    /// A proportion set here and not yet confirmed by the PC.
    sent_part: Option<(ProportionSource, BodyPart, i16)>,
    part_unsent: bool,
    part_middle: Vec<(BodyPart, i32)>,
    /// Number of the clip save started here.
    pub clip_request: Option<u32>,
    seen: Option<Seen>,
    painted: Option<Scene>,
}

/// Answers of the PC already told.
#[derive(Clone, Debug, PartialEq)]
struct Seen {
    update: Option<UpdateResult>,
    body: Option<BodyOutcome>,
    tracking: Option<TrackingOutcome>,
    clip: Option<ClipSaveOutcome>,
    proportions: [Option<snail_protocol::BodyProportions>; 2],
}

impl Default for ArpaState {
    fn default() -> Self {
        Self {
            section: Section::Pc,
            page: [0; 6],
            focus: [0; 6],
            part: None,
            hover: None,
            down: None,
            held: None,
            undo: None,
            alarms_open: None,
            languages_open: None,
            notice: None,
            commands: Commands::default(),
            history: Histories::default(),
            first_server: 0,
            reset_delay: 1,
            sent_part: None,
            part_unsent: false,
            part_middle: Vec::new(),
            clip_request: None,
            seen: None,
            painted: None,
        }
    }
}

impl ArpaState {
    /// The menu opens: what was pending of the last time is gone.
    pub(crate) fn opened(&mut self) {
        self.undo = None;
        self.alarms_open = None;
        self.languages_open = None;
        self.notice = None;
        self.held = None;
        self.down = None;
    }

    /// A sample of the stream, every half second.
    pub(crate) fn sample(&mut self, stats: &super::model::StatsView) {
        let on = stats.resolution.is_some();
        let history = &mut self.history;
        history.frames.push(stats.frames_per_second.filter(|_| on));
        history.round_trip.push(stats.round_trip_ms.filter(|_| on));
        history.late.push(on.then_some(stats.late_frames as f32));
    }

    /// The row in use, for the stroke behind it; `None` when a page without
    /// rows is open.
    pub(crate) fn row_in_use(&self) -> Option<usize> {
        let scene = self.painted.as_ref()?;
        let rows = scene.takeover.is_none() && scene.card.is_none() && !scene.rows.is_empty();
        rows.then_some(scene.focus)
    }

    /// Middle of that row in the layout.
    pub(crate) fn row_in_use_y(&self) -> Option<f32> {
        let places = &self.painted.as_ref()?.places;
        places.get(self.row_in_use()?).map(|place| place.y)
    }

    /// The flat panel's tab that shows the same, so the rest of the menu
    /// thread knows what is on screen.
    fn tab(&self) -> Tab {
        match (self.section, self.page[self.section.index()]) {
            (Section::Pc, 2) => Tab::Stats,
            (Section::Pc, _) => Tab::Connect,
            (Section::Image, 0 | 1) => Tab::Stream,
            (Section::Image, _) => Tab::Display,
            (Section::Desktop, _) => Tab::Desktop,
            (Section::Audio, _) => Tab::Audio,
            (Section::Tracking, _) => Tab::Body,
            (Section::Settings, _) => Tab::General,
        }
    }
}

/// Everything on the panel. Two equal scenes are the same pixels.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Scene {
    language: Language,
    appearance: Appearance,
    glass_blur: bool,
    section: Section,
    page: usize,
    pages: Vec<TextId>,
    status: Vec<(String, bool)>,
    rows: Vec<RowView>,
    /// Where each of `rows` is.
    places: Vec<Place>,
    /// What the arrow back is next to.
    back: Option<TextId>,
    focus: usize,
    note: (String, bool),
    undo: Option<String>,
    badges: [Option<bool>; 6],
    hover: Option<Spot>,
    down: Option<Spot>,
    takeover: Option<Takeover>,
    /// The PC's VR games, under its rows.
    strip: Option<games::Strip>,
    /// What is open over everything else.
    card: Option<Card>,
}

impl Scene {
    fn of(model: &MenuModel, state: &ArpaState, language: Language, now: f64) -> Self {
        let section = state.section;
        let pages = rows::pages(model, state, section);
        let page = state.page[section.index()].min(pages.len() - 1);
        let takeover = Takeover::of(model, section, language);
        let rows: Vec<RowView> = if takeover.is_some() {
            Vec::new()
        } else {
            pages[page]
                .rows
                .iter()
                .take(ROWS)
                .map(|row| row.view(model, state, language))
                .collect()
        };
        let places = Place::all(&pages[page]);
        let strip = if section == Section::Pc && page == 0 && takeover.is_none() {
            let old = state.painted.as_ref().and_then(|old| old.strip.as_ref());
            games::Strip::of(model, language, rows.len(), old)
        } else {
            None
        };
        let back = pages[page].back.filter(|_| takeover.is_none());
        let focus = state.focus[section.index()].min(rows.len().saturating_sub(1));
        let note = match state.notice.filter(|(.., until)| now < *until) {
            Some((text, warn, _)) => (text.text(language).to_owned(), warn),
            None => (
                rows.get(focus)
                    .map_or_else(String::new, |row| row.help.clone()),
                false,
            ),
        };
        let undo = state.undo.as_ref().map(|undo| {
            if rows.get(focus).is_some_and(|row| row.id == undo.row) {
                TextId::ArpaBackTo.with(language, &undo.was)
            } else {
                let name = undo.row.view(model, state, language).name;
                TextId::ArpaUndo.with(language, name)
            }
        });
        Self {
            language,
            appearance: model.appearance(),
            glass_blur: model.glass_blur && model.glass_blur_live,
            section,
            page,
            pages: if pages.len() > 1 {
                pages.iter().map(|page| page.name).collect()
            } else {
                Vec::new()
            },
            status: rows::status(model, language),
            rows,
            places,
            back,
            focus,
            note,
            undo,
            badges: Section::ALL.map(|section| rows::badge(model, state, section)),
            hover: state.hover,
            down: state.down,
            takeover,
            strip,
            card: Card::of(model, state, language),
        }
    }

    /// What changes when the focus goes to or leaves `row`: the thread that
    /// lights up, and the selector too if it shows the focus (a range).
    fn focus_paint(&self, row: usize) -> Rect {
        if vision_draw::ENABLED {
            return Rect::default();
        }
        let Some(place) = self.places.get(row).copied() else {
            return Rect::default();
        };
        match self.rows.get(row) {
            Some(view)
                if !matches!(
                    view.control,
                    Control::Range { .. } | Control::ToggleRange { .. }
                ) =>
            {
                let y = place.y;
                area(TEXT_X - 10.0, y - 10.0, thread_end(view) + 8.0, y + 10.0)
            }
            _ => row_rect(place),
        }
    }

    /// What changes when the laser goes on or off a selector of a row (or
    /// is pressed on it): that selector, with the glow around it.
    fn control_paint(&self, spot: Spot) -> Rect {
        let Some(row) = spot.row() else {
            return Rect::default();
        };
        let Some(place) = self.places.get(row).copied() else {
            return Rect::default();
        };
        if matches!(
            self.rows.get(row).map(|view| &view.control),
            Some(Control::ToggleRange { .. })
        ) {
            return row_rect(place);
        }
        let reach = |from: f32, to: f32, half: f32| {
            control_rect(place, from, to, half).inset(-CONTROL_GLOW)
        };
        match spot {
            Spot::Minus(_) => {
                if vision_draw::ENABLED {
                    reach(-4.0, 44.0, 28.0)
                } else {
                    reach(0.0, 2.0 * art::STEP, art::STEP)
                }
            }
            Spot::Plus(_) => {
                if vision_draw::ENABLED {
                    reach(PLUS_X - 24.0, PLUS_X + 24.0, 28.0)
                } else {
                    reach(PLUS_X - art::STEP, PLUS_X + art::STEP, art::STEP)
                }
            }
            Spot::Track(_) => {
                if vision_draw::ENABLED {
                    reach(46.0, 472.0, 28.0)
                } else {
                    reach(20.0, 500.0, 48.0)
                }
            }
            Spot::Option(_, option) => {
                let row_view = self.rows.get(row);
                let count = match row_view.map(|view| &view.control) {
                    Some(Control::Options { names, .. }) => names.len(),
                    // Not what it was: all of the selector.
                    _ => return row_rect(place),
                };
                option_rect_for(row_view.map(|v| v.id), place, option, count).inset(-CONTROL_GLOW)
            }
            Spot::Switch(_) => toggle_hit_rect(place).inset(-CONTROL_GLOW),
            Spot::Button(_) => action_rect(place).inset(-CONTROL_GLOW),
            _ => control_rect(place, -12.0, 716.0, 63.0),
        }
    }

    /// Where this scene differs from the `old` one.
    fn changes(&self, old: &Self) -> Vec<Rect> {
        if self.language != old.language
            || self.appearance != old.appearance
            || self.glass_blur != old.glass_blur
            || self.card.is_some() != old.card.is_some()
        {
            return vec![area(-690.0, -440.0, 686.0, 440.0)];
        }
        let mut out = Vec::new();
        if let (Some(new), Some(old)) = (&self.card, &old.card) {
            out.extend(new.changes(old));
        }
        for (index, (new, old)) in self.badges.iter().zip(old.badges).enumerate() {
            if *new != old {
                out.push(bubble_paint(index));
            }
        }
        if self.section != old.section {
            out.push(bubble_paint(self.section.index()));
            out.push(bubble_paint(old.section.index()));
        }
        if self.section != old.section
            || self.page != old.page
            || self.pages != old.pages
            || self.takeover != old.takeover
            || self.places != old.places
            || self.back != old.back
        {
            out.push(PAGE);
            return out;
        }
        if self.status != old.status {
            out.push(HEADER);
        }
        if self.strip != old.strip {
            out.push(games::STRIP);
        }
        if self.note != old.note || self.undo != old.undo {
            out.push(FOOT);
        }
        for (place, (new, old)) in self.places.iter().zip(self.rows.iter().zip(&old.rows)) {
            if new != old {
                out.push(row_rect(*place));
            }
        }
        if self.focus != old.focus {
            out.extend([
                self.focus_paint(self.focus),
                old.focus_paint(old.focus),
                FAN,
            ]);
        }
        if self.hover != old.hover || self.down != old.down {
            for spot in [self.hover, old.hover, self.down, old.down] {
                out.extend(match spot {
                    Some(Spot::Section(index)) => Some(bubble_paint(index)),
                    Some(Spot::Page(_)) => Some(HEADER),
                    Some(Spot::Close) => Some(if vision_draw::ENABLED {
                        vision_draw::CHROME_RECT
                    } else {
                        HEADER
                    }),
                    Some(Spot::Back) => Some(BACK.inset(-4.0)),
                    Some(Spot::Undo) => Some(FOOT),
                    Some(Spot::Key(_) | Spot::PageButton(_)) => Some(PAGE),
                    Some(Spot::Game(index, _)) => Some(games::card_rect(index)),
                    Some(Spot::Card(part)) => self.card.as_ref().and_then(|card| card.paint(part)),
                    Some(Spot::Row(_)) | None => None,
                    Some(spot) => Some(self.control_paint(spot)),
                });
            }
        }
        out
    }
}

// -------------------------------------------------------------------- Build

/// Builds the menu. `model.arpa` must be there.
pub(crate) fn build(ui: &mut Ui<'_>, model: &mut MenuModel, actions: &mut ScreenActions) {
    let Some(mut state) = model.arpa.take() else {
        return;
    };
    if !ui.is_painting() {
        observe(&mut state, model, ui.now());
        interact(ui, &mut state, model, actions);
        let tab = screen::tab_index(state.tab());
        if tab != model.tab {
            model.tab = tab;
            actions.tab_changed = true;
        }
        let scene = Scene::of(model, &state, ui.language(), ui.now());
        match &state.painted {
            Some(old) => {
                for rect in scene.changes(old) {
                    ui.damage(rect);
                }
            }
            None => ui.damage(ui.bounds()),
        }
        state.painted = Some(scene);
    }
    if let Some(scene) = &state.painted {
        draw(ui, scene);
    }
    model.arpa = Some(state);
}

/// Tells what the PC answered since the last frame.
fn observe(state: &mut ArpaState, model: &MenuModel, now: f64) {
    const SECONDS: f64 = 4.0;
    let remote = &model.remote.settings;
    let seen = Seen {
        update: remote.last_result.clone(),
        body: remote.body.last_outcome,
        tracking: remote.tracking.last_outcome,
        clip: remote.streamers.last_save,
        proportions: [remote.tracking.estimated, remote.tracking.slimevr],
    };
    let Some(old) = state.seen.replace(seen.clone()) else {
        return;
    };
    if seen == old {
        return;
    }
    if seen.update != old.update {
        // What worked shows by itself; the rest needs words.
        state.notice = model
            .remote
            .notice()
            .filter(|(kind, text)| *kind != ToastKind::Info || *text == TextId::RestartsStream)
            .map(|(kind, text)| (text, kind != ToastKind::Info, now + SECONDS));
    }
    if seen.body != old.body {
        if let Some((kind, text)) = screen::body_notice(&model.remote, &remote.body) {
            state.notice = Some((text, kind != ToastKind::Info, now + SECONDS));
        }
    }
    if seen.tracking != old.tracking {
        let answer = seen
            .tracking
            .and_then(|outcome| tracking_notice(outcome).map(|notice| (outcome, notice)));
        if let Some((outcome, (text, warn))) = answer {
            state.notice = Some((text, warn, now + SECONDS));
            if matches!(outcome.request, TrackingRequest::ProportionSet { .. }) {
                state.sent_part = None;
            }
        }
    }
    if seen.proportions != old.proportions && !state.part_unsent {
        state.sent_part = None;
    }
    if seen.clip != old.clip {
        if let Some(outcome) = seen
            .clip
            .filter(|outcome| Some(outcome.request) == state.clip_request)
        {
            use snail_protocol::ClipResult;
            state.clip_request = None;
            let (text, warn) = match outcome.result {
                ClipResult::Saved => (TextId::ClipSaved, false),
                ClipResult::Empty => (TextId::ClipEmpty, true),
                ClipResult::Busy => (TextId::ClipBusy, true),
                ClipResult::Disabled => (TextId::ClipsOffStatus, true),
                _ => (TextId::ClipFailed, true),
            };
            state.notice = Some((text, warn, now + SECONDS));
        }
    }
}

fn tracking_notice(outcome: TrackingOutcome) -> Option<(TextId, bool)> {
    use snail_protocol::TrackingResult as R;
    match outcome.result {
        // Steps and reads need no «done».
        R::Done | R::Report => (!matches!(
            outcome.request,
            TrackingRequest::ProportionSet { .. } | TrackingRequest::ProportionsGet(_)
        ))
        .then_some((TextId::TrackingDone, false)),
        R::Failed => Some((TextId::TrackingFailed, true)),
        R::Unavailable => Some((TextId::TrackingUnavailable, true)),
        R::Unsupported => Some((TextId::TrackingUnsupported, true)),
        R::Busy => Some((TextId::TrackingBusy, true)),
    }
}

/// A `−` or `+` held repeats after this, then ever faster.
const REPEAT_AFTER_S: f64 = 0.45;
const REPEAT_EVERY_S: f64 = 0.11;
const REPEAT_FAST_S: f64 = 0.045;
/// Steps closer than this are one change to undo.
const MERGE_S: f64 = 1.2;

struct Hands<'a> {
    state: &'a mut ArpaState,
    actions: &'a mut ScreenActions,
    hover: Option<Spot>,
    down: Option<Spot>,
}

impl Hands<'_> {
    fn touch(&mut self, touch: Touch) {
        self.actions.touch = self.actions.touch.max(Some(touch));
    }

    /// Hit-tests `spot`: the first one under the laser has it. Returns whether it was pressed just now, and whether
    /// it was released on it.
    fn spot(&mut self, ui: &mut Ui<'_>, spot: Spot, rect: Rect) -> (bool, bool) {
        let response = ui.hit(&format!("{spot:?}"), rect);
        if response.hovered && self.hover.is_none() {
            self.hover = Some(spot);
        }
        let pressed = response.pressed && self.state.down.is_none();
        if response.pressed {
            self.down = Some(spot);
        }
        (pressed, response.clicked)
    }
}

fn interact(
    ui: &mut Ui<'_>,
    state: &mut ArpaState,
    model: &mut MenuModel,
    actions: &mut ScreenActions,
) {
    let commands = std::mem::take(&mut state.commands);
    if model.night.ring.is_some() {
        // The alarm goes before whatever was open.
        state.alarms_open = None;
        state.languages_open = None;
    }
    let mut hands = Hands {
        state,
        actions,
        hover: None,
        down: None,
    };
    if let Some(section) = commands.section {
        go_to(&mut hands, model, section, None);
    }
    if let Some(card) = Card::of(model, hands.state, ui.language()) {
        alarm::interact(ui, &mut hands, model, &card, commands);
        settle(hands);
        return;
    }
    if commands.next_color && !vision_draw::ENABLED {
        let next = model.appearance().next_in_arpa();
        model.set_appearance(next);
        hands.actions.appearance_changed = true;
        hands.touch(Touch::Back);
    }

    for (index, section) in Section::ALL.into_iter().enumerate() {
        let (pressed, _) = hands.spot(ui, Spot::Section(index), bubble_cell(index));
        if pressed {
            hands.touch(Touch::Press);
            go_to(&mut hands, model, section, None);
        }
    }
    let close = if vision_draw::ENABLED {
        vision_draw::close_hit_rect()
    } else {
        let close = close_center();
        Rect::new(close.x - 36.0, close.y - 32.0, 72.0, 64.0)
    };
    if hands.spot(ui, Spot::Close, close).1 {
        hands.actions.close = true;
    }

    let language = ui.language();
    let section = hands.state.section;
    let pages = rows::pages(model, hands.state, section);
    let page = hands.state.page[section.index()].min(pages.len() - 1);
    let open = Takeover::of(model, section, language);
    if pages.len() > 1 && open.is_none() {
        for index in 0..pages.len() {
            let rect = tab_rect(index, pages.len()).inset_xy(-4.0, -6.0);
            let (pressed, _) = hands.spot(ui, Spot::Page(index), rect);
            if pressed {
                hands.touch(Touch::Press);
                go_to(&mut hands, model, section, Some((index, None)));
            }
        }
    }
    if open.is_none() && pages[page].back.is_some() {
        let (pressed, _) = hands.spot(ui, Spot::Back, BACK);
        if pressed {
            hands.touch(Touch::Press);
            go_to(&mut hands, model, section, Some((page, None)));
        }
    }
    let undo = hands.state.painted.as_ref().and_then(|s| s.undo.clone());
    let undone = match undo {
        Some(label) => {
            let rect = undo_rect(ui, &label).inset_xy(-6.0, -8.0);
            hands.spot(ui, Spot::Undo, rect).1
        }
        None => false,
    };
    if undone || commands.undo {
        take_back(&mut hands, model);
    }

    if let Some(page) = &open {
        pages::interact(ui, &mut hands, model, page);
    } else {
        let places = Place::all(&pages[page]);
        for (index, row) in pages[page].rows.iter().take(ROWS).enumerate() {
            interact_row(
                ui,
                &mut hands,
                model,
                (index, places[index]),
                *row,
                language,
            );
        }
        if section == Section::Pc && page == 0 {
            games::interact(ui, &mut hands, model);
        }
    }

    // Pointing at a row makes it the one in use; leaving it changes nothing.
    if let Some(row) = hands.hover.and_then(Spot::row) {
        if row < pages[page].rows.len() && hands.down.is_none() {
            hands.state.focus[hands.state.section.index()] = row;
        }
    }
    settle(hands);
    if state.held.is_some() {
        ui.stay_awake();
    }
    if model.pairing.confirm_forget && state.section != Section::Pc {
        model.pairing.confirm_forget = false;
    }
    // A proportion is sent once it is let go, one at a time.
    if state.part_unsent && state.down.is_none() && !model.remote.settings.tracking.busy {
        state.part_unsent = false;
        if let Some((source, part, mm)) = state.sent_part {
            actions.tracking = Some(TrackingRequest::ProportionSet { source, part, mm });
        }
    }
}

/// Keeps where the laser is for the next frame.
fn settle(hands: Hands<'_>) {
    let Hands {
        state,
        actions,
        hover,
        down,
    } = hands;
    if hover != state.hover && hover.is_some() && down.is_none() {
        actions.touch = actions.touch.max(Some(Touch::Point));
    }
    state.hover = hover;
    state.down = down;
    if down.is_none() {
        state.held = None;
    }
}

/// Whether a `−` or `+` counts in this frame: pressed, or held long enough.
fn step_due(state: &mut ArpaState, row: usize, up: bool, pressed: bool, now: f64) -> bool {
    if pressed {
        state.held = Some(Held {
            row,
            up,
            next: now + REPEAT_AFTER_S,
            repeats: 0,
        });
        return true;
    }
    let Some(held) = state
        .held
        .as_mut()
        .filter(|held| held.row == row && held.up == up && now >= held.next)
    else {
        return false;
    };
    held.repeats += 1;
    held.next = now
        + if held.repeats > 12 {
            REPEAT_FAST_S
        } else {
            REPEAT_EVERY_S
        };
    true
}

/// Opens a theme (where it was left) or one of its pages, with a part of the
/// body or without.
fn go_to(
    hands: &mut Hands<'_>,
    model: &mut MenuModel,
    section: Section,
    page: Option<(usize, Option<u8>)>,
) {
    let state = &mut *hands.state;
    let index = section.index();
    let (page, part) = page.unwrap_or((state.page[index], state.part));
    if section == state.section && page == state.page[index] && part == state.part {
        if section == Section::Pc {
            // Pressing PC again leaves the number pad.
            model.connect.manual = None;
        }
        return;
    }
    if page != state.page[index] || part != state.part {
        state.focus[index] = 0;
    }
    state.section = section;
    state.part = part;
    state.page[index] = page;
    state.held = None;
    state.notice = None;
    model.connect.manual = None;
    if section == Section::Pc {
        model.pairing.confirm_forget = false;
    }
    let pages = rows::pages(model, state, section);
    let page = &pages[page.min(pages.len() - 1)];
    rows::opened(model, page, hands.actions);
    log::debug!("SnailXR menu: {section:?}, {:?}", page.name);
}

/// Puts the last change back, going to its row so it is seen.
fn take_back(hands: &mut Hands<'_>, model: &mut MenuModel) {
    let Some(undo) = hands.state.undo.take() else {
        return;
    };
    rows::restore(model, hands.state, hands.actions, undo.row, undo.back);
    hands.touch(Touch::Back);
    go_to(hands, model, undo.section, Some((undo.page, undo.part)));
    let pages = rows::pages(model, hands.state, undo.section);
    let rows = &pages[undo.page.min(pages.len() - 1)].rows;
    if let Some(row) = rows.iter().position(|row| *row == undo.row) {
        hands.state.focus[undo.section.index()] = row;
    }
}

fn interact_row(
    ui: &mut Ui<'_>,
    hands: &mut Hands<'_>,
    model: &mut MenuModel,
    (index, place): (usize, Place),
    row: RowId,
    language: Language,
) {
    let view = row.view(model, hands.state, language);
    let mut edit = None;
    let mut touch = Touch::Press;
    let mut refused = false;
    match &view.control {
        Control::Range {
            stop,
            last,
            nudge,
            phase,
            ..
        } => {
            let track = if vision_draw::ENABLED {
                control_rect(place, 46.0, 472.0, 44.0)
            } else {
                control_rect(place, 60.0, 476.0, 52.0)
            };
            let (pressed, _) = hands.spot(ui, Spot::Track(index), track);
            refused |= pressed && !view.enabled;
            let dragged = ui.drag(&format!("{:?}", Spot::Track(index)));
            if let Some(point) = dragged.filter(|_| view.enabled) {
                let from = stop_x(0, *last);
                let t = (point.x - from) / (stop_x(*last, *last) - from);
                let next = (t.clamp(0.0, 1.0) * *last as f32).round() as u32;
                if next != *stop {
                    edit = Some(Edit::Stop(next));
                    touch = if pressed { Touch::Press } else { Touch::Step };
                }
            }
            for (spot, up, rect) in [
                (
                    Spot::Minus(index),
                    false,
                    if vision_draw::ENABLED {
                        control_rect(place, -4.0, 44.0, 44.0)
                    } else {
                        control_rect(place, -10.0, 58.0, 52.0)
                    },
                ),
                (
                    Spot::Plus(index),
                    true,
                    if vision_draw::ENABLED {
                        control_rect(place, PLUS_X - 24.0, PLUS_X + 24.0, 44.0)
                    } else {
                        control_rect(place, PLUS_X - 30.0, PLUS_X + 38.0, 52.0)
                    },
                ),
            ] {
                let (pressed, _) = hands.spot(ui, spot, rect);
                refused |= pressed && !view.enabled;
                if view.enabled && step_due(hands.state, index, up, pressed, ui.now()) {
                    // Onto round values: 73 Mbps goes to 75, not to 78.
                    let round = stop + phase;
                    let next = if up {
                        (round / nudge + 1) * nudge
                    } else {
                        round.saturating_sub(1) / nudge * nudge
                    };
                    let next = next.saturating_sub(*phase).min(*last);
                    if next != *stop {
                        edit = Some(Edit::Stop(next));
                        touch = if pressed { Touch::Press } else { Touch::Step };
                    }
                }
            }
        }
        Control::Options {
            names,
            selected,
            allowed,
        } => {
            for option in 0..names.len() {
                let rect = option_rect_for(Some(row), place, option, names.len());
                let rect = if view.cards.is_empty() {
                    rect.inset_xy(-4.0, -12.0)
                } else {
                    rect
                };
                let (pressed, _) = hands.spot(ui, Spot::Option(index, option), rect);
                if pressed && *selected != Some(option) {
                    let usable = view.enabled && allowed & (1_u16 << option.min(15)) != 0;
                    refused |= !usable;
                    edit = usable.then_some(Edit::Choice(option));
                }
            }
        }
        Control::Toggle { .. } => {
            let rect = toggle_hit_rect(place);
            let (pressed, _) = hands.spot(ui, Spot::Switch(index), rect);
            if pressed {
                refused |= !view.enabled;
                edit = view.enabled.then_some(Edit::Flip);
            }
        }
        Control::ToggleRange {
            range_enabled,
            stop,
            last,
            nudge,
            phase,
            ..
        } => {
            let sw_rect = toggle_range_switch_hit_rect(place);
            let (sw_pressed, _) = hands.spot(ui, Spot::Switch(index), sw_rect);
            if sw_pressed {
                refused |= !view.enabled;
                edit = view.enabled.then_some(Edit::Flip);
            }

            let track = if vision_draw::ENABLED {
                control_rect(place, 46.0, TOGGLE_RANGE_PLUS_X - 24.0, 44.0)
            } else {
                control_rect(place, 60.0, TOGGLE_RANGE_PLUS_X - 28.0, 52.0)
            };
            let (pressed, _) = hands.spot(ui, Spot::Track(index), track);
            refused |= pressed && !*range_enabled;
            let dragged = ui.drag(&format!("{:?}", Spot::Track(index)));
            if let Some(point) = dragged.filter(|_| *range_enabled) {
                let from = toggle_range_stop_x(0, *last);
                let t = (point.x - from) / (toggle_range_stop_x(*last, *last) - from);
                let next = (t.clamp(0.0, 1.0) * *last as f32).round() as u32;
                if next != *stop {
                    edit = Some(Edit::Stop(next));
                    touch = if pressed { Touch::Press } else { Touch::Step };
                }
            }
            for (spot, up, rect) in [
                (
                    Spot::Minus(index),
                    false,
                    if vision_draw::ENABLED {
                        control_rect(place, -4.0, 44.0, 44.0)
                    } else {
                        control_rect(place, -10.0, 58.0, 52.0)
                    },
                ),
                (
                    Spot::Plus(index),
                    true,
                    if vision_draw::ENABLED {
                        control_rect(
                            place,
                            TOGGLE_RANGE_PLUS_X - 24.0,
                            TOGGLE_RANGE_PLUS_X + 24.0,
                            44.0,
                        )
                    } else {
                        control_rect(
                            place,
                            TOGGLE_RANGE_PLUS_X - 30.0,
                            TOGGLE_RANGE_PLUS_X + 38.0,
                            52.0,
                        )
                    },
                ),
            ] {
                let (pressed, _) = hands.spot(ui, spot, rect);
                refused |= pressed && !*range_enabled;
                if *range_enabled && step_due(hands.state, index, up, pressed, ui.now()) {
                    let round = stop + phase;
                    let next = if up {
                        (round / nudge + 1) * nudge
                    } else {
                        round.saturating_sub(1) / nudge * nudge
                    };
                    let next = next.saturating_sub(*phase).min(*last);
                    if next != *stop {
                        edit = Some(Edit::Stop(next));
                        touch = if pressed { Touch::Press } else { Touch::Step };
                    }
                }
            }
        }
        Control::Action { done, .. } => {
            let rect = action_rect(place).inset_xy(-8.0, -12.0);
            let (pressed, clicked) = hands.spot(ui, Spot::Button(index), rect);
            if pressed {
                refused |= !view.enabled || *done;
                if view.enabled && !done {
                    hands.touch(Touch::Press);
                }
            }
            // On release: what it does cannot be undone.
            if clicked && view.enabled {
                edit = Some(Edit::Press);
            }
        }
        Control::Read { .. } | Control::Fact { .. } => {}
    }
    // What is left of the row, after its controls.
    hands.spot(ui, Spot::Row(index), row_rect(place));
    if refused {
        hands.touch(Touch::Refuse);
    }
    let Some(edit) = edit else {
        return;
    };
    let section = hands.state.section;
    let page = hands.state.page[section.index()];
    if let (RowId::BodyParts, Edit::Choice(part)) = (row, edit) {
        // A door, not a setting.
        hands.touch(Touch::Press);
        go_to(hands, model, section, Some((page, u8::try_from(part).ok())));
        return;
    }
    let part = hands.state.part;
    let back = rows::apply(model, hands.state, hands.actions, row, edit);
    if edit != Edit::Press {
        hands.touch(touch);
    }
    let Some(back) = back else {
        return;
    };
    let now = ui.now();
    match &mut hands.state.undo {
        // The same gesture: the value to go back to is the one it started from.
        Some(undo)
            if undo.row == row
                && matches!(edit, Edit::Stop(_))
                && matches!(undo.back, Back::Edit(Edit::Stop(_)))
                && now < undo.merge_until =>
        {
            undo.merge_until = now + MERGE_S;
        }
        undo => {
            *undo = Some(Undo {
                row,
                section,
                page,
                part,
                back,
                was: value_text(&view, edit, language),
                merge_until: now + MERGE_S,
            });
        }
    }
}

/// The value of a row in words.
fn value_text(view: &RowView, edit: Edit, language: Language) -> String {
    match &view.control {
        Control::Range { value, unit, .. } => format!("{value} {unit}").trim().to_owned(),
        Control::Options {
            names, selected, ..
        } => selected
            .and_then(|selected| names.get(selected))
            .cloned()
            .unwrap_or_default(),
        Control::Toggle { on } => {
            let text = if *on { TextId::ArpaOn } else { TextId::ArpaOff };
            language.mid_sentence(text.text(language))
        }
        Control::ToggleRange {
            on, value, unit, ..
        } => match edit {
            Edit::Flip => {
                let text = if *on { TextId::ArpaOn } else { TextId::ArpaOff };
                text.text(language).to_lowercase()
            }
            _ => format!("{value}{unit}"),
        },
        _ => String::new(),
    }
}

// --------------------------------------------------------------------- Draw

const NAME: f32 = 29.0;
const SUB: f32 = 21.0;
const VALUE: f32 = 37.0;
const PILL_TEXT: f32 = 23.0;
const BUTTON_TEXT: f32 = 25.0;

fn bold(size: f32, color: Color) -> TextStyle {
    TextStyle::new(size, Weight::Bold, color)
}

fn medium(size: f32, color: Color) -> TextStyle {
    TextStyle::new(size, Weight::Medium, color)
}

fn undo_style(skin: &Skin) -> TextStyle {
    bold(24.0, skin.ink)
}

pub(super) fn undo_rect(ui: &mut Ui<'_>, label: &str) -> Rect {
    let style = undo_style(&Appearance::Nacar.skin());
    let width = (ui.measure(style, label) + 60.0).clamp(150.0, 470.0);
    if vision_draw::ENABLED {
        Rect::new(
            vision_draw::CONTENT_RIGHT - width,
            ORIGIN.y + FOOT_Y - 22.0,
            width,
            44.0,
        )
    } else {
        area(END_X - width, FOOT_Y - 30.0, END_X, FOOT_Y + 30.0)
    }
}

/// Draws `text` in `rect`, a little smaller if it has to.
fn fitted(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    mut style: TextStyle,
    rect: Rect,
    align: Align,
    text: &str,
) {
    let smallest = style.size * 0.72;
    while style.size > smallest && fonts.measure(style, text) > rect.w {
        style.size -= 1.0;
    }
    fonts.draw_in(canvas, style, rect, align, text);
}

/// A label that is dark where `liquid` is under it and light elsewhere.
#[allow(clippy::too_many_arguments)]
fn over_liquid(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    skin: &Skin,
    style: TextStyle,
    rect: Rect,
    align: Align,
    text: &str,
    liquid: Rect,
) {
    let clip = canvas.clip();
    let left = Rect::new(clip.x, clip.y, (liquid.x - clip.x).max(0.0), clip.h);
    let right = Rect::new(
        liquid.right(),
        clip.y,
        (clip.right() - liquid.right()).max(0.0),
        clip.h,
    );
    let dark = TextStyle {
        color: skin.ink_dark,
        ..style
    };
    for (part, style) in [
        (left, style),
        (right, style),
        (liquid.inset_xy(0.0, -2.0), dark),
    ] {
        let part = part.intersect(clip);
        if !part.is_empty() {
            canvas.set_clip(part);
            fitted(canvas, fonts, style, rect, align, text);
        }
    }
    canvas.set_clip(clip);
}

fn draw(ui: &mut Ui<'_>, scene: &Scene) {
    if vision_draw::ENABLED {
        vision_draw::draw(ui, scene);
        return;
    }
    let skin = scene.appearance.skin();
    ui.paint(|canvas, _| canvas.clear(Color::TRANSPARENT));
    draw_column(ui, scene, &skin);
    draw_header(ui, scene, &skin);
    if let Some(page) = &scene.takeover {
        pages::draw(ui, scene, &skin, page);
    } else {
        for index in 0..scene.rows.len() {
            draw_thread(ui, scene, &skin, index);
        }
        for index in 0..scene.rows.len() {
            draw_row(ui, scene, &skin, index);
        }
        draw_foot(ui, scene, &skin);
    }
    draw_legend(ui, scene, &skin);
    if let Some(card) = &scene.card {
        alarm::draw(ui, scene, &skin, card);
    }
}

/// Spring of a bubble that fills or grows.
const BUBBLE: SpringParams = SpringParams::new(2.4, 0.62);
/// Spring of a drop or a knob.
const DROP: SpringParams = SpringParams::new(2.9, 0.66);
/// Calm Apple spring for visionOS settings sliders and switches.
const VISION_DROP: SpringParams = SpringParams::new(4.8, 0.95);

fn draw_column(ui: &mut Ui<'_>, scene: &Scene, skin: &Skin) {
    for (index, section) in Section::ALL.into_iter().enumerate() {
        let cell = bubble_paint(index);
        let target = |on: bool| if on { 100.0 } else { 0.0 };
        let active = section == scene.section;
        let hot = scene.hover == Some(Spot::Section(index));
        let (fill, _) = ui.glide(&format!("fill{index}"), BUBBLE, target(active), cell);
        let (grow, _) = ui.glide(&format!("grow{index}"), BUBBLE, target(hot), cell);
        if !ui.shows(cell) {
            continue;
        }
        let (fill, grow) = (fill / 100.0, grow / 100.0);
        let center = bubble_center(index);
        let radius = BUBBLE_R + (BUBBLE_ACTIVE_R - BUBBLE_R) * fill + 3.0 * grow * (1.0 - fill);
        let name = section.name().text(scene.language);
        ui.paint(|canvas, fonts| {
            let style = bold(21.0, skin.ink);
            let rect = Rect::new(center.x - 64.0, center.y + 43.0, 128.0, 24.0);
            let width = fonts.measure(style, name).min(rect.w);
            let shade = Rect::new(
                center.x - width * 0.5 - 8.0,
                rect.y - 1.0,
                width + 16.0,
                26.0,
            );
            art::name_shade(canvas, skin, shade);
            art::bubble(
                canvas,
                skin,
                center,
                radius,
                fill,
                grow.clamp(0.0, 1.0).max(if active { 0.4 } else { 0.0 }),
            );
            let ink = art::bubble_ink(skin, fill);
            draw_icon(canvas, section.icon(), center, radius * 0.92, ink);
            fitted(canvas, fonts, style, rect, Align::Center, name);
            if let Some(warn) = scene.badges[index] {
                let at = Point::new(center.x + radius * 0.74, center.y - radius * 0.74);
                art::badge(canvas, skin, at, warn);
            }
        });
    }
}

fn draw_header(ui: &mut Ui<'_>, scene: &Scene, skin: &Skin) {
    let count = scene.pages.len();
    let mut liquid = None;
    if count > 1 {
        let target = tab_rect(scene.page, count);
        // A key per theme: another theme's page starts at rest.
        let key = format!("tab{:?}{count}", scene.section);
        let (x, speed) = ui.glide(&key, SpringParams::FLOW, target.x, HEADER);
        let stretch = (speed.abs() / 5000.0).min(0.35) * target.w;
        liquid = Some(Rect::new(
            x - stretch * 0.5,
            target.y,
            target.w + stretch,
            target.h,
        ));
    }
    if !ui.shows(HEADER) {
        return;
    }
    let hot = |spot| if scene.hover == Some(spot) { 1.0 } else { 0.0 };
    ui.paint(|canvas, fonts| {
        let title = area(TEXT_X, HEADER_Y - 30.0, TABS_X - 14.0, HEADER_Y + 30.0);
        let name = scene.section.name().text(scene.language);
        fitted(
            canvas,
            fonts,
            bold(38.0, skin.ink),
            title,
            Align::Start,
            name,
        );
        for index in 0..count {
            let rect = tab_rect(index, count);
            art::pill(canvas, skin, rect, hot(Spot::Page(index)), true);
        }
        if let Some(liquid) = liquid {
            art::liquid(canvas, skin, liquid, true);
            for (index, name) in scene.pages.iter().enumerate() {
                let rect = tab_rect(index, count).inset_xy(10.0, 0.0);
                let text = name.text(scene.language);
                over_liquid(
                    canvas,
                    fonts,
                    skin,
                    bold(PILL_TEXT, skin.ink),
                    rect,
                    Align::Center,
                    text,
                    liquid,
                );
            }
        }
        let close = close_center();
        art::round_button(
            canvas,
            skin,
            close,
            CLOSE_R,
            Icon::Close,
            hot(Spot::Close),
            true,
        );
        // The state of the stream; next to many pages, only what is wrong.
        let mut right = close.x - CLOSE_R - 22.0;
        let from = if count > 1 {
            tab_rect(count - 1, count).right() + 24.0
        } else {
            ORIGIN.x + TABS_X
        };
        let styled = |index: usize, warn: bool| {
            let color = if warn { skin.warn } else { skin.ink };
            if index == 0 {
                bold(PILL_TEXT, color)
            } else {
                medium(PILL_TEXT, color)
            }
        };
        let widths: Vec<f32> = scene
            .status
            .iter()
            .enumerate()
            .map(|(index, (text, warn))| fonts.measure(styled(index, *warn), text) + 22.0)
            .collect();
        let all = widths.iter().sum::<f32>() - 22.0 <= right - from;
        for (index, (text, warn)) in scene.status.iter().enumerate().rev() {
            let width = widths[index] - 22.0;
            if !(all || *warn && width <= right - from) {
                continue;
            }
            let rect = Rect::new(right - width, ORIGIN.y + HEADER_Y - 20.0, width, 40.0);
            fonts.draw_in(canvas, styled(index, *warn), rect, Align::End, text);
            right -= widths[index];
        }
    });
}

/// Where the thread of a row ends: at its selector.
fn thread_end(view: &RowView) -> f32 {
    match &view.control {
        Control::Read { .. } => CONTROL_X - 14.0,
        Control::Fact { .. } => CONTROL_X + 40.0,
        _ => CONTROL_X - 2.0,
    }
}

fn draw_thread(ui: &mut Ui<'_>, scene: &Scene, skin: &Skin, index: usize) {
    let place = scene.places[index];
    if !ui.shows(FAN) && !ui.shows(row_rect(place)) {
        return;
    }
    let bubble = bubble_center(scene.section.index());
    let spread = (index as f32 - (scene.rows.len() as f32 - 1.0) * 0.5) * 6.0;
    let from = Point::new(ORIGIN.x + FAN_X, bubble.y + spread);
    let focus = if index == scene.focus { 1.0 } else { 0.0 };
    let end = thread_end(&scene.rows[index]);
    ui.paint(|canvas, _| {
        art::thread(
            canvas,
            skin,
            from,
            ORIGIN.x + TEXT_X - 8.0,
            ORIGIN.x + end,
            ORIGIN.y + place.y,
            focus,
        );
    });
}

/// Where the moving part of a selector is.
pub(super) enum Motion {
    None,
    Drop {
        x: f32,
        stretch: f32,
    },
    Liquid(Rect),
    Knob {
        x: f32,
        fill: f32,
        stretch: f32,
    },
    ToggleRange {
        drop_x: f32,
        drop_stretch: f32,
        knob_x: f32,
        knob_fill: f32,
        knob_stretch: f32,
    },
    Front(f32),
}

/// Moves the selector of a row and says where it is. Runs in both passes.
pub(super) fn motion(ui: &mut Ui<'_>, place: Place, view: &RowView) -> Motion {
    let drop_params = if vision_draw::ENABLED {
        VISION_DROP
    } else {
        DROP
    };
    let key = |part: &str| format!("{part}{:?}", view.id);
    match &view.control {
        Control::Range { stop, last, .. } => {
            let region = control_rect(place, -12.0, 560.0, 60.0);
            let (x, speed) = ui.glide(&key("drop"), drop_params, stop_x(*stop, *last), region);
            Motion::Drop {
                x: x.clamp(stop_x(0, *last) - 12.0, stop_x(*last, *last) + 12.0),
                stretch: (speed.abs() / 2600.0).min(0.35),
            }
        }
        Control::Options {
            names, selected, ..
        } => {
            if vision_draw::ENABLED {
                return Motion::None;
            }
            let Some(selected) = selected.filter(|selected| *selected < names.len()) else {
                return Motion::None;
            };
            let target = option_rect(place, selected, names.len());
            let region = control_rect(place, -12.0, 716.0, 44.0);
            let (x, speed) = ui.glide(&key("pick"), SpringParams::FLOW, target.x, region);
            // It stretches towards where it goes and thins as it does.
            let stretch = (speed.abs() / 4200.0).min(0.5);
            let thin = stretch * 14.0;
            Motion::Liquid(Rect::new(
                x - stretch * target.w * 0.5,
                target.y + thin,
                target.w * (1.0 + stretch),
                target.h - thin * 2.0,
            ))
        }
        Control::Toggle { on } => {
            let region = if vision_draw::ENABLED {
                row_rect(place)
            } else {
                control_rect(place, -8.0, art::TOGGLE + 8.0, 40.0)
            };
            let (from, to) = (art::TOGGLE_END, art::TOGGLE - art::TOGGLE_END);
            let target = if *on { to } else { from };
            let (x, speed) = ui.glide(&key("knob"), drop_params, target, region);
            let x = x.clamp(from - 4.0, to + 4.0);
            Motion::Knob {
                x,
                fill: ((x - from) / (to - from)).clamp(0.0, 1.0),
                stretch: (speed.abs() / 1800.0).min(0.3),
            }
        }
        Control::ToggleRange { on, stop, last, .. } => {
            let region = row_rect(place);
            let (drop_x, drop_speed) = ui.glide(
                &key("drop"),
                drop_params,
                toggle_range_stop_x(*stop, *last),
                region,
            );
            let (from, to) = (art::TOGGLE_END, art::TOGGLE - art::TOGGLE_END);
            let target = if *on { to } else { from };
            let (knob_x, knob_speed) = ui.glide(&key("knob"), drop_params, target, region);
            let knob_x = knob_x.clamp(from - 4.0, to + 4.0);
            Motion::ToggleRange {
                drop_x: drop_x.clamp(
                    toggle_range_stop_x(0, *last) - 12.0,
                    toggle_range_stop_x(*last, *last) + 12.0,
                ),
                drop_stretch: (drop_speed.abs() / 2600.0).min(0.35),
                knob_x,
                knob_fill: ((knob_x - from) / (to - from)).clamp(0.0, 1.0),
                knob_stretch: (knob_speed.abs() / 1800.0).min(0.3),
            }
        }
        Control::Action { progress, done, .. } => {
            let region = if vision_draw::ENABLED {
                row_rect(place)
            } else {
                control_rect(place, -8.0, ACTION_W + 8.0, 40.0)
            };
            let target = if *done { 1.0 } else { progress.unwrap_or(0.0) };
            let slow = SpringParams::new(0.9, 1.0);
            let (x, _) = ui.glide(&key("front"), slow, target * ACTION_W, region);
            Motion::Front(x)
        }
        Control::Read { .. } | Control::Fact { .. } => Motion::None,
    }
}

fn draw_row(ui: &mut Ui<'_>, scene: &Scene, skin: &Skin, index: usize) {
    let place = scene.places[index];
    let view = &scene.rows[index];
    let motion = motion(ui, place, view);
    let rect = row_rect(place);
    if !ui.shows(rect) {
        return;
    }
    let y = ORIGIN.y + place.y;
    let hot = |spot| if scene.hover == Some(spot) { 1.0 } else { 0.0 };
    let ink = if view.enabled {
        skin.ink
    } else {
        skin.ink.with_alpha(175)
    };
    let warn = skin.warn.with_alpha(ink.a.max(200));
    ui.paint(|canvas, fonts| {
        let name = area(TEXT_X, place.y - 44.0, CONTROL_X - 28.0, place.y - 6.0);
        fitted(
            canvas,
            fonts,
            bold(NAME, ink),
            name,
            Align::Start,
            &view.name,
        );
        let sub = area(TEXT_X, place.y + 8.0, CONTROL_X - 28.0, place.y + 38.0);
        let sub_ink = if view.sub_warn { warn } else { ink };
        fitted(
            canvas,
            fonts,
            medium(SUB, sub_ink),
            sub,
            Align::Start,
            &view.sub,
        );

        match &view.control {
            Control::Range {
                last,
                usual,
                value,
                unit,
                ..
            } => {
                let held = scene.down == Some(Spot::Track(index));
                if let Motion::Drop { x, stretch } = motion {
                    art::range(
                        canvas,
                        skin,
                        y,
                        &art::RangeLook {
                            from: stop_x(0, *last),
                            to: stop_x(*last, *last),
                            x,
                            usual: usual.map(|usual| stop_x(usual, *last)),
                            stretch,
                            focus: if index == scene.focus { 1.0 } else { 0.0 },
                            held,
                            enabled: view.enabled,
                        },
                    );
                }
                for (spot, x, icon) in [
                    (Spot::Minus(index), art::STEP, Icon::Minus),
                    (Spot::Plus(index), PLUS_X, Icon::Plus),
                ] {
                    let center = Point::new(ORIGIN.x + CONTROL_X + x, y);
                    let hot = hot(spot);
                    art::round_button(canvas, skin, center, art::STEP, icon, hot, view.enabled);
                }
                figure(canvas, fonts, skin, y, value, unit, ink);
            }
            Control::Options { names, allowed, .. } => {
                let usable = |option: usize| view.enabled && allowed & (1 << option.min(15)) != 0;
                for option in 0..names.len() {
                    let rect = option_rect(place, option, names.len());
                    let spot = Spot::Option(index, option);
                    let chosen = matches!(&motion, Motion::Liquid(l) if (l.x - rect.x).abs() < 1.0);
                    art::pill(canvas, skin, rect, hot(spot), usable(option) || chosen);
                }
                let liquid = match motion {
                    Motion::Liquid(liquid) => {
                        art::liquid(canvas, skin, liquid, view.enabled);
                        liquid
                    }
                    _ => Rect::new(0.0, 0.0, 0.0, 0.0),
                };
                for (option, text) in names.iter().enumerate() {
                    let rect = option_rect(place, option, names.len());
                    let color = if usable(option) {
                        skin.ink
                    } else {
                        skin.ink.with_alpha(165)
                    };
                    over_liquid(
                        canvas,
                        fonts,
                        skin,
                        bold(PILL_TEXT, color),
                        rect.inset_xy(9.0, 0.0),
                        Align::Center,
                        text,
                        liquid,
                    );
                }
            }
            Control::Toggle { on } => {
                let rect = control_rect(place, 0.0, art::TOGGLE, art::PILL * 0.5);
                if let Motion::Knob { x, fill, stretch } = motion {
                    let hot = hot(Spot::Switch(index));
                    art::toggle(canvas, skin, rect, x, fill, stretch, hot, view.enabled);
                }
                let word = if *on { TextId::ArpaOn } else { TextId::ArpaOff };
                let rect = control_rect(place, art::TOGGLE + 20.0, 400.0, 30.0);
                let word = word.text(scene.language);
                fonts.draw_in(canvas, medium(BUTTON_TEXT, ink), rect, Align::Start, word);
            }
            Control::ToggleRange {
                range_enabled,
                last,
                usual,
                value,
                unit,
                ..
            } => {
                let held = scene.down == Some(Spot::Track(index));
                if let Motion::ToggleRange {
                    drop_x,
                    drop_stretch,
                    knob_x,
                    knob_fill,
                    knob_stretch,
                } = motion
                {
                    art::range(
                        canvas,
                        skin,
                        y,
                        &art::RangeLook {
                            from: toggle_range_stop_x(0, *last),
                            to: toggle_range_stop_x(*last, *last),
                            x: drop_x,
                            usual: usual.map(|u| toggle_range_stop_x(u, *last)),
                            stretch: drop_stretch,
                            focus: if index == scene.focus { 1.0 } else { 0.0 },
                            held,
                            enabled: *range_enabled,
                        },
                    );
                    let sw_rect = control_rect(
                        place,
                        (END_X - CONTROL_X) - art::TOGGLE,
                        END_X - CONTROL_X,
                        art::PILL * 0.5,
                    );
                    art::toggle(
                        canvas,
                        skin,
                        sw_rect,
                        knob_x,
                        knob_fill,
                        knob_stretch,
                        hot(Spot::Switch(index)),
                        view.enabled,
                    );
                }
                for (spot, x, icon) in [
                    (Spot::Minus(index), art::STEP, Icon::Minus),
                    (Spot::Plus(index), TOGGLE_RANGE_PLUS_X, Icon::Plus),
                ] {
                    let center = Point::new(ORIGIN.x + CONTROL_X + x, y);
                    art::round_button(
                        canvas,
                        skin,
                        center,
                        art::STEP,
                        icon,
                        hot(spot),
                        *range_enabled,
                    );
                }
                let val_ink = if *range_enabled {
                    skin.ink
                } else {
                    skin.ink.with_alpha(120)
                };
                let val_rect = Rect::new(
                    ORIGIN.x + CONTROL_X + TOGGLE_RANGE_PLUS_X + art::STEP + 6.0,
                    y - 20.0,
                    TOGGLE_RANGE_VALUE_END - (TOGGLE_RANGE_PLUS_X + art::STEP + 6.0),
                    40.0,
                );
                fonts.draw_in(
                    canvas,
                    bold(24.0, val_ink).tabular(),
                    val_rect,
                    Align::End,
                    &format!("{value}{unit}"),
                );
            }
            Control::Action { label, .. } => {
                let rect = control_rect(place, 0.0, ACTION_W, art::PILL * 0.5);
                let hot = 0.35 + 0.65 * hot(Spot::Button(index));
                art::pill(canvas, skin, rect, hot, view.enabled);
                let front = match motion {
                    Motion::Front(front) => front,
                    _ => 0.0,
                };
                let liquid = Rect::new(rect.x, rect.y, front.clamp(0.0, rect.w), rect.h);
                if front > 0.5 {
                    art::liquid_up_to(canvas, skin, rect, liquid.right() + 1.0, view.enabled);
                }
                over_liquid(
                    canvas,
                    fonts,
                    skin,
                    bold(BUTTON_TEXT, ink),
                    rect.inset_xy(12.0, 0.0),
                    Align::Center,
                    label,
                    liquid,
                );
            }
            Control::Read {
                value,
                unit,
                bad,
                samples,
                limit,
                below,
            } => {
                let rect = control_rect(place, 0.0, HISTORY_W, 40.0);
                art::history(canvas, skin, rect, samples, *limit, *below);
                let color = if *bad { skin.warn } else { ink };
                figure(canvas, fonts, skin, y, value, unit, color);
            }
            Control::Fact { value, warn: bad } => {
                let rect = control_rect(place, 60.0, END_X - CONTROL_X, 30.0);
                let color = if *bad { warn } else { ink };
                fitted(canvas, fonts, bold(27.0, color), rect, Align::Start, value);
            }
        }
    });
}

/// The value of a row, at the right, with its unit smaller.
fn figure(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    skin: &Skin,
    y: f32,
    value: &str,
    unit: &str,
    color: Color,
) {
    let mut right = ORIGIN.x + END_X;
    let mut style = bold(VALUE, color).tabular();
    let small = medium(
        VALUE * 0.56,
        if color == skin.warn { color } else { skin.ink },
    );
    // Room between the `+` and the edge.
    let room = END_X - (CONTROL_X + PLUS_X + art::STEP + 12.0);
    let unit_width = if unit.is_empty() {
        0.0
    } else {
        fonts.measure(small, unit) + 7.0
    };
    while style.size > 22.0 && fonts.measure(style, value) + unit_width > room {
        style.size -= 1.0;
    }
    let baseline = y + fonts.line_metrics(style).cap_height * 0.5;
    if !unit.is_empty() {
        let width = fonts.measure(small, unit);
        fonts.draw(canvas, small, right - width, baseline, unit);
        right -= unit_width;
    }
    let width = fonts.measure(style, value);
    fonts.draw(canvas, style, right - width, baseline, value);
}

fn draw_foot(ui: &mut Ui<'_>, scene: &Scene, skin: &Skin) {
    if !ui.shows(FOOT) {
        return;
    }
    let undo = scene
        .undo
        .as_ref()
        .map(|label| (undo_rect(ui, label), label));
    let hot = if scene.hover == Some(Spot::Undo) {
        1.0
    } else {
        0.0
    };
    ui.paint(|canvas, fonts| {
        let end = undo
            .as_ref()
            .map_or(ORIGIN.x + END_X, |(rect, _)| rect.x - 34.0);
        let left = ORIGIN.x + TEXT_X;
        let (note, warn) = &scene.note;
        let mut style = medium(25.0, if *warn { skin.warn } else { skin.ink });
        let mut lines = fonts.wrap(style, note, end - left);
        while lines.len() > 2 && style.size > 20.0 {
            style.size -= 1.0;
            lines = fonts.wrap(style, note, end - left);
        }
        let pitch = style.size * 1.28;
        let top = ORIGIN.y + FOOT_Y - pitch * lines.len() as f32 * 0.5;
        for (index, line) in lines.iter().enumerate() {
            let rect = Rect::new(left, top + pitch * index as f32, end - left, pitch);
            fonts.draw_in(canvas, style, rect, Align::Start, line);
        }
        if let Some((rect, label)) = &undo {
            art::pill(canvas, skin, *rect, 0.3 + 0.7 * hot, true);
            let text = rect.inset_xy(28.0, 0.0);
            fitted(canvas, fonts, undo_style(skin), text, Align::Center, label);
        }
    });
}

/// The buttons that work without pointing.
fn draw_legend(ui: &mut Ui<'_>, scene: &Scene, skin: &Skin) {
    let rect = area(TEXT_X - 10.0, 388.0, 686.0, 438.0);
    if !ui.shows(rect) {
        return;
    }
    let tr = |id: TextId| id.text(scene.language);
    let items = [
        (tr(TextId::ArpaKeyTrigger), tr(TextId::ArpaLegendPress)),
        ("A", tr(TextId::ArpaLegendUndo)),
        (tr(TextId::ArpaKeyStick), tr(TextId::ArpaLegendColor)),
        ("B", tr(TextId::ArpaLegendClose)),
    ];
    ui.paint(|canvas, fonts| {
        let mut x = ORIGIN.x + TEXT_X;
        let y = ORIGIN.y + LEGEND_Y;
        let key_style = bold(18.0, skin.ink);
        let word_style = medium(20.0, skin.ink);
        for (key, word) in items {
            let width = (fonts.measure(key_style, key) + 20.0).max(30.0);
            let rect = Rect::new(x, y - 15.0, width, 30.0);
            canvas.stroke_rounded_rect(rect, 15.0, 1.8, skin.ink.with_alpha(190));
            fonts.draw_in(canvas, key_style, rect, Align::Center, key);
            x += width + 9.0;
            let width = fonts.measure(word_style, word);
            let rect = Rect::new(x, y - 15.0, width + 2.0, 30.0);
            fonts.draw_in(canvas, word_style, rect, Align::Start, word);
            x += width + 26.0;
        }
    });
}

/// Where the `−` of a row is on the panel.
#[cfg(test)]
pub(crate) fn minus_of_row(row: usize) -> Point {
    at(CONTROL_X + art::STEP, row_y(row))
}

/// Center of the action button on a row.
#[cfg(test)]
pub(crate) fn action_of_row(row: usize) -> Point {
    action_rect(Place::row(row)).center()
}

/// Center of option `index` (out of `count`) on `row`.
#[cfg(test)]
pub(crate) fn option_of_row(row: usize, index: usize, count: usize) -> Point {
    option_rect(Place::row(row), index, count).center()
}

/// The tab of the sleep page, in Settings.
#[cfg(test)]
pub(crate) fn sleep_page() -> Point {
    tab_rect(2, 6).center()
}

#[cfg(test)]
mod tests;

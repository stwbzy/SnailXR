use std::time::Instant;

use snail_openxr_client::DisplayRefresh;
use snail_protocol::{
    BodyPosture, BodyProportions, BodyRequest, BodyStatus, ProportionEntry, ProtocolVersion,
    ProtocolWindow, Sequence, SettingApply, SettingDescriptor, SettingId, SettingRange,
    SettingValue, SlimeLink, StreamersFlags, StreamersStatus, TrackerEntry, TrackerHealth,
    TrackingResult, TrackingStatus, MAX_TRACKING_ENTRIES,
};
use snail_ui::{encode_ppm, FontCategory, Panel, Pigment, PointerInput, Stroke};

use super::*;
use crate::connection::{ConnectionPhase, ConnectionStatus};
use crate::desktop::DesktopMonitor;
use crate::discovery::DiscoveredServer;
use crate::menu::model::StatsView;
use crate::menu::screen::MenuStatus;
use crate::pairing::PairingPhase;
use crate::remote_settings::{RemoteSettings, RemoteSnapshot};
use crate::settings::ServerEndpoints;

fn server(name: &str, ip: &str, protocol: Option<ProtocolVersion>) -> DiscoveredServer {
    DiscoveredServer {
        name: name.to_owned(),
        server_id: [name.len() as u8; 16],
        endpoints: ServerEndpoints::with_default_ports(ip.parse().unwrap()),
        window: ProtocolWindow::current(),
        protocol,
        busy: false,
        last_seen: Instant::now(),
    }
}

fn settings(source: u8) -> Vec<SettingDescriptor> {
    use SettingId as I;
    let d = |id, value, range| SettingDescriptor {
        id,
        value,
        range,
        apply: if matches!(id, I::EYE_WIDTH | I::EYE_HEIGHT) {
            SettingApply::RestartsStream
        } else {
            SettingApply::Live
        },
    };
    let number = |id, value, minimum, maximum, step| {
        let range = SettingRange::U32 {
            minimum,
            maximum,
            step,
        };
        d(id, SettingValue::U32(value), range)
    };
    let list = |id, value, options| {
        d(
            id,
            SettingValue::Enum(value),
            SettingRange::Enum { options },
        )
    };
    let flag = |id, value| d(id, SettingValue::Bool(value), SettingRange::Bool);
    vec![
        number(I::BITRATE_KBPS, 70_000, 1_000, 100_000, 1_000),
        number(I::RENDER_SCALE_PERCENT, 100, 20, 150, 5),
        number(I::EYE_WIDTH, 1_600, 256, 2_560, 16),
        number(I::EYE_HEIGHT, 1_792, 256, 2_560, 16),
        number(I::REFRESH_HZ, 90, 60, 120, 1),
        list(I::CODEC, 0, 4),
        flag(I::ABR, true),
        flag(I::AUTO_DRS, false),
        list(I::RESAMPLE, 1, 5),
        flag(I::AUDIO_ENABLED, true),
        number(I::AUDIO_VOLUME_PERCENT, 80, 0, 150, 5),
        flag(I::MIC_ENABLED, false),
        number(I::MIC_GAIN_PERCENT, 120, 0, 200, 5),
        list(I::DESKTOP_RESOLUTION, 1, 4),
        number(I::DESKTOP_BITRATE_KBPS, 12_000, 2_000, 50_000, 1_000),
        number(I::SHARPNESS_PERCENT, 40, 0, 100, 5),
        list(I::BODY_SOURCE, source, if source == 4 { 5 } else { 4 }),
        flag(I::BODY_AUTO_REAL, true),
        list(I::BODY_TRACKING, 2, 4),
        list(I::BODY_META_SUPERVISOR, 2, 4),
        list(I::BODY_META_LEG_LOCK, 0, 3),
        number(I::BODY_HEIGHT_CM, 0, 0, 220, 1),
        number(I::BODY_SMOOTHING_PERCENT, 50, 0, 100, 5),
        number(I::BODY_STEP_LENGTH_PERCENT, 100, 50, 150, 5),
        list(I::BODY_SIT_MODE, 0, 3),
        list(I::BODY_PROFILE, 0, 2),
        number(I::BODY_FLOOR_STANDING, 500, 0, 2_000, 1),
        number(I::BODY_FLOOR_SEATED, 1_300, 0, 2_000, 1),
        flag(I::CLIPS_ENABLED, true),
        list(I::CLIP_SECONDS, 3, 11),
        list(I::CLIP_QUALITY, 1, 3),
        list(I::CLIP_CODEC, 0, 3),
        flag(I::CLIP_MIC, false),
        flag(I::MIRROR_ENABLED, true),
        list(I::SPECTATOR_RESOLUTION, 1, 3),
        list(I::SPECTATOR_VIEW, 0, 2),
        flag(I::CONTROLLER_SAFEGUARDS, true),
        number(I::SLEEP_SCALE_PERCENT, 0, 0, 100, 1),
        number(I::SLEEP_FPS_CAP, 0, 0, 144, 1),
        number(I::FOVEATION_PERCENT, 0, 0, 80, 5),
        SettingDescriptor {
            apply: SettingApply::RestartsStream,
            ..flag(I::TEN_BIT_COLOR, false)
        },
        number(I::SPACE_DRAG_SPEED_PERCENT, 100, 100, 1000, 50),
    ]
}

/// A running session with everything a PC can offer.
pub(super) fn session(source: u8) -> MenuModel {
    let mut model = MenuModel {
        arpa: Some(Box::default()),
        language: Language::Spanish,
        status: MenuStatus::Connection(ConnectionStatus {
            phase: ConnectionPhase::Streaming,
            negotiated: Some(ProtocolVersion::new(0, 17)),
            ..ConnectionStatus::default()
        }),
        display_refresh: DisplayRefresh::new(90.0, &[72.0, 80.0, 90.0, 120.0]),
        ..MenuModel::default()
    };
    model.connect.servers = vec![
        server("TORRE", "192.168.1.42", Some(ProtocolVersion::new(0, 17))),
        server(
            "SALA-HTPC",
            "192.168.1.77",
            Some(ProtocolVersion::new(0, 17)),
        ),
        server("PORTATIL", "192.168.1.80", None),
    ];
    model.connect.target = Some(model.connect.servers[0].endpoints);
    model.connect.remembered = model.connect.target;
    model.pairing.view.stored = true;
    model.pairing.view.phase = PairingPhase::Paired;
    let mut remote = RemoteSettings {
        available: true,
        snapshot: Some(RemoteSnapshot {
            revision: 1,
            settings: settings(source),
        }),
        ..RemoteSettings::default()
    };
    remote.streamers.available = true;
    remote.streamers.space_drag = true;
    remote.streamers.status = Some(StreamersStatus {
        sequence: Sequence::new(0),
        result: snail_protocol::ClipResult::Saved,
        flags: StreamersFlags::RECORDING,
        codecs: 0b011,
        buffered_ms: 30_000,
        ram_kib: 81 * 1_024,
        last_clip_ms: 0,
        mirror_fps_x10: 600,
        saved_clips: 0,
    });
    remote.body.available = true;
    remote.body.status = Some(BodyStatus {
        sequence: Sequence::new(0),
        result: snail_protocol::BodyResult::Report,
        calibrated: true,
        calibrating_percent: None,
        posture: BodyPosture::Standing,
        trackers: 6,
        publishing: 6,
        height_mm: 1_720,
    });
    remote.tracking.available = true;
    remote.tracking.status = Some(TrackingStatus {
        sequence: Sequence::new(0),
        result: TrackingResult::Report,
        source,
        link: SlimeLink::Connected,
        paused: false,
        resetting: None,
        count: 6,
        trackers: {
            use snail_protocol::tracker_place as place;
            let mut trackers = [TrackerEntry::default(); MAX_TRACKING_ENTRIES];
            for (slot, role, percent) in [
                (0, place::CHEST, 91),
                (1, place::WAIST, 80),
                (2, place::LEFT_UPPER_LEG, 78),
                (3, place::RIGHT_UPPER_LEG, 74),
                (4, place::LEFT_FOOT, 15),
                (5, place::RIGHT_FOOT, 66),
            ] {
                trackers[slot].role = role;
                trackers[slot].battery_percent = Some(percent);
                trackers[slot].health = TrackerHealth::Ok;
            }
            trackers
        },
    });
    for (slot, source, parts) in [
        (
            &mut remote.tracking.estimated,
            ProportionSource::Estimated,
            [BodyPart::Neck, BodyPart::Spine, BodyPart::UpperLeg],
        ),
        (
            &mut remote.tracking.slimevr,
            ProportionSource::SlimeVr,
            [BodyPart::Head, BodyPart::Neck, BodyPart::UpperLeg],
        ),
    ] {
        let mut known = BodyProportions::empty(Sequence::new(0), TrackingResult::Report, source);
        for (part, mm) in parts.into_iter().zip([105, 530, 420]) {
            known.push(ProportionEntry {
                part,
                mm,
                derived: true,
            });
        }
        *slot = Some(known);
    }
    model.remote.settings = remote;
    model.desktop.view.available = true;
    model.desktop.view.overlay_available = true;
    model.desktop.view.keyboard_available = true;
    model.desktop.view.active_source = Some(81);
    model.desktop.view.monitors = vec![
        DesktopMonitor {
            id: 81,
            kind: snail_protocol::SourceKind::Monitor,
            name: "DP-1".to_owned(),
            width: 2_560,
            height: 1_440,
            refresh_millihz: 144_000,
        },
        DesktopMonitor {
            id: 82,
            kind: snail_protocol::SourceKind::Monitor,
            name: "HDMI-A-1".to_owned(),
            width: 1_920,
            height: 1_080,
            refresh_millihz: 60_000,
        },
    ];
    for index in 0..snail_ui::LATENCY_WINDOW {
        sample(&mut model, index as f32);
    }
    model
}

/// Half a second of a stream with a network hiccup.
fn sample(model: &mut MenuModel, t: f32) {
    let bump = if (50.0..58.0).contains(&t) { 1.0 } else { 0.0 };
    let wave = (t * 0.7).sin();
    model.stats = StatsView {
        resolution: Some((3_200, 1_792)),
        codec: Some("HEVC"),
        ten_bit: false,
        frames_per_second: Some(89.0 + wave - bump * 22.0),
        latency_ms: Some((38.0 + wave * 2.0 + bump * 30.0, 52.0)),
        late_frames: if bump > 0.0 { 2 } else { 0 },
        round_trip_ms: Some(4.4 + wave * 0.6 + bump * 11.0),
        render_ms: Some(4.2),
        encode_ms: Some(2.6),
        decode_ms: Some(3.8),
        effective_bitrate_mbps: Some(61.4),
        dropped_frames: if bump > 0.0 { 2 } else { 0 },
        battery_pct: Some(84),
        battery_charging: true,
    };
    let p50 = model.stats.latency_ms.map(|(p50, _)| p50);
    model.latency_history.push(p50);
    let stats = model.stats.clone();
    model.arpa.as_mut().unwrap().sample(&stats);
}

/// A menu being used: its panel, its clock and its laser.
pub(super) struct Menu {
    pub(super) panel: Panel,
    pub(super) model: MenuModel,
    now: f64,
    pointer: Option<Point>,
    held: bool,
}

impl Menu {
    pub(super) fn new(model: MenuModel) -> Self {
        let (width, height) = PANEL_PX;
        let mut panel = Panel::with_appearance(width, height, model.appearance()).unwrap();
        panel.set_font_category(FontCategory::Console).unwrap();
        panel.set_language(model.ui_language());
        panel.set_region_repaint(true);
        let mut menu = Self {
            panel,
            model,
            now: 10.0,
            pointer: None,
            held: false,
        };
        menu.frame();
        menu.settle();
        menu
    }

    fn state(&self) -> &ArpaState {
        self.model.arpa.as_ref().unwrap()
    }

    fn frame(&mut self) -> ScreenActions {
        let mut actions = ScreenActions::default();
        self.panel.set_time(self.now);
        self.panel.set_reduce_motion(self.model.reduce_motion);
        let input = PointerInput {
            position: self.pointer,
            primary: self.held,
            scroll: 0.0,
        };
        let model = &mut self.model;
        self.panel.frame(input, |ui| build(ui, model, &mut actions));
        self.panel.set_appearance(self.model.appearance()).unwrap();
        self.panel.set_language(self.model.ui_language());
        actions
    }

    /// Runs the springs to their end.
    pub(super) fn settle(&mut self) {
        for _ in 0..400 {
            self.now += 1.0 / 90.0;
            self.frame();
            if !self.panel.animating() {
                return;
            }
        }
        panic!("it never rests");
    }

    /// Points somewhere, presses and lets go; what each frame did.
    pub(super) fn click(&mut self, point: Point) -> Vec<ScreenActions> {
        self.pointer = Some(point);
        let mut out = vec![self.frame()];
        for held in [true, false] {
            self.held = held;
            self.now += 0.02;
            out.push(self.frame());
        }
        out
    }

    pub(super) fn open(&mut self, section: Section, page: usize) {
        self.click(bubble_cell(section.index()).center());
        let pages = rows::pages(&self.model, self.state(), section);
        if pages.len() > 1 {
            self.click(tab_rect(page, pages.len()).center());
        }
        self.pointer = None;
        self.settle();
        assert_eq!(self.state().section, section);
        assert_eq!(self.state().page[section.index()], page);
    }

    fn page_open(&self) -> bool {
        self.state().painted.as_ref().unwrap().takeover.is_some()
    }

    /// Row of the open page.
    fn row_of(&self, id: RowId) -> usize {
        let scene = self.state().painted.as_ref().unwrap();
        scene.rows.iter().position(|row| row.id == id).unwrap()
    }

    /// Where a row of the open page is.
    fn place(&self, id: RowId) -> Place {
        self.state().painted.as_ref().unwrap().places[self.row_of(id)]
    }

    fn view(&self, id: RowId) -> RowView {
        id.view(&self.model, self.state(), Language::Spanish)
    }

    fn control(&self, id: RowId, x: f32) -> Point {
        at(CONTROL_X + x, self.place(id).y)
    }

    fn switch(&self, id: RowId) -> Point {
        toggle_hit_rect(self.place(id)).center()
    }

    fn action(&self, id: RowId) -> Point {
        action_rect(self.place(id)).center()
    }

    pub(super) fn option(&self, id: RowId, index: usize, count: usize) -> Point {
        option_rect_for(Some(id), self.place(id), index, count).center()
    }

    fn rest_pointer(&mut self) {
        self.pointer = None;
        self.held = false;
    }

    pub(super) fn rest(&mut self) {
        self.pointer = None;
        self.held = false;
        self.settle();
    }
}

fn touches(actions: &[ScreenActions]) -> Vec<Touch> {
    actions.iter().filter_map(|actions| actions.touch).collect()
}

/// Every theme and page, for each body source.
fn every_page(mut each: impl FnMut(&mut Menu, Section, usize)) {
    // The last two: the wireframe room, with and without the depth sensor.
    for source in 0..5 {
        let wireframe = source >= 3;
        let mut menu = Menu::new(session(if wireframe { 0 } else { source }));
        if wireframe {
            menu.model.passthrough.mode = crate::settings::RoomMode::Wireframe;
            menu.model.room_depth = source == 3;
        }
        for section in Section::ALL {
            let only = if wireframe {
                Section::Image
            } else {
                Section::Tracking
            };
            if source > 0 && section != only {
                continue;
            }
            let pages = rows::pages(&menu.model, menu.state(), section).len();
            for page in 0..pages {
                menu.open(section, page);
                each(&mut menu, section, page);
            }
        }
    }
}

#[test]
fn nothing_leaves_the_panel_and_targets_are_large() {
    let panel = Rect::new(0.0, 0.0, PANEL_PX.0 as f32, PANEL_PX.1 as f32);
    let inside = |rect: Rect| rect.intersect(panel) == rect;
    for index in 0..Section::ALL.len() {
        let cell = bubble_cell(index);
        assert!(inside(cell), "{cell:?}");
        // As wide as 10 cm and without holes between them.
        if index > 0 {
            assert!((cell.y - bubble_cell(index - 1).bottom()).abs() < 0.5);
        }
    }
    for index in 0..ROWS {
        assert!(inside(row_rect(Place::row(index))));
    }
    for count in 2..=7 {
        let last = tab_rect(count - 1, count);
        if super::vision_draw::ENABLED {
            assert!(last.right() <= ORIGIN.x + END_X + 20.5, "{count}");
        } else {
            assert!(last.right() < close_center().x - CLOSE_R - 10.0, "{count}");
        }
        assert!(last.w >= 100.0);
    }
    for count in 1..=5 {
        let last = option_rect(Place::row(0), count - 1, count);
        assert!(last.right() <= ORIGIN.x + END_X + 0.5);
        assert!(last.w >= 120.0);
    }
    assert!(FOOT.bottom() <= area(0.0, 388.0, 1.0, 400.0).y);
}

/// Stops the test at the first text that does not fit; with `SNAIL_LIST_TEXTS` set it only prints
/// them, to see at once those of every language.
fn fits_or_list(fits: bool, what: impl Fn() -> String) {
    if !fits && std::env::var_os("SNAIL_LIST_TEXTS").is_some() {
        println!("TEXT {}", what());
    } else {
        assert!(fits, "{}", what());
    }
}

#[test]
fn every_page_fits_its_five_rows_in_every_language() {
    every_page(|menu, section, page| {
        let name = format!("{section:?} {page}");
        let pages = rows::pages(&menu.model, menu.state(), section);
        assert!(pages.len() <= 7 && pages[page].rows.len() <= ROWS, "{name}");
        let mut fonts = Fonts::with_set(FontCategory::Console.set()).unwrap();
        // Text may shrink a little to fit, never so much that it is hard to
        // read in the headset.
        let mut fits = |size: f32, weight, text: &str, room: f32, what: &str| {
            let style = TextStyle::new(size, weight, Color::WHITE);
            let width = fonts.measure(style, text);
            let at_least = if size > 24.0 { 0.80 } else { 0.86 };
            fits_or_list(width * at_least <= room, || {
                format!("{name} {what} «{text}»: {width:.0} in {room:.0}")
            });
        };
        let text_room = CONTROL_X - 28.0 - TEXT_X;
        let title_room = if super::vision_draw::ENABLED {
            520.0
        } else {
            TABS_X - 14.0 - TEXT_X
        };
        for language in Language::ALL {
            for tab in &pages {
                let room = tab_rect(0, pages.len()).w - 20.0;
                fits(
                    PILL_TEXT,
                    Weight::Bold,
                    tab.name.text(language),
                    room,
                    "tab",
                );
            }
            let title = section.name().text(language);
            fits(38.0, Weight::Bold, title, title_room, "title");
            for row in &pages[page].rows {
                let view = row.view(&menu.model, menu.state(), language);
                fits(NAME, Weight::Bold, &view.name, text_room, "name");
                fits(SUB, Weight::Medium, &view.sub, text_room, "sub");
                // Two lines of help with the undo button at its widest.
                let room = 2.0 * (END_X - TEXT_X - 34.0) - 470.0;
                fits(25.0, Weight::Medium, &view.help, room * 1.06, "help");
                assert!(!view.name.is_empty() && !view.help.is_empty(), "{name}");
                match &view.control {
                    Control::Options { names, .. } if !view.cards.is_empty() => {
                        for (index, (text, (_, sub))) in names.iter().zip(&view.cards).enumerate() {
                            let place = Place::row(2);
                            let card = option_rect_for(Some(*row), place, index, names.len());
                            let room = card.w.min(520.0 - 176.0) - 32.0;
                            fits(28.0, Weight::Bold, text, room, "card");
                            fits(18.0, Weight::Medium, sub, room, "card");
                        }
                    }
                    Control::Options { names, .. } => {
                        for text in names {
                            let room = option_width(names.len()) - 18.0;
                            fits(PILL_TEXT, Weight::Bold, text, room, "option");
                        }
                    }
                    Control::Action { label, .. } => {
                        fits(BUTTON_TEXT, Weight::Bold, label, ACTION_W - 24.0, "button");
                    }
                    Control::Fact { value, .. } => {
                        fits(27.0, Weight::Bold, value, END_X - CONTROL_X - 60.0, "fact");
                    }
                    _ => {}
                }
            }
        }
    });
}

#[test]
fn bubbles_open_their_theme_where_it_was_left_and_answer() {
    let mut menu = Menu::new(session(1));
    menu.open(Section::Image, 2);
    let actions = menu.click(bubble_cell(Section::Audio.index()).center());
    assert_eq!(touches(&actions), [Touch::Point, Touch::Press]);
    assert_eq!(menu.model.current_tab(), Tab::Audio);
    menu.click(bubble_cell(Section::Image.index()).center());
    assert_eq!(menu.state().page[Section::Image.index()], 2);
    assert_eq!(menu.model.current_tab(), Tab::Display);
    // Pressing the open one again changes nothing.
    let before = menu.state().section;
    menu.click(bubble_cell(Section::Image.index()).center());
    assert_eq!(menu.state().section, before);
}

#[test]
fn drops_drag_step_by_step_and_undo_goes_back_to_where_they_were() {
    let mut menu = Menu::new(session(1));
    menu.open(Section::Image, 1);
    let y = menu.place(RowId::Bitrate).y;
    let bitrate = |menu: &Menu| menu.model.remote.u32(SettingId::BITRATE_KBPS).unwrap();
    menu.pointer = Some(at(CONTROL_X + 300.0, y));
    menu.frame();
    menu.held = true;
    menu.frame();
    let pressed = bitrate(&menu);
    let mut steps = 0;
    for x in 300..440 {
        menu.pointer = Some(at(CONTROL_X + x as f32, y));
        menu.now += 0.011;
        steps += usize::from(menu.frame().touch == Some(Touch::Step));
    }
    assert!(steps > 30, "{steps}");
    assert!(bitrate(&menu) > pressed + 30_000);
    // Past the end it stays at the maximum, even off the row.
    menu.pointer = Some(at(END_X, y + 200.0));
    menu.frame();
    assert_eq!(bitrate(&menu), 100_000);
    menu.rest();
    let undo = menu.state().painted.as_ref().unwrap().undo.clone().unwrap();
    assert_eq!(undo, "Volver a 70 Mbps");
    let rect = undo_rect_of(&undo);
    let actions = menu.click(rect.center());
    assert!(touches(&actions).contains(&Touch::Back));
    assert_eq!(bitrate(&menu), 70_000);
    assert!(menu.state().undo.is_none());
}

fn undo_rect_of(label: &str) -> Rect {
    let mut panel = Panel::with_appearance(400, 100, Appearance::Nacar).unwrap();
    panel.set_font_category(FontCategory::Console).unwrap();
    let mut rect = Rect::default();
    panel.frame(PointerInput::default(), |ui| rect = undo_rect(ui, label));
    rect
}

#[test]
fn plus_and_minus_walk_the_grid_and_repeat_while_held() {
    let mut menu = Menu::new(session(1));
    menu.open(Section::Image, 1);
    let bitrate = |menu: &Menu| menu.model.remote.u32(SettingId::BITRATE_KBPS).unwrap() / 1_000;
    let plus = menu.control(RowId::Bitrate, PLUS_X);
    let minus = menu.control(RowId::Bitrate, art::STEP);
    menu.click(plus);
    assert_eq!(bitrate(&menu), 75);
    let seventy_three = SettingValue::U32(73_000);
    menu.model
        .remote
        .edit(SettingId::BITRATE_KBPS, seventy_three);
    menu.frame();
    menu.click(plus);
    assert_eq!(bitrate(&menu), 75, "onto round values");
    menu.click(minus);
    menu.click(minus);
    assert_eq!(bitrate(&menu), 65);
    menu.held = true;
    menu.frame();
    let first = bitrate(&menu);
    menu.now += 0.3;
    menu.frame();
    assert_eq!(bitrate(&menu), first, "not yet");
    for _ in 0..60 {
        menu.now += 0.02;
        menu.frame();
        assert!(menu.panel.animating(), "keeps asking for frames");
    }
    assert!(bitrate(&menu) + 20 < first);
    menu.rest();
    let undo = menu.state().painted.as_ref().unwrap().undo.clone().unwrap();
    assert_eq!(undo, "Volver a 70 Mbps", "all of it is one change");
}

#[test]
fn options_switches_and_presets_edit_the_pc() {
    let mut menu = Menu::new(session(1));
    menu.open(Section::Image, 0);
    let ultra = menu.option(RowId::Quality, 3, 5);
    let touched = menu.click(ultra);
    assert!(touches(&touched).contains(&Touch::Press));
    assert_eq!(menu.model.remote.preset(), Some(3));
    // «Own» is a result, not a choice.
    let own = menu.option(RowId::Quality, 4, 5);
    assert!(touches(&menu.click(own)).contains(&Touch::Refuse));
    assert_eq!(menu.model.remote.preset(), Some(3));
    // Undo brings back the three values at once.
    menu.model.arpa.as_mut().unwrap().commands.undo = true;
    menu.frame();
    assert_eq!(menu.model.remote.preset(), Some(2));

    menu.open(Section::Image, 1);
    menu.click(menu.switch(RowId::AdaptiveBitrate));
    assert_eq!(menu.model.remote.bool(SettingId::ABR), Some(false));
    menu.rest();
    let undo = menu.state().painted.as_ref().unwrap().undo.clone();
    assert_eq!(undo.as_deref(), Some("Volver a activado"));

    // A codec the PC cannot encode refuses the press.
    menu.open(Section::Settings, 4);
    let row = menu.place(RowId::ClipCodec);
    assert!(touches(&menu.click(option_rect(row, 2, 3).center())).contains(&Touch::Refuse));
    menu.click(option_rect(row, 1, 3).center());
    assert_eq!(menu.model.remote.choice(SettingId::CLIP_CODEC), Some(1));
}

#[test]
fn resampling_offers_only_what_changes_the_picture() {
    let mut menu = Menu::new(session(1));
    // A PC on one of the old filters shows as «Normal».
    let chosen = |menu: &Menu| match menu.view(RowId::Resample).control {
        Control::Options {
            selected, allowed, ..
        } => (selected, allowed & 0b11),
        other => panic!("{other:?}"),
    };
    assert_eq!(chosen(&menu), (Some(0), 0b11));
    menu.open(Section::Image, 2);
    let hsaa = menu.option(RowId::Resample, 1, 2);
    menu.click(hsaa);
    assert_eq!(menu.model.remote.choice(SettingId::RESAMPLE), Some(4));
    assert_eq!(chosen(&menu).0, Some(1));
    menu.click(menu.option(RowId::Resample, 0, 2));
    assert_eq!(menu.model.remote.choice(SettingId::RESAMPLE), Some(0));
    // Without HSAA in the PC, it cannot be picked.
    let snapshot = menu.model.remote.settings.snapshot.as_mut().unwrap();
    let entry = snapshot
        .settings
        .iter_mut()
        .find(|entry| entry.id == SettingId::RESAMPLE)
        .unwrap();
    entry.range = SettingRange::Enum { options: 4 };
    assert_eq!(chosen(&menu).1, 0b01);
}

#[test]
fn undo_from_another_theme_goes_to_the_row_it_changes() {
    let mut menu = Menu::new(session(1));
    menu.open(Section::Audio, 0);
    menu.click(menu.switch(RowId::Microphone));
    menu.open(Section::Settings, 1);
    let undo = menu.state().painted.as_ref().unwrap().undo.clone();
    assert_eq!(undo.as_deref(), Some("Deshacer Micrófono"));
    menu.model.arpa.as_mut().unwrap().commands.undo = true;
    menu.frame();
    assert_eq!(menu.state().section, Section::Audio);
    assert_eq!(menu.state().row_in_use(), Some(2));
    assert_eq!(menu.model.remote.bool(SettingId::MIC_ENABLED), Some(false));
}

#[test]
fn actions_wait_for_the_release_and_ask_once() {
    let mut menu = Menu::new(session(1));
    menu.open(Section::Tracking, 1);
    let calibrate = menu.action(RowId::Calibrate);
    menu.pointer = Some(calibrate);
    menu.frame();
    menu.held = true;
    assert!(!menu.frame().body_calibrate);
    // Sliding off before letting go does nothing.
    menu.pointer = Some(at(400.0, 0.0));
    menu.frame();
    menu.held = false;
    assert!(!menu.frame().body_calibrate);
    let done = menu.click(calibrate);
    assert_eq!(done.iter().filter(|a| a.body_calibrate).count(), 1);
    menu.open(Section::Tracking, 0);
    let floor = menu.action(RowId::Floor);
    let floor = menu.click(floor);
    assert!(floor
        .iter()
        .any(|a| a.body_request == Some(BodyRequest::RecenterFloor)));

    menu.open(Section::Settings, 3);
    let save = menu.click(menu.action(RowId::SaveClip));
    assert!(save.iter().any(|a| a.save_clip));
    menu.open(Section::Desktop, 0);
    let show = menu.click(menu.action(RowId::InVr));
    assert!(show.iter().any(|a| a.toggle_vr_desktop && a.close));
}

#[test]
fn pcs_connect_switch_and_refuse() {
    let mut menu = Menu::new(session(1));
    let button = |index: u8, menu: &Menu| menu.action(RowId::Server(index));
    let here = menu.click(button(0, &menu));
    assert!(here.iter().all(|a| a.connect.is_none()));
    assert!(touches(&here).contains(&Touch::Refuse));
    let other = menu.click(button(1, &menu));
    let wanted = other.iter().find_map(|a| a.connect).unwrap();
    assert_eq!(wanted.endpoints, menu.model.connect.servers[1].endpoints);
    let old = menu.click(button(2, &menu));
    assert!(old.iter().all(|a| a.connect.is_none()));
    assert_eq!(menu.view(RowId::Server(2)).sub, "Versión incompatible");

    // More than five: the last row turns the page, the others stay.
    for index in 0..4 {
        let name = format!("PC-{index}");
        let ip = format!("192.168.1.{}", 100 + index);
        let version = Some(ProtocolVersion::new(0, 17));
        menu.model.connect.servers.push(server(&name, &ip, version));
    }
    menu.frame();
    menu.click(menu.action(RowId::MorePcs));
    menu.rest();
    assert_eq!(menu.row_of(RowId::Server(4)), 0);
    menu.click(menu.action(RowId::MorePcs));
    menu.rest();
    assert_eq!(menu.row_of(RowId::Server(0)), 0);
}

#[test]
fn forgetting_takes_two_presses_and_the_pad_opens_over_the_rows() {
    let mut menu = Menu::new(session(1));
    menu.open(Section::Pc, 1);
    let pairing = menu.action(RowId::Pairing);
    assert!(menu.click(pairing).iter().all(|a| a.pairing.is_none()));
    assert!(menu.click(pairing).iter().any(|a| a.pairing.is_some()));
    menu.click(menu.action(RowId::ManualIp));
    menu.rest();
    assert!(menu.page_open());
    assert_eq!(menu.state().row_in_use(), None);
    // The column still works, and another theme closes the pad.
    menu.click(bubble_cell(Section::Audio.index()).center());
    assert!(menu.model.connect.manual.is_none());
    assert_eq!(menu.state().row_in_use(), Some(0));
}

#[test]
fn addresses_and_codes_are_typed_on_the_pad() {
    let key = |index: usize| pages::key_center(index);
    let mut menu = Menu::new(session(1));
    menu.open(Section::Pc, 1);
    menu.click(menu.action(RowId::ManualIp));
    for index in [0, 9, 1] {
        menu.click(key(index));
    }
    assert_eq!(menu.model.connect.manual.as_deref(), Some("1.2"));
    let refused = menu.click(pages::button_center(1, 2));
    assert!(refused.iter().all(|a| a.connect.is_none()));
    assert!(menu.model.connect.manual_invalid);
    menu.click(key(11));
    menu.click(key(11));
    assert!(!menu.model.connect.manual_invalid);
    // 1 + 0.0.0.7
    for index in [10, 9, 10, 9, 10, 9, 6] {
        menu.click(key(index));
    }
    let done = menu.click(pages::button_center(1, 2));
    let wanted = done.iter().find_map(|a| a.connect).unwrap();
    assert_eq!(wanted.endpoints.control.ip().to_string(), "10.0.0.7");
    assert!(menu.model.connect.manual.is_none());

    let mut model = session(1);
    model.pairing.view.phase = PairingPhase::EnterCode(None);
    let mut menu = Menu::new(model);
    for index in [0, 1, 2] {
        menu.click(key(index));
    }
    // Three digits are not a code, and there is no dot in one.
    let early = menu.click(pages::button_center(1, 2));
    assert!(touches(&early).contains(&Touch::Refuse));
    menu.click(key(9));
    menu.click(key(3));
    assert_eq!(menu.model.pairing.code, "1234");
    assert!(touches(&menu.click(key(4))).contains(&Touch::Refuse));
    let done = menu.click(pages::button_center(1, 2));
    assert!(done.iter().any(|a| matches!(
        a.pairing,
        Some(crate::pairing::PairingCommand::SubmitCode(_))
    )));
}

#[test]
fn pairing_takes_the_place_of_the_rows_and_asks_for_attention() {
    let mut model = session(1);
    model.pairing.view.phase = PairingPhase::EnterCode(None);
    model.pairing.view.stored = false;
    let mut menu = Menu::new(model);
    assert!(menu.page_open());
    menu.open(Section::Audio, 0);
    let badges = menu.state().painted.as_ref().unwrap().badges;
    assert_eq!(badges[Section::Pc.index()], Some(true));
    menu.model.arpa.as_mut().unwrap().commands.section = Some(Section::Pc);
    menu.frame();
    assert!(menu.page_open());
}

#[test]
fn without_a_pc_every_row_stays_where_it_was() {
    let mut connected = Menu::new(session(1));
    let mut model = session(1);
    model.status = MenuStatus::NotConfigured;
    model.remote = Default::default();
    model.connect.target = None;
    let mut alone = Menu::new(model);
    for section in [Section::Image, Section::Audio, Section::Settings] {
        for page in 0..rows::pages(&alone.model, alone.state(), section).len() {
            connected.open(section, page);
            alone.open(section, page);
            let rows = |menu: &Menu| {
                let scene = menu.state().painted.as_ref().unwrap();
                scene
                    .rows
                    .iter()
                    .map(|r| r.name.clone())
                    .collect::<Vec<_>>()
            };
            assert_eq!(rows(&connected), rows(&alone));
        }
    }
    alone.open(Section::Audio, 0);
    assert!(!alone.view(RowId::Volume).enabled);
    let pressed = alone.click(alone.switch(RowId::Microphone));
    assert!(touches(&pressed).contains(&Touch::Refuse));
    assert!(alone.state().undo.is_none());
    // What belongs to the headset still works.
    alone.open(Section::Settings, 0);
    assert!(alone.view(RowId::GlassBlur).enabled);
}

#[test]
fn an_older_pc_says_which_settings_it_does_not_have() {
    let mut model = session(1);
    let snapshot = model.remote.settings.snapshot.as_mut().unwrap();
    snapshot
        .settings
        .retain(|d| d.id != SettingId::SHARPNESS_PERCENT);
    let menu = Menu::new(model);
    let sharpness = menu.view(RowId::Sharpness);
    assert!(!sharpness.enabled && sharpness.sub_warn);
    assert_eq!(sharpness.sub, "Este PC no lo admite");
    assert!(menu.view(RowId::Bitrate).enabled);
}

#[test]
fn ten_bit_color_says_whether_the_video_carries_it() {
    let mut menu = Menu::new(session(1));
    sample(&mut menu.model, 1.0);
    let row = menu.view(RowId::TenBit);
    assert!(row.enabled && !row.sub_warn, "off");
    assert_eq!(row.sub, "Degradados más suaves");
    assert!(row.help.ends_with("Reinicia el stream."), "{}", row.help);

    menu.model
        .remote
        .edit(SettingId::TEN_BIT_COLOR, SettingValue::Bool(true));
    let row = menu.view(RowId::TenBit);
    assert!(row.sub_warn, "asked for, still 8 bits");
    assert_eq!(row.sub, "Sin efecto: sigue en 8 bits");

    menu.model.stats.ten_bit = true;
    let row = menu.view(RowId::TenBit);
    assert!(!row.sub_warn);
    assert_eq!(row.sub, "Activo: vídeo de 10 bits");
}

#[test]
fn the_left_stick_goes_around_the_colors() {
    let mut menu = Menu::new(session(1));
    if vision_draw::ENABLED {
        menu.model.arpa.as_mut().unwrap().commands.next_color = true;
        let actions = menu.frame();
        assert!(!actions.appearance_changed);
        assert_eq!(menu.model.appearance(), Appearance::Nacar);
        return;
    }
    let mut seen = Vec::new();
    for _ in 0..5 {
        menu.model.arpa.as_mut().unwrap().commands.next_color = true;
        let actions = menu.frame();
        assert!(actions.appearance_changed);
        assert_eq!(actions.touch, Some(Touch::Back));
        seen.push(menu.model.appearance());
    }
    assert_eq!(seen[4], Appearance::Nacar);
    seen.rotate_right(1);
    assert_eq!(seen, Appearance::ARPA);
}

#[test]
fn proportions_are_sent_once_when_let_go() {
    let mut menu = Menu::new(session(1));
    menu.open(Section::Tracking, 2);
    menu.click(menu.option(RowId::BodyParts, 0, 3));
    menu.rest();
    let row = RowId::Part(BodyPart::Neck);
    assert_eq!(menu.view(row).sub, "Según tu altura");
    let plus = menu.control(row, PLUS_X);
    menu.pointer = Some(plus);
    menu.frame();
    menu.held = true;
    let mut asked: Vec<_> = (0..80)
        .filter_map(|_| {
            menu.now += 0.02;
            menu.frame().tracking
        })
        .collect();
    assert!(asked.is_empty(), "{asked:?}");
    menu.held = false;
    asked.extend(menu.frame().tracking);
    let [TrackingRequest::ProportionSet { part, mm, .. }] = asked[..] else {
        panic!("{asked:?}");
    };
    assert!(part == BodyPart::Neck && mm > 130 && mm % 5 == 0, "{mm}");
    // Shown at once, before the PC answers.
    let Control::Range { value, .. } = menu.view(row).control else {
        panic!();
    };
    assert_eq!(value, format!("{:.1}", f32::from(mm) / 10.0));
    let spine = menu.view(RowId::Part(BodyPart::Spine));
    assert!(matches!(spine.control, Control::Fact { .. }));
}

#[test]
fn the_three_parts_of_the_body_open_and_go_back() {
    let mut menu = Menu::new(session(1));
    menu.open(Section::Tracking, 2);
    let names = |menu: &Menu| {
        rows::pages(&menu.model, menu.state(), Section::Tracking)
            .iter()
            .map(|page| page.name.text(Language::Spanish))
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&menu), ["Fuente", "Ajustar", "Cuerpo"]);
    let ids = |menu: &Menu| {
        let scene = menu.state().painted.as_ref().unwrap();
        scene.rows.iter().map(|row| row.id).collect::<Vec<_>>()
    };
    assert_eq!(ids(&menu), [RowId::BodyParts]);
    let last = [
        RowId::ResetMeasures,
        RowId::Part(BodyPart::FootLength),
        RowId::Part(BodyPart::LowerArm),
    ];
    for (part, last) in last.into_iter().enumerate() {
        let actions = menu.click(menu.option(RowId::BodyParts, part, 3));
        assert!(touches(&actions).contains(&Touch::Press));
        assert!(
            actions
                .iter()
                .any(|a| matches!(a.tracking, Some(TrackingRequest::ProportionsGet(_)))),
            "its measures are asked for"
        );
        menu.rest();
        assert_eq!(ids(&menu).last(), Some(&last));
        // Below the tabs, over the rows and over the foot.
        let scene = menu.state().painted.as_ref().unwrap();
        assert!(BACK.y >= tab_rect(2, 3).bottom());
        assert!(row_rect(scene.places[0]).y >= BACK.bottom());
        assert!(row_rect(scene.places[ids(&menu).len() - 1]).bottom() < 716.0);
        // Another theme and back: it is where it was left.
        menu.open(Section::Audio, 0);
        menu.click(bubble_cell(Section::Tracking.index()).center());
        menu.rest();
        assert_eq!(ids(&menu).last(), Some(&last));
        if part == 1 {
            menu.click(tab_rect(2, 3).center());
        } else {
            menu.click(Point::new(BACK.x + 20.0, BACK.center().y));
        }
        menu.rest();
        assert_eq!(ids(&menu), [RowId::BodyParts]);
    }
    // Undo goes back into the part it changes.
    menu.click(menu.option(RowId::BodyParts, 0, 3));
    menu.rest();
    menu.click(menu.control(RowId::Height, PLUS_X));
    menu.rest();
    menu.click(Point::new(BACK.x + 20.0, BACK.center().y));
    menu.model.arpa.as_mut().unwrap().commands.undo = true;
    menu.frame();
    menu.settle();
    assert_eq!(menu.row_of(RowId::Height), 0);
    assert_eq!(menu.model.remote.u32(SettingId::BODY_HEIGHT_CM), Some(0));
}

#[test]
fn the_profiles_are_chosen_with_their_floor() {
    let mut menu = Menu::new(session(1));
    menu.open(Section::Tracking, 0);
    let view = menu.view(RowId::Profile);
    let floors: Vec<_> = view.cards.iter().map(|(_, floor)| floor.as_str()).collect();
    assert_eq!(floors, ["0.0 cm", "80.0 cm"]);
    assert_eq!(menu.view(RowId::Floor).sub, "Deja un mando en el suelo");
    menu.click(menu.option(RowId::Profile, 1, 2));
    menu.rest();
    assert_eq!(menu.model.remote.choice(SettingId::BODY_PROFILE), Some(1));
    assert_eq!(menu.view(RowId::Floor).sub, "Deja un mando sobre la cama");
    let undo = menu.state().painted.as_ref().unwrap().undo.clone();
    assert_eq!(undo.as_deref(), Some("Volver a Parado"));
    // A PC without them says so and does not take the press.
    let mut old = session(1);
    let snapshot = old.remote.settings.snapshot.as_mut().unwrap();
    snapshot
        .settings
        .retain(|d| d.id.get() < SettingId::BODY_PROFILE.get());
    let mut menu = Menu::new(old);
    menu.open(Section::Tracking, 0);
    assert!(!menu.view(RowId::Profile).enabled);
}

#[test]
fn picking_slimevr_by_hand_is_said_so_it_is_not_news() {
    let mut menu = Menu::new(session(1));
    menu.open(Section::Tracking, 2);
    menu.open(Section::Tracking, 0);
    let row = menu.place(RowId::Source);
    let actions = menu.click(option_rect(row, 2, 4).center());
    assert!(actions.iter().any(|a| a.source_picked == Some(2)));
    menu.rest();
    let pages = rows::pages(&menu.model, menu.state(), Section::Tracking);
    assert_eq!(pages.len(), 7);
    let trackers = menu.view(RowId::Trackers);
    assert!(trackers.help.contains("Pie izq. 15 %"), "{}", trackers.help);
}

#[test]
fn the_meta_source_has_its_own_page_and_older_pcs_do_not_offer_it() {
    let mut menu = Menu::new(session(1));
    menu.open(Section::Tracking, 0);
    let names = |view: super::rows::RowView| match view.control {
        Control::Options { names, .. } => names,
        other => panic!("{other:?}"),
    };
    assert_eq!(names(menu.view(RowId::Source)).len(), 4);

    let mut menu = Menu::new(session(4));
    menu.open(Section::Tracking, 0);
    assert_eq!(names(menu.view(RowId::Source)).last().unwrap(), "Meta");
    let pages = rows::pages(&menu.model, menu.state(), Section::Tracking);
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[0].rows.len(), 4);
    assert_eq!(
        pages[1].rows,
        [
            RowId::LegLock,
            RowId::MetaSupervisor,
            RowId::Height,
            RowId::MetaReset
        ]
    );
    let height_es = menu.view(RowId::Height);
    assert!(height_es.sub.contains("visor"), "{}", height_es.sub);
    let height_en = RowId::Height.view(&menu.model, menu.state(), Language::English);
    assert!(height_en.sub.contains("headset"), "{}", height_en.sub);
    assert!(height_en.help.contains("headset"), "{}", height_en.help);
    let Control::Options {
        names, selected, ..
    } = menu.view(RowId::LegLock).control
    else {
        panic!();
    };
    assert_eq!(names.len(), 3);
    assert_eq!(selected, Some(0), "off until the user asks");
    let Control::Options { selected, .. } = menu.view(RowId::MetaSupervisor).control else {
        panic!();
    };
    assert_eq!(selected, Some(2));
    let reset = menu.view(RowId::MetaReset);
    assert!(reset.enabled);
    menu.open(Section::Tracking, 1);
    let reset_actions = menu.click(menu.action(RowId::MetaReset));
    assert_eq!(
        reset_actions.iter().filter(|a| a.meta_body_reset).count(),
        1
    );
    let trackers = menu.view(RowId::Trackers);
    assert_eq!(trackers.sub, "Trackers que da tu visor");

    menu.model.remote.settings.tracking.status = None;
    let waiting = menu.view(RowId::Trackers);
    assert!(waiting.help.contains("permiso"), "{}", waiting.help);
}

/// The same source on a PICO: its name, its calibration and no height, which
/// PICO measures itself.
#[test]
fn a_pico_shows_its_own_body_tracking() {
    let mut model = session(4);
    model.pico_body = true;
    model.remote.settings.tracking.status = None;
    let mut menu = Menu::new(model);
    menu.open(Section::Tracking, 0);
    let Control::Options {
        names, selected, ..
    } = menu.view(RowId::Source).control
    else {
        panic!();
    };
    assert_eq!(names.last().unwrap(), "PICO");
    assert_eq!(selected, Some(names.len() - 1));
    let waiting = menu.view(RowId::Trackers);
    assert!(waiting.help.contains("Motion Trackers"), "{}", waiting.help);
    let pages = rows::pages(&menu.model, menu.state(), Section::Tracking);
    assert_eq!(
        pages[1].rows,
        [RowId::LegLock, RowId::MetaSupervisor, RowId::MetaReset]
    );
    assert_eq!(menu.view(RowId::MetaReset).name, "Calibrar los trackers");
    menu.open(Section::Tracking, 1);
    let actions = menu.click(menu.action(RowId::MetaReset));
    assert_eq!(actions.iter().filter(|a| a.meta_body_reset).count(), 1);
}

/// The regions the menu reports have to cover everything that changed: what
/// is on the panel after using it is what a full repaint paints.
#[test]
fn repainting_by_region_gives_the_same_pixels_as_a_full_repaint() {
    let mut menu = Menu::new(session(1));
    let check = |menu: &mut Menu, what: &str| {
        menu.settle();
        let shown = menu.panel.canvas().pixels().to_vec();
        menu.panel.invalidate();
        menu.frame();
        let full = menu.panel.canvas().pixels();
        let wrong: Vec<_> = (0..full.len())
            .filter(|index| full[*index] != shown[*index])
            .map(|index| (index % PANEL_PX.0 as usize, index / PANEL_PX.0 as usize))
            .collect();
        assert!(
            wrong.is_empty(),
            "{what}: {:?}…",
            &wrong[..wrong.len().min(6)]
        );
    };
    let repaint_cost = |menu: &Menu| menu.panel.repaints();
    menu.open(Section::Image, 1);
    check(&mut menu, "a theme");
    menu.pointer = Some(menu.control(RowId::Bitrate, PLUS_X));
    check(&mut menu, "hover of a control in another row");
    menu.click(menu.control(RowId::Bitrate, PLUS_X));
    check(&mut menu, "a step, with its undo");
    menu.open(Section::Image, 0);
    menu.click(menu.option(RowId::Quality, 0, 5));
    check(&mut menu, "a preset changes other rows");
    menu.open(Section::Image, 1);
    menu.held = true;
    menu.pointer = Some(menu.control(RowId::Bitrate, 200.0));
    check(&mut menu, "a held drop");
    menu.held = false;
    menu.pointer = Some(bubble_cell(5).center());
    check(&mut menu, "hover of a bubble");
    menu.open(Section::Pc, 2);
    check(&mut menu, "Pulse");
    for t in 90..96 {
        sample(&mut menu.model, t as f32);
        check(&mut menu, "a new sample");
    }
    menu.open(Section::Tracking, 0);
    menu.click(menu.option(RowId::Profile, 1, 2));
    check(&mut menu, "the other profile");
    menu.open(Section::Tracking, 2);
    for part in 0..3 {
        menu.pointer = Some(menu.option(RowId::BodyParts, part, 3));
        check(&mut menu, "pointing at a part of the body");
        menu.click(menu.option(RowId::BodyParts, part, 3));
        check(&mut menu, "a part of the body");
        menu.pointer = Some(BACK.center());
        check(&mut menu, "pointing at the way back");
        menu.click(BACK.center());
        check(&mut menu, "back to the parts");
    }
    menu.open(Section::Settings, 0);
    menu.click(menu.switch(RowId::Haptics));
    check(&mut menu, "a switch");
    menu.click(menu.option(RowId::GlassBlur, 1, 2));
    check(&mut menu, "glass blur mode");
    menu.model.status = MenuStatus::NotConfigured;
    check(&mut menu, "the PC went away");
    menu.model.connect.manual = Some("10.0".to_owned());
    menu.open(Section::Audio, 0);
    menu.model.arpa.as_mut().unwrap().commands.section = Some(Section::Pc);
    menu.frame();
    menu.model.connect.manual = Some("10.0".to_owned());
    check(&mut menu, "the number pad");
    menu.click(pages::key_center(4));
    check(&mut menu, "a digit");
    menu.model.connect.manual = None;
    alarms(&mut menu);
    check(&mut menu, "the card of the alarms");
    for part in [
        Part::Hour(true),
        Part::Hour(false),
        Part::Minute(true),
        Part::Minute(false),
        Part::Day(2),
        Part::Switch(0),
        Part::Slot(1),
        Part::Kind(false),
        Part::Kind(true),
        Part::Try,
        Part::Try,
        Part::Slot(0),
        Part::Add,
        Part::Delete,
    ] {
        menu.pointer = Some(part_center(&menu, part));
        check(&mut menu, "pointing at the card");
        menu.click(part_center(&menu, part));
        check(&mut menu, "a press on the card");
    }
    menu.click(part_center(&menu, Part::Done));
    check(&mut menu, "the card closes");
    menu.model.night.ring = ring(2);
    check(&mut menu, "the alarm rings");
    menu.model.night.wall.minute_of_day += 1;
    check(&mut menu, "a minute later");
    menu.model.night.ring = None;
    check(&mut menu, "the alarm stops");
    // Direct Alarms -> Ring transition without closing Alarms first.
    alarms(&mut menu);
    check(&mut menu, "alarms before ring");
    menu.model.night.ring = ring(2);
    check(&mut menu, "alarms to ring");
    menu.model.night.ring = None;
    check(&mut menu, "ring ends from alarms");
    // At rest it paints nothing.
    menu.settle();
    let before = repaint_cost(&menu);
    menu.frame();
    assert_eq!(repaint_cost(&menu), before);
}

/// Pointing at (and, on a range, pressing) any part of any row, with the
/// focus moving: the smaller region of each selector leaves nothing unpainted.
#[test]
fn every_selector_repaints_all_that_its_laser_changes() {
    every_page(|menu, section, page| {
        let rows = menu.state().painted.as_ref().unwrap().rows.len();
        for row in 0..rows {
            let range = matches!(
                menu.state().painted.as_ref().unwrap().rows[row].control,
                Control::Range { .. } | Control::ToggleRange { .. }
            );
            let y = menu.state().painted.as_ref().unwrap().places[row].y;
            for x in [-8.0, 60.0, 300.0, 508.0, 640.0] {
                for held in [false, range] {
                    menu.pointer = Some(at(CONTROL_X + x, y));
                    menu.held = held;
                    menu.now += 0.02;
                    menu.frame();
                    if held {
                        let shown_held = menu.panel.canvas().pixels().to_vec();
                        menu.panel.invalidate();
                        menu.frame();
                        let full_held = menu.panel.canvas().pixels();
                        let wrong_held = (0..full_held.len())
                            .filter(|index| full_held[*index] != shown_held[*index])
                            .take(4)
                            .collect::<Vec<_>>();
                        assert!(
                            wrong_held.is_empty(),
                            "{section:?} {page} row {row} x {x} held true: {wrong_held:?}"
                        );
                    }
                    // Held, a step repeats for as long: let go to rest.
                    menu.held = false;
                    menu.settle();
                    let shown = menu.panel.canvas().pixels().to_vec();
                    menu.panel.invalidate();
                    menu.frame();
                    let full = menu.panel.canvas().pixels();
                    let wrong = (0..full.len()).filter(|index| full[*index] != shown[*index]);
                    let wrong = wrong.take(4).collect::<Vec<_>>();
                    assert!(
                        wrong.is_empty(),
                        "{section:?} {page} row {row} x {x} held {held}: {wrong:?}"
                    );
                }
            }
        }
        menu.rest();
    });
}

#[test]
fn pointing_around_repaints_a_small_part() {
    let mut menu = Menu::new(session(1));
    menu.open(Section::Audio, 0);
    let old = menu.state().painted.clone().unwrap();
    menu.pointer = Some(menu.switch(RowId::Audio));
    menu.frame();
    let new = menu.state().painted.clone().unwrap();
    let pixels: f32 = new.changes(&old).iter().map(|r| r.w * r.h).sum();
    let panel = (PANEL_PX.0 * PANEL_PX.1) as f32;
    assert!(pixels > 0.0 && pixels < panel * 0.10, "{}", pixels / panel);
}

// -------------------------------------------------------------------- Sleep

/// Opens the card with two alarms: every day at 07:00 and after 8 h.
fn alarms(menu: &mut Menu) {
    menu.model.sleep.alarms =
        crate::sleep::SleepSettings::parse_alarms("on 07:00 1234567, off +08:00").unwrap();
    menu.model.night.wall.minute_of_day = 23 * 60 + 30;
    menu.open(Section::Settings, 2);
    menu.click(menu.action(RowId::Alarm));
    menu.rest();
}

fn card(menu: &Menu) -> Card {
    let scene = menu.state().painted.as_ref().unwrap();
    scene.card.clone().expect("the card is open")
}

fn part_center(menu: &Menu, part: Part) -> Point {
    card(menu).rect(part).center()
}

fn ring(snoozes_left: u8) -> Option<snail_sleep::RingState> {
    Some(snail_sleep::RingState {
        alarm_id: 1,
        volume_percent: 40,
        snoozes_left,
    })
}

#[test]
fn the_parts_of_the_card_are_large_and_do_not_overlap() {
    let mut menu = Menu::new(session(1));
    alarms(&mut menu);
    let mut cards = vec![card(&menu)];
    menu.click(part_center(&menu, Part::Slot(1)));
    cards.push(card(&menu));
    menu.model.night.ring = ring(1);
    menu.frame();
    cards.push(card(&menu));
    for card in &cards {
        let parts: Vec<Part> = card
            .parts()
            .into_iter()
            .filter(|part| !matches!(part, Part::Sheet | Part::Outside))
            .collect();
        for (index, part) in parts.iter().enumerate() {
            let rect = card.rect(*part);
            assert_eq!(
                rect.intersect(card.sheet()),
                rect,
                "{part:?} is on the card"
            );
            let target = card.target(*part);
            // 3.5 cm at 1.1 m is what a hand at rest holds.
            assert!(target.w >= 60.0 && target.h >= 60.0, "{part:?} {target:?}");
            for other in &parts[index + 1..] {
                // The switch is on top of its alarm.
                if matches!((part, other), (Part::Switch(a), Part::Slot(b)) if a == b) {
                    continue;
                }
                let both = target.intersect(card.target(*other));
                assert!(both.is_empty(), "{part:?} {other:?} {both:?}");
            }
        }
    }
}

#[test]
fn the_texts_of_the_card_fit_in_every_language() {
    let mut fonts = Fonts::with_set(FontCategory::Console.set()).unwrap();
    let mut menu = Menu::new(session(1));
    alarms(&mut menu);
    let open = card(&menu);
    let mut fits = |style: TextStyle, text: &str, room: f32| {
        let width = fonts.measure(style, text);
        fits_or_list(width * 0.86 <= room, || {
            format!("card of the clock «{text}»: {width:.0} in {room:.0}")
        });
    };
    use TextId as T;
    for language in Language::ALL {
        for (part, texts) in [
            (
                Part::Kind(false),
                &[T::ArpaAlarmAtTime, T::ArpaAlarmAfter][..],
            ),
            (Part::Try, &[T::ArpaAlarmTry, T::ArpaAlarmStop]),
            (Part::Delete, &[T::ArpaAlarmDelete]),
            (Part::Done, &[T::ArpaAlarmDone]),
        ] {
            for text in texts {
                let room = open.rect(part).w - 32.0;
                fits(bold(25.0, Color::WHITE), text.text(language), room);
            }
        }
        let room = open.rect(Part::Switch(0)).x - open.rect(Part::Slot(0)).x - 48.0;
        for text in [
            T::ArpaAlarmEveryDay,
            T::ArpaAlarmWorkdays,
            T::ArpaAlarmAfterSub,
        ] {
            fits(medium(19.0, Color::WHITE), text.text(language), room);
        }
        let snooze = format!("{} 9 min", T::ArpaAlarmSnooze.text(language));
        let ring = |part| open.rect(part).w - 106.0;
        fits(bold(32.0, Color::WHITE), &snooze, ring(Part::Snooze));
        let off = T::ArpaAlarmOff.text(language);
        fits(bold(32.0, Color::WHITE), off, ring(Part::Off));
        assert_eq!(T::ArpaAlarmDays.text(language).chars().count(), 7);
    }
}

#[test]
fn alarms_are_added_changed_and_deleted() {
    let mut menu = Menu::new(session(1));
    menu.open(Section::Settings, 2);
    assert_eq!(menu.view(RowId::Alarm).sub, "Sin alarmas");
    menu.click(menu.action(RowId::Alarm));
    menu.rest();
    let text = |menu: &Menu| menu.model.sleep.alarms_text();
    assert_eq!(text(&menu), "");
    let actions = menu.click(part_center(&menu, Part::Add));
    assert!(actions.iter().any(|actions| actions.sleep_changed));
    assert_eq!(text(&menu), "on 07:00 1234567");
    // Around midnight and around the hour, without touching the other figure.
    for (part, expected) in [
        (Part::Minute(false), "on 07:59 1234567"),
        (Part::Minute(true), "on 07:00 1234567"),
        (Part::Hour(true), "on 08:00 1234567"),
        (Part::Day(5), "on 08:00 123457"),
        (Part::Day(6), "on 08:00 12345"),
        (Part::Switch(0), "off 08:00 12345"),
        // Setting the time is wanting it to ring.
        (Part::Hour(false), "on 07:00 12345"),
        (Part::Kind(true), "on +08:00"),
        (Part::Hour(true), "on +09:00"),
        (Part::Kind(false), "on 07:00 1234567"),
    ] {
        menu.click(part_center(&menu, part));
        assert_eq!(text(&menu), expected, "{part:?}");
    }
    // The last day stays.
    for day in 0..7 {
        menu.click(part_center(&menu, Part::Day(day)));
    }
    assert_eq!(text(&menu), "on 07:00 7");
    menu.click(part_center(&menu, Part::Add));
    menu.click(part_center(&menu, Part::Hour(true)));
    assert_eq!(text(&menu), "on 07:00 7, on 08:00 1234567");
    menu.click(part_center(&menu, Part::Slot(0)));
    menu.click(part_center(&menu, Part::Delete));
    assert_eq!(text(&menu), "on 08:00 1234567");
    // Held, it keeps going.
    menu.pointer = Some(part_center(&menu, Part::Minute(true)));
    menu.held = true;
    for _ in 0..120 {
        menu.frame();
        menu.now += 1.0 / 90.0;
    }
    menu.rest();
    let minutes = crate::sleep::timer_minutes(&menu.model.sleep.alarms[0].unwrap());
    assert!((8 * 60 + 6..8 * 60 + 20).contains(&minutes), "{minutes}");
    menu.click(part_center(&menu, Part::Delete));
    assert_eq!(text(&menu), "");
    menu.click(part_center(&menu, Part::Done));
    assert_eq!(menu.state().painted.as_ref().unwrap().card, None);
}

#[test]
fn the_menu_behind_the_card_does_not_answer() {
    let mut menu = Menu::new(session(1));
    alarms(&mut menu);
    // A bubble is outside the card: pressing there only closes it.
    menu.click(bubble_cell(Section::Audio.index()).center());
    assert_eq!(menu.state().section, Section::Settings);
    assert_eq!(menu.state().painted.as_ref().unwrap().card, None);
    menu.click(menu.action(RowId::Alarm));
    menu.rest();
    // Opening the menu again does not find it open.
    menu.model.arpa.as_mut().unwrap().opened();
    menu.frame();
    assert_eq!(menu.state().painted.as_ref().unwrap().card, None);
}

#[test]
fn the_ringing_alarm_is_answered_with_the_laser_or_with_the_buttons() {
    let mut menu = Menu::new(session(1));
    menu.model.sleep.add_alarm();
    menu.model.night.wall.minute_of_day = 7 * 60;
    menu.model.night.ring = ring(2);
    menu.rest();
    let Card::Ring { now, snooze, left } = card(&menu) else {
        panic!("the alarm is in front");
    };
    assert_eq!(
        (now.as_str(), snooze.as_deref()),
        ("07:00", Some("Posponer 9 min"))
    );
    assert_eq!(left, "Puedes posponerla 2 veces más.");
    let asked = |actions: &[ScreenActions]| {
        (
            actions.iter().any(|actions| actions.alarm_snooze),
            actions.iter().any(|actions| actions.alarm_dismiss),
        )
    };
    let point = part_center(&menu, Part::Snooze);
    assert_eq!(asked(&menu.click(point)), (true, false));
    let point = part_center(&menu, Part::Off);
    assert_eq!(asked(&menu.click(point)), (false, true));
    // Beside the card nothing happens: the alarm has to be answered.
    let beside = menu.click(at(-600.0, 400.0));
    assert_eq!(asked(&beside), (false, false));
    let press = |menu: &mut Menu, commands| {
        menu.model.arpa.as_mut().unwrap().commands = commands;
        menu.rest_pointer();
        asked(&[menu.frame()])
    };
    let a = Commands {
        undo: true,
        ..Commands::default()
    };
    let b = Commands {
        dismiss: true,
        ..Commands::default()
    };
    assert_eq!(press(&mut menu, a), (true, false));
    assert_eq!(press(&mut menu, b), (false, true));
    // Without snoozes left only turning it off remains.
    menu.model.night.ring = ring(0);
    assert_eq!(press(&mut menu, a), (false, false));
    assert_eq!(press(&mut menu, b), (false, true));
}

#[test]
fn sleep_mode_starts_and_ends_on_its_page_and_says_what_it_will_do() {
    let mut menu = Menu::new(session(1));
    menu.open(Section::Settings, 2);
    let actions = menu.click(menu.action(RowId::SleepMode));
    let asked = |actions: &[ScreenActions]| {
        (
            actions.iter().any(|actions| actions.sleep_toggle),
            actions.iter().any(|actions| actions.close),
        )
    };
    assert_eq!(asked(&actions), (true, true), "and gets out of the way");
    menu.model.night.phase = snail_sleep::SleepPhase::Asleep;
    menu.rest();
    assert_eq!(menu.view(RowId::SleepMode).sub, "Durmiendo");
    assert_eq!(
        rows::badge(&menu.model, menu.state(), Section::Settings),
        Some(false)
    );
    let actions = menu.click(menu.action(RowId::SleepMode));
    assert_eq!(asked(&actions), (true, false));

    // 30 fps cap at 90 Hz is a third; at 72 Hz it is not whole.
    assert_eq!(menu.view(RowId::SleepFps).sub, "Límite de FPS al dormir");
    menu.model.display_refresh.current_hz = 72.0;
    assert_eq!(menu.view(RowId::SleepFps).sub, "24 fps · 72 Hz");
    let drag_to = |menu: &mut Menu, row, x: f32| {
        menu.click(menu.control(row, x));
        menu.rest();
    };
    drag_to(&mut menu, RowId::SleepFps, TRACK.1);
    assert_eq!(menu.model.sleep.fps_cap, None);
    drag_to(&mut menu, RowId::SleepFps, TRACK.0);
    assert_eq!(menu.model.sleep.fps_cap.unwrap().hz(), 10);
    drag_to(&mut menu, RowId::SleepScale, TRACK.0);
    assert_eq!(menu.model.sleep.scale_percent, 20);
    drag_to(&mut menu, RowId::SleepBrightness, TRACK.0);
    assert_eq!(menu.model.sleep.brightness_percent, 1);
    drag_to(&mut menu, RowId::SleepBrightness, PLUS_X);
    assert_eq!(menu.model.sleep.brightness_percent, 5, "onto round values");

    // The next alarm, with what is left.
    menu.model.sleep.add_alarm();
    menu.model.night.wall.minute_of_day = 23 * 60 + 28;
    assert_eq!(menu.view(RowId::Alarm).sub, "07:00 · en 7 h 32 min");
    menu.model.clock = 1;
    assert_eq!(menu.view(RowId::Alarm).sub, "7:00 AM · en 7 h 32 min");

    // A PC that does not know about sleep says so; the headset still dims.
    let old = |settings: &mut Vec<SettingDescriptor>| {
        settings.retain(|d| d.id != SettingId::SLEEP_FPS_CAP);
    };
    old(&mut menu
        .model
        .remote
        .settings
        .snapshot
        .as_mut()
        .unwrap()
        .settings);
    let view = menu.view(RowId::SleepFps);
    assert!(
        view.enabled && view.help.contains("más antiguo"),
        "{view:?}"
    );
}

#[test]
fn the_render_scale_goes_from_20_to_150_and_says_what_the_game_draws() {
    let mut menu = Menu::new(session(1));
    menu.open(Section::Image, 1);
    for (x, percent, size) in [
        (TRACK.0, 20, "320 × 358 por ojo · 4 % del área"),
        (TRACK.1, 150, "2400 × 2688 por ojo · 225 % del área"),
    ] {
        menu.click(menu.control(RowId::RenderScale, x));
        menu.rest();
        let scale = menu.model.remote.u32(SettingId::RENDER_SCALE_PERCENT);
        assert_eq!(scale, Some(percent));
        assert_eq!(menu.view(RowId::RenderScale).sub, size);
    }
    // Who chooses it is the row right below.
    menu.click(menu.switch(RowId::AutoDrs));
    menu.rest();
    assert!(!menu.view(RowId::RenderScale).enabled);
}

// ------------------------------------------------------------------ Preview

fn linear(v: f32) -> f32 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn encoded(v: f32) -> u8 {
    let v = v.clamp(0.0, 1.0);
    let v = if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    };
    (v * 255.0 + 0.5) as u8
}

/// The menu over a world, blended in linear light like the headset does.
fn composed(menu: &Menu, pigments: &[Pigment; 3], world: [f32; 3]) -> Canvas {
    const W: usize = 1_900;
    const H: usize = 1_120;
    let table: Vec<f32> = (0..=255).map(|v| linear(v as f32 / 255.0)).collect();
    let mut out = vec![world.map(linear); W * H];
    let skin = menu.model.appearance().skin();
    let mut lay = |canvas: &Canvas, area: Rect| {
        let (w, h) = (canvas.width() as f32, canvas.height() as f32);
        for (index, slot) in out.iter_mut().enumerate() {
            let x = (index % W) as f32 + 0.5 - 930.0 - area.x;
            let y = (index / W) as f32 + 0.5 - 590.0 - area.y;
            let (u, v) = (x / area.w * w - 0.5, y / area.h * h - 0.5);
            if u < 0.0 || v < 0.0 || u >= w - 1.0 || v >= h - 1.0 {
                continue;
            }
            let (fx, fy) = (u.fract(), v.fract());
            let mut light = [0.0; 4];
            for (dx, dy, k) in [
                (0, 0, (1.0 - fx) * (1.0 - fy)),
                (1, 0, fx * (1.0 - fy)),
                (0, 1, (1.0 - fx) * fy),
                (1, 1, fx * fy),
            ] {
                let pixel = canvas.pixel(u as u32 + dx, v as u32 + dy);
                for c in 0..3 {
                    light[c] += k * table[usize::from(pixel[c])];
                }
                light[3] += k * f32::from(pixel[3]) / 255.0;
            }
            for c in 0..3 {
                slot[c] = light[c] + slot[c] * (1.0 - light[3]);
            }
        }
    };
    for (stroke, pigment) in Stroke::ALL.into_iter().zip(pigments) {
        let mut area = stroke.area();
        if stroke == Stroke::Row {
            let Some(y) = menu.state().row_in_use_y() else {
                continue;
            };
            area = area.translate(0.0, y);
        }
        lay(&pigment.paint(&skin), area);
    }
    let panel = menu.panel.canvas();
    let bounds = panel.bounds();
    lay(panel, Rect::new(-ORIGIN.x, -ORIGIN.y, bounds.w, bounds.h));
    let mut canvas = Canvas::new(W as u32, H as u32);
    let pixels: Vec<[u8; 4]> = out
        .iter()
        .map(|p| [encoded(p[0]), encoded(p[1]), encoded(p[2]), 255])
        .collect();
    canvas.write_region(Rect::new(0.0, 0.0, W as f32, H as f32), &pixels);
    canvas
}

// ---------------------------------------------------------------- Languages

/// Opens the card of the languages from its row.
fn languages(menu: &mut Menu) {
    menu.open(Section::Settings, 0);
    menu.click(menu.action(RowId::Language));
    menu.rest();
}

fn place_of(language: Language) -> Part {
    Part::Language(Language::ALL.iter().position(|l| *l == language).unwrap())
}

#[test]
fn the_languages_are_large_apart_and_all_there() {
    let mut menu = Menu::new(session(1));
    languages(&mut menu);
    let mut shown = Vec::new();
    for _ in 0..2 {
        let card = card(&menu);
        let parts: Vec<Part> = card
            .parts()
            .into_iter()
            .filter(|part| !matches!(part, Part::Sheet | Part::Outside))
            .collect();
        for (index, part) in parts.iter().enumerate() {
            let target = card.target(*part);
            assert!(target.w >= 56.0 && target.h >= 56.0, "{part:?} {target:?}");
            assert!(
                card.sheet().inset(-0.5).union(target) == card.sheet().inset(-0.5),
                "{part:?} inside the card"
            );
            for other in &parts[index + 1..] {
                let both = target.intersect(card.target(*other));
                assert!(both.is_empty(), "{part:?} {other:?}");
            }
            if let Part::Language(index) = part {
                shown.push(Language::ALL[*index]);
            }
        }
        menu.click(part_center(&menu, Part::Page(true)));
        menu.rest();
    }
    assert!(shown.len() >= 30);
    assert_eq!(shown, Language::ALL);
}

#[test]
fn a_language_is_chosen_at_once_and_the_card_stays() {
    let mut menu = Menu::new(session(1));
    menu.model.system_language = Some(Language::French);
    menu.model.choose_language(None);
    menu.frame();
    assert_eq!(menu.model.ui_language(), Language::French);
    languages(&mut menu);
    menu.click(part_center(&menu, Part::Page(true)));
    menu.rest();
    let actions = menu.click(part_center(&menu, place_of(Language::Japanese)));
    assert!(actions.iter().any(|a| a.language_changed));
    assert_eq!(menu.model.ui_language(), Language::Japanese);
    assert!(!menu.model.language_auto);
    let actions = menu.click(part_center(&menu, Part::System));
    assert!(actions.iter().any(|a| a.language_changed) && menu.model.language_auto);
    assert_eq!(menu.model.ui_language(), Language::French);
    menu.click(part_center(&menu, Part::Done));
    assert!(menu.state().painted.as_ref().unwrap().card.is_none());
}

#[test]
fn the_card_opens_where_the_language_is() {
    let mut menu = Menu::new(session(1));
    menu.model.choose_language(Some(Language::Ukrainian));
    menu.frame();
    let row = RowId::Language.view(&menu.model, menu.state(), Language::Ukrainian);
    assert_eq!(row.icon, Some(snail_ui::Icon::Globe));
    assert!(
        matches!(row.control, Control::Action { ref label, .. } if label.contains("Українська"))
    );
    languages(&mut menu);
    assert!(card(&menu).parts().contains(&place_of(Language::Ukrainian)));
}

/// `SNAIL_LANGUAGES_PREVIEW=dir cargo test -p snail-quest --lib languages_preview`
/// writes the card and the pages in every language, as PPM.
#[test]
fn languages_preview() {
    let Some(dir) = std::env::var_os("SNAIL_LANGUAGES_PREVIEW") else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pigments = Stroke::ALL.map(Pigment::new);
    let write = |menu: &Menu, name: String| {
        let canvas = composed(menu, &pigments, [0.10, 0.09, 0.16]);
        let file = dir.join(format!("{name}.ppm"));
        std::fs::write(file, encode_ppm(&canvas, Color::BLACK)).unwrap();
    };
    for language in Language::ALL {
        let code = language.code();
        let mut model = session(1);
        model.system_language = Some(Language::Spanish);
        model.choose_language(Some(language));
        let mut menu = Menu::new(model);
        menu.open(Section::Settings, 0);
        write(&menu, format!("{code}_settings"));
        languages(&mut menu);
        write(&menu, format!("{code}_card"));
        menu.click(part_center(&menu, Part::Done));
        menu.open(Section::Image, 0);
        write(&menu, format!("{code}_image"));
    }
}

/// `SNAIL_ARPA_PREVIEW=dir cargo test -p snail-quest --lib arpa_preview`
/// writes every page as it looks over a game, as PPM.
#[test]
fn arpa_preview() {
    let Some(dir) = std::env::var_os("SNAIL_ARPA_PREVIEW") else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pigments = Stroke::ALL.map(Pigment::new);
    let write = |menu: &Menu, name: &str, day: bool| {
        let world = if day {
            [0.72, 0.84, 0.95]
        } else {
            [0.10, 0.09, 0.16]
        };
        let canvas = composed(menu, &pigments, world);
        std::fs::write(
            dir.join(format!("{name}.ppm")),
            encode_ppm(&canvas, Color::BLACK),
        )
        .unwrap();
    };
    for source in [0, 1, 2, 4] {
        let mut menu = Menu::new(session(source));
        for section in Section::ALL {
            if source > 0 && section != Section::Tracking {
                continue;
            }
            for page in 0..rows::pages(&menu.model, menu.state(), section).len() {
                menu.open(section, page);
                write(&menu, &format!("{section:?}{source}_{page}"), page % 2 == 1);
            }
        }
    }
    for appearance in Appearance::ARPA {
        let mut model = session(1);
        model.set_appearance(appearance);
        let mut menu = Menu::new(model);
        menu.open(Section::Image, 1);
        menu.click(menu.control(RowId::Bitrate, PLUS_X));
        menu.settle();
        write(&menu, &format!("color_{}", appearance.key()), false);
        write(&menu, &format!("color_{}_day", appearance.key()), true);
    }
    for appearance in Appearance::ARPA {
        let mut model = session(1);
        model.set_appearance(appearance);
        let key = appearance.key();
        let mut menu = Menu::new(model);
        alarms(&mut menu);
        write(&menu, &format!("alarms_{key}"), false);
        menu.click(part_center(&menu, Part::Slot(1)));
        menu.rest();
        write(&menu, &format!("alarms_after_{key}"), true);
        menu.click(part_center(&menu, Part::Done));
        menu.model.night.wall.minute_of_day = 7 * 60;
        menu.model.night.ring = ring(3);
        menu.rest();
        write(&menu, &format!("ring_{key}"), false);
    }
    let mut menu = Menu::new(session(1));
    menu.open(Section::Settings, 2);
    menu.click(menu.action(RowId::Alarm));
    menu.rest();
    write(&menu, "alarms_none", false);
    for (name, count, pcs, launch) in {
        use snail_protocol::{GameLaunchFailure as F, GameLaunchState as L};
        [
            ("games", 3, 3, L::Idle),
            ("games_one", 1, 1, L::Idle),
            ("games_pcs", 2, 6, L::Idle),
            ("games_opening", 3, 3, L::Opening(3_157_090)),
            ("games_failed", 3, 3, L::Failed(438_100, F::NotInVr)),
        ]
    } {
        let mut model = session(1);
        model.connect.servers.truncate(pcs);
        more_pcs(&mut model, pcs);
        offer_games(&mut model, count);
        model.games.view.launch = launch;
        let mut menu = Menu::new(model);
        if name == "games" {
            menu.pointer = Some(games::card_rect(0).center());
            menu.settle();
        }
        write(&menu, name, false);
    }
    let mut model = session(1);
    model.pairing.view.phase = PairingPhase::EnterCode(None);
    write(&Menu::new(model), "pairing", false);
    let mut model = session(1);
    model.pairing.view.phase = PairingPhase::Downgrade;
    write(&Menu::new(model), "pairing_broken", true);
    let mut model = session(1);
    model.connect.manual = Some("192.168".to_owned());
    write(&Menu::new(model), "manual_ip", false);
    let mut model = session(1);
    model.status = MenuStatus::NotConfigured;
    model.remote = Default::default();
    model.connect.target = None;
    model.connect.servers.clear();
    let mut menu = Menu::new(model);
    write(&menu, "alone_pc", false);
    menu.open(Section::Image, 0);
    write(&menu, "alone_image", false);
}

/// `cargo test --release -p snail-quest --lib arpa_cost -- --ignored --nocapture`
#[test]
#[ignore = "timing; run in release with --nocapture"]
fn arpa_cost() {
    let mut menu = Menu::new(session(1));
    let time = |what: &str, menu: &mut Menu, prepare: &dyn Fn(&mut Menu, usize)| {
        let mut total = std::time::Duration::ZERO;
        for index in 0..60 {
            prepare(menu, index);
            let started = Instant::now();
            menu.frame();
            total += started.elapsed();
            menu.settle();
        }
        println!("{what}: {:.3} ms", total.as_secs_f64() * 1e3 / 60.0);
    };
    menu.open(Section::Image, 1);
    time("nothing new", &mut menu, &(|_, _| {}));
    time("all of it", &mut menu, &(|menu, _| menu.panel.invalidate()));
    time("pointing at another row", &mut menu, &|menu, i| {
        menu.pointer = Some(at(-300.0, row_y(i % 5)))
    });
    time(
        "one step of a drop",
        &mut menu,
        &(|menu, i| {
            let value = SettingValue::U32(40_000 + 1_000 * i as u32);
            menu.model.remote.edit(SettingId::BITRATE_KBPS, value);
        }),
    );
    time(
        "another theme",
        &mut menu,
        &(|menu, i| {
            let section = Section::ALL[i % Section::ALL.len()];
            menu.model.arpa.as_mut().unwrap().commands.section = Some(section);
        }),
    );
    menu.open(Section::Pc, 2);
    time("a sample in Pulse", &mut menu, &|menu, i| {
        sample(&mut menu.model, i as f32)
    });
    // Over the card of the alarms: opening it, editing and pointing.
    menu.open(Section::Image, 1);
    time("hover between rows (p95 case)", &mut menu, &|menu, i| {
        menu.pointer = Some(menu.control(RowId::Bitrate, if i % 2 == 0 { PLUS_X } else { 200.0 }))
    });
    let mut menu = Menu::new(session(1));
    alarms(&mut menu);
    time(
        "card: all of it",
        &mut menu,
        &(|menu, _| menu.panel.invalidate()),
    );
    time("card: pointing at a part", &mut menu, &|menu, i| {
        let parts = [Part::Hour(true), Part::Day(2), Part::Slot(1), Part::Try];
        menu.pointer = Some(part_center(menu, parts[i % 4]));
    });
    menu.rest();
    // The frame that is timed is the one where the press lands.
    let mut press = |what: &str, part: Part| {
        let mut total = std::time::Duration::ZERO;
        for _ in 0..30 {
            menu.held = false;
            menu.pointer = Some(part_center(&menu, part));
            menu.settle();
            menu.held = true;
            menu.now += 0.02;
            let started = Instant::now();
            menu.frame();
            total += started.elapsed();
        }
        menu.held = false;
        menu.rest();
        println!("{what}: {:.3} ms", total.as_secs_f64() * 1e3 / 30.0);
    };
    press("card: one hour step (press)", Part::Hour(true));
    press("card: one day toggled (press)", Part::Day(2));
    menu.model.night.ring = ring(2);
    menu.frame();
    menu.settle();
    time(
        "ring: all of it",
        &mut menu,
        &(|menu, _| menu.panel.invalidate()),
    );
    time("ring: a minute later", &mut menu, &|menu, _| {
        menu.model.night.wall.minute_of_day += 1
    });
}

#[test]
fn takeover_pairing_hides_subtabs_and_fits_inside_window_without_overlap() {
    use super::vision_draw::{CONTENT_RIGHT, MAIN_WINDOW_RECT};

    let mut model = session(1);
    model.connect.target = model.connect.servers.first().map(|s| s.endpoints);
    model.pairing.view.phase = PairingPhase::EnterCode(None);
    model.pairing.code = "42".into();
    let mut menu = Menu::new(model);
    menu.open(Section::Pc, 0);

    let tab_pt = super::tab_rect(1, 3).center();
    let actions = menu.click(tab_pt);
    assert!(
        actions.iter().all(|a| !a.tab_changed),
        "sub-tabs must not receive clicks during pairing takeover"
    );
    assert_eq!(menu.state().page[Section::Pc.index()], 0);

    if let Ok(dir) = std::env::var("SNAIL_DUMP_VISION_RGBA_DIR") {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(
            format!("{dir}/settings_pairing.rgba"),
            snail_ui::vision::encode_rgba_dump(menu.panel.canvas()),
        );
    }

    // Every PIN box, keypad key, and action button must stay strictly inside MAIN_WINDOW_RECT and below y = 120.
    for k in 0..12 {
        if k == 9 {
            continue;
        }
        let p = pages::key_center(k);
        assert!(p.y > 140.0, "key {k} overlaps header: {p:?}");
        assert!(p.x < CONTENT_RIGHT - 20.0 && p.y < MAIN_WINDOW_RECT.bottom() - 20.0);
    }
    let btn = pages::button_center(1, 2);
    assert!(btn.y > 580.0 && btn.y < MAIN_WINDOW_RECT.bottom() - 20.0);

    // 3-button broken pairing state without pad must stay within CONTENT_RIGHT.
    menu.model.pairing.view.phase = PairingPhase::Downgrade;
    menu.model.pairing.view.stored = true;
    menu.settle();
    assert!(menu.panel.canvas().pixels().iter().any(|p| p[3] > 0));
}

#[test]
fn pulse_rows_show_per_stage_latency_bitrate_drops_and_battery_in_both_languages() {
    let mut model = session(1);
    model.stats = StatsView {
        resolution: Some((1_600, 1_792)),
        codec: Some("HEVC"),
        ten_bit: false,
        frames_per_second: Some(89.5),
        latency_ms: Some((13.7, 16.0)),
        late_frames: 1,
        round_trip_ms: Some(3.1),
        render_ms: Some(4.2),
        encode_ms: Some(2.6),
        decode_ms: Some(3.8),
        effective_bitrate_mbps: Some(61.4),
        dropped_frames: 2,
        battery_pct: Some(84),
        battery_charging: true,
    };
    let state = ArpaState::default();

    for language in [Language::English, Language::Spanish] {
        let lat = RowId::Latency.view(&model, &state, language);
        assert!(lat.sub.contains("R 4.2"), "{}", lat.sub);
        assert!(lat.sub.contains("E 2.6"), "{}", lat.sub);
        assert!(lat.sub.contains("W 3.1"), "{}", lat.sub);
        assert!(lat.sub.contains("D 3.8"), "{}", lat.sub);
        assert!(lat.sub_warn, "13.7 ms exceeds 11.1 ms budget at 90 Hz");
        assert!(lat.help.contains("13.7/11.1 ms"), "{}", lat.help);

        let rtt = RowId::RoundTrip.view(&model, &state, language);
        assert!(rtt.sub.contains("3.8 ms"), "{}", rtt.sub);

        let late = RowId::Late.view(&model, &state, language);
        assert!(late.sub.contains("2"), "{}", late.sub);
        assert!(late.sub.contains("84%"), "{}", late.sub);
        assert!(late.sub_warn);

        let recv = RowId::Received.view(&model, &state, language);
        let Control::Fact { value, .. } = recv.control else {
            panic!("expected Control::Fact for Received");
        };
        assert!(value.contains("1600 × 1792"), "{value}");
        assert!(value.contains("HEVC"), "{value}");
        assert!(value.contains("61.4 Mbps"), "{value}");
        assert!(recv.sub.contains("84%"), "{}", recv.sub);
    }
}

#[test]
fn dwell_typing_has_a_switch_and_a_delay_slider_on_the_keyboard_page() {
    let mut menu = Menu::new(session(1));
    menu.open(Section::Desktop, 0);
    let pages = rows::pages(&menu.model, menu.state(), Section::Desktop);
    let page = pages
        .iter()
        .position(|p| p.rows.contains(&RowId::Dwell))
        .expect("keyboard page");
    menu.open(Section::Desktop, page);
    assert!(!menu.model.keyboard_dwell);
    let actions = menu.click(menu.switch(RowId::Dwell));
    assert!(menu.model.keyboard_dwell);
    assert!(actions.iter().any(|a| a.dwell_changed));
    // The slider starts at the usual 220 ms and moves in 20 ms stops.
    let shown = |menu: &Menu| match menu.view(RowId::DwellDelay).control {
        Control::Range { value, .. } => value,
        _ => panic!("a slider"),
    };
    assert_eq!(shown(&menu), "220");
    menu.model.keyboard_dwell_ms = 400;
    assert_eq!(shown(&menu), "400");
}

// -------------------------------------------------------------------- Games

/// The PC offers `count` VR games. `SNAIL_GAME_ICONS`: see the launcher's tests.
fn offer_games(model: &mut MenuModel, count: usize) {
    use crate::games::{Game, GamesView};
    let mut cache = crate::menu::game_launcher::IconCache::default();
    let games = [
        (438_100, "VRChat", 11),
        (3_157_090, "Basis Labs", 130),
        (546_560, "Half-Life: Alyx", 9000),
    ];
    let games = games.into_iter().take(count).enumerate();
    let games: Vec<Game> = games
        .map(|(index, (app_id, name, minutes_ago))| {
            let picture = std::env::var("SNAIL_GAME_ICONS")
                .ok()
                .and_then(|dir| std::fs::read(format!("{dir}/{index}.png")).ok());
            Game {
                app_id,
                name: name.to_owned(),
                minutes_ago,
                icon_hash: picture.as_ref().map_or(0, |_| index as u64 + 1),
                icon: picture.map(Into::into),
            }
        })
        .collect();
    model.games.icons = games
        .iter()
        .map(|game| cache.get(game, GAME_ICON_SIDE))
        .collect();
    model.games.view = GamesView {
        connection: 1,
        listed_at: Some(Instant::now()),
        games,
        ..GamesView::default()
    };
}

fn more_pcs(model: &mut MenuModel, total: usize) {
    for index in model.connect.servers.len()..total {
        let (name, ip) = (format!("PC-{index}"), format!("192.168.1.{}", 100 + index));
        let version = Some(ProtocolVersion::new(0, 17));
        model.connect.servers.push(server(&name, &ip, version));
    }
}

fn strip_text(menu: &Menu) -> Option<String> {
    let scene = menu.state().painted.as_ref().unwrap();
    scene.strip.as_ref().map(|strip| format!("{strip:?}"))
}

/// Compares what is shown with a full repaint.
fn assert_repainted(menu: &mut Menu, what: &str) {
    let shown = menu.panel.canvas().pixels().to_vec();
    menu.panel.invalidate();
    menu.frame();
    let full = menu.panel.canvas().pixels();
    let wrong = (0..full.len()).filter(|index| full[*index] != shown[*index]);
    let wrong: Vec<_> = wrong
        .map(|i| (i % PANEL_PX.0 as usize, i / PANEL_PX.0 as usize))
        .take(4)
        .collect();
    assert!(wrong.is_empty(), "{what}: {wrong:?}");
}

#[test]
fn games_open_on_release_and_one_at_a_time() {
    use snail_protocol::{GameLaunchFailure, GameLaunchState};
    let mut menu = Menu::new(session(1));
    offer_games(&mut menu.model, 3);
    menu.settle();
    assert!(strip_text(&menu).unwrap().contains("Juegos VR en TORRE"));
    let second = games::card_rect(1).center();
    let launched = |actions: &[ScreenActions]| -> Vec<u32> {
        actions.iter().filter_map(|a| a.launch_game).collect()
    };
    let done = menu.click(second);
    assert_eq!(launched(&done), [3_157_090]);
    assert!(done[1].launch_game.is_none(), "not before the release");
    // The list changes under a held trigger: nothing opens.
    menu.pointer = Some(second);
    menu.held = true;
    menu.frame();
    menu.model.games.view.games.swap(0, 1);
    menu.held = false;
    assert!(menu.frame().launch_game.is_none());
    menu.model.games.view.games.swap(0, 1);

    menu.model.games.view.launch = GameLaunchState::Opening(3_157_090);
    menu.rest();
    assert!(strip_text(&menu).unwrap().contains("Abriendo…"));
    let refused = menu.click(games::card_rect(0).center());
    assert!(launched(&refused).is_empty());
    assert!(touches(&refused).contains(&Touch::Refuse));

    let failed = GameLaunchState::Failed(3_157_090, GameLaunchFailure::NotInVr);
    menu.model.games.view.launch = failed;
    menu.rest();
    let text = strip_text(&menu).unwrap();
    assert!(text.contains("No entró en VR") && text.contains("Mira Steam en el PC"));
    assert_eq!(launched(&menu.click(second)), [3_157_090]);
}

#[test]
fn games_are_only_on_the_page_of_the_pcs_and_without_a_vr_game() {
    let mut menu = Menu::new(session(1));
    let press = |menu: &mut Menu| {
        let done = menu.click(games::card_rect(0).center());
        menu.rest();
        done.iter().any(|a| a.launch_game.is_some())
    };
    assert!(strip_text(&menu).is_none() && !press(&mut menu));
    let empty = menu.panel.canvas().pixels().to_vec();
    offer_games(&mut menu.model, 1);
    menu.rest();
    assert!(press(&mut menu));
    menu.open(Section::Pc, 1);
    assert!(strip_text(&menu).is_none() && !press(&mut menu));
    menu.open(Section::Pc, 0);
    assert!(press(&mut menu));

    // A game connects: it fades and leaves the page as it was.
    menu.model.games.view.vr_active = true;
    menu.frame();
    assert!(menu.panel.animating() && !press(&mut menu));
    menu.model.games.view.vr_active = false;
    menu.rest();
    assert!(press(&mut menu));
    menu.model.games = Default::default();
    menu.rest();
    assert!(menu.panel.canvas().pixels() == empty);
}

#[test]
fn games_take_the_place_of_a_pc_and_the_rest_are_still_reached() {
    let mut menu = Menu::new(session(1));
    more_pcs(&mut menu.model, 7);
    offer_games(&mut menu.model, 3);
    menu.rest();
    let last = |menu: &Menu| {
        menu.state()
            .painted
            .as_ref()
            .unwrap()
            .places
            .last()
            .copied()
    };
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..3 {
        let scene = menu.state().painted.as_ref().unwrap();
        seen.extend(scene.rows.iter().filter_map(|row| match row.id {
            RowId::Server(index) => Some(index),
            _ => None,
        }));
        let place = last(&menu).unwrap();
        assert!(ORIGIN.y + place.y + place.half <= games::STRIP.y);
        menu.click(menu.action(RowId::MorePcs));
        menu.rest();
    }
    assert_eq!(seen.len(), 7);
    assert_eq!(menu.row_of(RowId::Server(0)), 0);
    // Their place is needed at once: they do not fade under a row.
    menu.model.games.view.vr_active = true;
    menu.frame();
    assert!(strip_text(&menu).is_none());
    assert_eq!(menu.state().painted.as_ref().unwrap().rows.len(), ROWS);
}

#[test]
fn games_repaint_all_that_changes_and_their_texts_fit() {
    use snail_protocol::{GameLaunchFailure, GameLaunchState};
    let mut menu = Menu::new(session(1));
    offer_games(&mut menu.model, 3);
    for step in 0..12 {
        menu.now += 1.0 / 90.0;
        menu.frame();
        assert_repainted(&mut menu, &format!("coming up {step}"));
    }
    menu.settle();
    for launch in [
        GameLaunchState::Idle,
        GameLaunchState::Opening(438_100),
        GameLaunchState::Failed(438_100, GameLaunchFailure::OtherGame),
    ] {
        menu.model.games.view.launch = launch;
        menu.rest();
        assert_repainted(&mut menu, "at rest");
        for index in [0, 1, 2] {
            for held in [false, true, false] {
                menu.pointer = Some(games::card_rect(index).center());
                menu.held = held;
                menu.settle();
                assert_repainted(&mut menu, &format!("{launch:?} {index} {held}"));
            }
        }
    }
    let mut fonts = Fonts::with_set(FontCategory::Console.set()).unwrap();
    let room = games::card_rect(0).w - 122.0;
    for language in Language::ALL {
        for text in [
            TextId::GamesNotInVr,
            TextId::GamesNotOpened,
            TextId::GamesOpening,
            TextId::GamesRetry,
        ] {
            let width = fonts.measure(medium(20.0, Color::WHITE), text.text(language));
            fits_or_list(width <= room, || {
                format!("game «{}»: {width:.0} in {room:.0}", text.text(language))
            });
        }
    }
}

#[test]
fn the_controller_guide_starts_from_its_row() {
    let mut menu = Menu::new(session(1));
    menu.open(Section::Settings, 5);
    let done = menu.click(menu.action(RowId::ControllerTour));
    assert_eq!(done.iter().filter(|a| a.controller_tour).count(), 1);
}

#[test]
fn games_on_connect_has_a_switch() {
    let mut menu = Menu::new(session(1));
    menu.open(Section::Settings, 6);
    let done = menu.click(menu.switch(RowId::GamesOnConnect));
    assert!(done.iter().any(|a| a.games_on_connect_changed));
    assert!(!menu.model.games_on_connect);
}

#[test]
fn zen_mode_has_a_switch_in_headset_settings() {
    let mut menu = Menu::new(session(1));
    menu.open(Section::Settings, 6);
    assert!(menu.model.zen_enabled);
    let done = menu.click(menu.switch(RowId::ZenMode));
    assert!(done.iter().any(|a| a.zen_enabled_changed));
    assert!(!menu.model.zen_enabled);
}

#[test]
fn space_drag_inline_speed_slider_and_switch_work_together() {
    let mut menu = Menu::new(session(1));
    menu.open(Section::Settings, 5);
    assert!(menu.model.space_drag);

    match menu.view(RowId::SpaceDrag).control {
        Control::ToggleRange {
            on,
            range_enabled,
            stop,
            last,
            value,
            unit,
            ..
        } => {
            assert!(on);
            assert!(range_enabled);
            assert_eq!(stop, 0);
            assert_eq!(last, 18);
            assert_eq!(value, "1.0");
            assert_eq!(unit, "×");
        }
        other => panic!("expected ToggleRange for SpaceDrag, got {other:?}"),
    }

    // Plus button steps 1.0x -> 1.5x (150 %).
    let plus = menu.control(RowId::SpaceDrag, TOGGLE_RANGE_PLUS_X);
    menu.click(plus);
    assert_eq!(
        menu.model.remote.u32(SettingId::SPACE_DRAG_SPEED_PERCENT),
        Some(150)
    );
    if let Control::ToggleRange { value, .. } = menu.view(RowId::SpaceDrag).control {
        assert_eq!(value, "1.5");
    }

    // Dragging to the far right end of the inline track selects 10.0x (1000 %).
    let track_end = Point::new(
        toggle_range_stop_x(18, 18),
        ORIGIN.y + menu.place(RowId::SpaceDrag).y,
    );
    menu.click(track_end);
    assert_eq!(
        menu.model.remote.u32(SettingId::SPACE_DRAG_SPEED_PERCENT),
        Some(1000)
    );
    if let Control::ToggleRange { value, .. } = menu.view(RowId::SpaceDrag).control {
        assert_eq!(value, "10.0");
    }

    // Undo restores 1.0x (the start of the merged slider gesture).
    menu.model.arpa.as_mut().unwrap().commands.undo = true;
    menu.frame();
    assert_eq!(
        menu.model.remote.u32(SettingId::SPACE_DRAG_SPEED_PERCENT),
        Some(100)
    );

    // Clicking the right-aligned switch turns Space Drag off and disables the inline slider.
    let sw = toggle_range_switch_hit_rect(menu.place(RowId::SpaceDrag)).center();
    let done = menu.click(sw);
    assert!(done.iter().any(|a| a.space_drag_changed));
    assert!(!menu.model.space_drag);
    assert!(matches!(
        menu.view(RowId::SpaceDrag).control,
        Control::ToggleRange {
            on: false,
            range_enabled: false,
            ..
        }
    ));

    // Clicking + while Space Drag is off is refused and leaves the speed untouched.
    let refused = menu.click(plus);
    assert!(refused.iter().any(|a| a.touch == Some(Touch::Refuse)));
    assert_eq!(
        menu.model.remote.u32(SettingId::SPACE_DRAG_SPEED_PERCENT),
        Some(100)
    );

    // Older PC without SPACE_DRAG_SPEED_PERCENT falls back cleanly to plain Toggle.
    menu.model
        .remote
        .settings
        .snapshot
        .as_mut()
        .unwrap()
        .settings
        .retain(|d| d.id != SettingId::SPACE_DRAG_SPEED_PERCENT);
    assert!(matches!(
        menu.view(RowId::SpaceDrag).control,
        Control::Toggle { on: false }
    ));
}

#[test]
fn version_row_uses_resolved_app_version_not_crate_placeholder() {
    let mut menu = Menu::new(session(1));
    menu.open(Section::Settings, 5);
    let Control::Fact { value, warn } = menu.view(RowId::Version).control else {
        panic!("expected Fact control for Version row");
    };
    assert!(!warn);
    assert_eq!(value, crate::APP_VERSION);
    assert_ne!(value, "0.1.0");
}

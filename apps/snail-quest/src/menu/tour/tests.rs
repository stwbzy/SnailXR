use std::time::Duration;

use snail_core::{touch_plus_buttons as buttons, ClockDomain, TimestampNs};
use snail_openxr_client::{OverlayClient, OverlayFrameInput, OverlayFrameOutput};
use snail_ui::Fonts;

use super::super::{MenuLinks, MenuOverlay, MenuSetup};
use super::*;
use crate::desktop::DesktopHandle;
use crate::settings::{MenuHold, QuestSettings};

const FRAME_MS: u64 = 11;

/// A user going through the guide, over a PC that must hear nothing of it.
struct Walk {
    menu: MenuOverlay,
    desktop: DesktopHandle,
    ms: u64,
    frame: OverlayFrameInput,
    out: OverlayFrameOutput,
}

impl Walk {
    fn new(settings: QuestSettings, connected: bool) -> Self {
        let desktop = DesktopHandle::default();
        desktop.begin_session(true);
        desktop.set_pointer_available(true);
        desktop.set_showing(Some(1));
        let mut menu = MenuOverlay::new(MenuSetup {
            settings: QuestSettings {
                menu_hold: MenuHold::from_seconds(1.0).unwrap(),
                ..settings
            },
            settings_dir: None,
            links: Some(MenuLinks {
                connection: crate::connection::ConnectionStatusHandle::new(None),
                remote: crate::remote_settings::RemoteSettingsHandle::default(),
                target: crate::connection::ServerTargetHandle::new(None),
                discovery: None,
                video: None,
                desktop: Some(desktop.clone()),
                overlay_ex: None,
                pairing: None,
            }),
            open_at_start: false,
            battery: None,
        })
        .unwrap();
        menu.connected_host_name = connected.then(|| "PC".to_owned());
        let hand = |x: f32| RigidPose {
            position: [x, 1.25, -0.35],
            orientation: geometry::pitch_rotation(-1.2),
        };
        let frame = OverlayFrameInput {
            display_time: TimestampNs::new(ClockDomain::Headset, 0),
            reference_space_generation: ReferenceSpaceGeneration::INITIAL,
            focused: true,
            head: Some(RigidPose {
                position: [0.0, 1.6, 0.0],
                orientation: [0.0, 0.0, 0.0, 1.0],
            }),
            aim: [Some(hand(-0.2)), Some(hand(0.2))],
            inputs: [Some(ControllerInputSnapshot::ZERO); 2],
            display_refresh: snail_openxr_client::DisplayRefresh::new(90.0, &[90.0]),
            desktop_shape: None,
            grip: [None; 2],
            goo_available: false,
            opacity_available: true,
            optical_hands: [None; 2],
            glass_blur_gpu_us: 0,
            glass_blur_source: false,
            android_gamepad: None,
        };
        Self {
            menu,
            desktop,
            ms: 1_000,
            frame,
            out: OverlayFrameOutput::default(),
        }
    }

    fn first_time() -> Self {
        Self::new(
            QuestSettings {
                controller_tour_pending: true,
                ..QuestSettings::default()
            },
            true,
        )
    }

    /// Up and welcoming.
    fn welcomed() -> Self {
        let mut walk = Self::first_time();
        walk.run(1_700);
        walk.wait_for_pictures();
        walk.run(700);
        assert_eq!(walk.phase(), Some(Phase::Welcome));
        assert!(walk.tour().covers());
        walk
    }

    fn at(lesson: Lesson) -> Self {
        let mut walk = Self::welcomed();
        let rest = walk.frame.aim;
        walk.aim(RIGHT, Self::on_card(art::START));
        walk.run(60);
        walk.pull(RIGHT);
        walk.frame.aim = rest;
        for _ in 0..lesson.index() {
            walk.tap(RIGHT, buttons::A);
            walk.run(200);
        }
        // Fades and slides settle.
        walk.run(1_500);
        assert_eq!(walk.phase(), Some(Phase::Lesson(lesson)));
        walk
    }

    fn tour(&self) -> &Tour {
        self.menu.tour.running().expect("the guide is up")
    }

    fn tour_mut(&mut self) -> &mut Tour {
        self.menu.tour.running.as_deref_mut().unwrap()
    }

    fn phase(&self) -> Option<Phase> {
        self.menu.tour.running().map(|tour| tour.phase)
    }

    fn wait_for_pictures(&mut self) {
        for _ in 0..2_000 {
            self.step();
            if self.tour().fade > 0.0 {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the guide was never painted");
    }

    fn step(&mut self) {
        let was_up = self.menu.tour.running().is_some_and(|tour| tour.fade > 0.0);
        self.ms += FRAME_MS;
        self.frame.display_time = TimestampNs::new(ClockDomain::Headset, self.ms * 1_000_000);
        self.out = OverlayFrameOutput {
            forwarded_inputs: self.frame.inputs,
            ..OverlayFrameOutput::default()
        };
        self.menu.frame(&self.frame, &mut self.out);
        if was_up {
            for hand in self.out.forwarded_inputs.iter().flatten() {
                assert_eq!(hand.buttons_pressed, 0, "a button reached the PC");
                assert_eq!((hand.trigger, hand.grip), (0.0, 0.0));
                assert_eq!(hand.thumbstick, [0.0; 2]);
            }
            assert!(self.desktop.take_pointer_motion().is_none());
            assert!(!matches!(
                self.desktop.take_pointer_button(),
                Some((_, true))
            ));
            assert!(self.desktop.take_pointer_scroll().is_none());
            assert!(!matches!(self.desktop.take_key_event(), Some((_, true))));
            assert!(self.desktop.take_workspace_select().is_none());
            assert!(self.desktop.take_selection().is_none());
        }
    }

    fn run(&mut self, ms: u64) {
        for _ in 0..ms.div_ceil(FRAME_MS) {
            self.step();
        }
    }

    fn hand(&mut self, hand: usize) -> &mut ControllerInputSnapshot {
        self.frame.inputs[hand].as_mut().unwrap()
    }

    fn press(&mut self, hand: usize, button: u64, ms: u64) {
        self.hand(hand).buttons_pressed |= button as u16;
        self.run(ms);
        self.hand(hand).buttons_pressed &= !(button as u16);
        self.step();
    }

    fn tap(&mut self, hand: usize, button: u64) {
        self.press(hand, button, 110);
    }

    fn pull(&mut self, hand: usize) {
        self.hand(hand).trigger = 1.0;
        self.run(120);
        self.hand(hand).trigger = 0.0;
        self.run(40);
    }

    /// Points a hand at a place of the guide's space.
    fn aim(&mut self, hand: usize, to: Vec3) {
        let (anchor, _) = self.tour().anchor.unwrap();
        let from = [if hand == RIGHT { 0.2 } else { -0.2 }, -0.3, -0.35];
        let pose = RigidPose {
            position: from,
            orientation: pointing(from, to),
        };
        self.frame.aim[hand] = Some(compose(anchor, pose));
    }

    fn on_card(rect: snail_ui::Rect) -> Vec3 {
        let (pose, size) = Tour::card_quad();
        let at = rect.center();
        on_quad(pose, size, [at.x, at.y], CARD_PX)
    }

    fn on_screen(&self, uv: [f32; 2]) -> Vec3 {
        let (pose, size) = self.tour().screen_quad();
        on_quad(pose, size, uv, [1, 1])
    }

    /// Runs until `phase`, or fails.
    fn until(&mut self, phase: Option<Phase>, ms: u64) {
        for _ in 0..ms / FRAME_MS {
            if self.phase() == phase {
                return;
            }
            self.step();
        }
        panic!("still {:?}, not {phase:?}", self.phase());
    }

    fn done(&self) -> bool {
        self.tour().done_at.is_some()
    }
}

#[test]
fn a_new_headset_gets_the_guide_once_it_is_connected() {
    let mut walk = Walk::first_time();
    walk.menu.connected_host_name = None;
    walk.run(4_000);
    assert_eq!(walk.phase(), None);
    walk.menu.connected_host_name = Some("PC".to_owned());
    walk.run(1_000);
    assert_eq!(walk.phase(), None, "the connection has to hold");
    walk.run(1_000);
    assert_eq!(walk.phase(), Some(Phase::Welcome));

    let mut known = Walk::new(QuestSettings::default(), true);
    known.run(6_000);
    assert_eq!(known.phase(), None);
    // From System it comes at any time, connected or not.
    known.menu.connected_host_name = None;
    known.menu.tour.request();
    known.run(50);
    known.wait_for_pictures();
    assert_eq!(known.phase(), Some(Phase::Welcome));
}

#[test]
fn every_lesson_ends_with_its_own_gesture() {
    let mut walk = Walk::welcomed();
    walk.aim(RIGHT, Walk::on_card(art::START));
    walk.run(60);
    walk.pull(RIGHT);
    assert_eq!(walk.phase(), Some(Phase::Lesson(Lesson::Menu)));
    walk.run(900);

    // 1. The menu, with the user's own hold.
    walk.press(RIGHT, buttons::THUMBSTICK_CLICK, 500);
    assert!(!walk.menu.open);
    assert!(walk.tour().clock < walk.tour().hint_until, "too short");
    walk.press(RIGHT, buttons::THUMBSTICK_CLICK, 1_150);
    assert!(walk.menu.open);
    walk.run(400);
    assert!(walk.menu.open);
    let sky = walk.out.sky.as_ref().unwrap().scenery.len();
    let drawn = walk.out.quads.len() + walk.out.foreground_quads.len();
    assert!(1 + sky + drawn < 16, "{drawn} with the menu open");
    walk.press(RIGHT, buttons::THUMBSTICK_CLICK, 1_150);
    assert!(!walk.menu.open);
    walk.until(Some(Phase::Lesson(Lesson::Monitor)), 2_000);

    // 2. The monitor. A long press is another function.
    walk.run(600);
    walk.press(LEFT, buttons::MENU, 700);
    assert!(!walk.tour().screen_on);
    walk.run(300);
    walk.tap(LEFT, buttons::MENU);
    walk.run(500);
    assert!(walk.tour().screen_on);
    walk.until(Some(Phase::Lesson(Lesson::Move)), 2_000);

    // 3. The screen follows the hand, then the stick.
    walk.run(900);
    walk.aim(RIGHT, walk.on_screen([0.5, 0.5]));
    walk.run(60);
    walk.hand(RIGHT).grip = 1.0;
    walk.run(60);
    assert!(walk.tour().grab.is_some());
    walk.aim(RIGHT, [0.5, -0.05, -1.3]);
    walk.run(120);
    assert!(walk.tour().second);
    assert!(!walk.done());
    walk.hand(RIGHT).thumbstick = [0.0, 1.0];
    walk.run(400);
    assert!(walk.done());
    *walk.hand(RIGHT) = ControllerInputSnapshot::ZERO;
    walk.until(Some(Phase::Lesson(Lesson::Workspaces)), 2_000);

    // 4. The real dock: the edge brings it out, resting on a number switches.
    walk.run(900);
    assert!(!walk.menu.workspace_dock_dwell);
    walk.aim(RIGHT, walk.on_screen([0.985, 0.5]));
    walk.run(700);
    assert!(walk.tour().dock_frame.accepts_input);
    let card = workspace_dock::layout(&walk.tour().workspaces())[1];
    let (pose, size, _) = DockPlacement::beside(walk.tour().screen_shape())
        .quad(1.0)
        .unwrap();
    let at = card.rect.center();
    let pixels = [workspace_dock::DOCK_WIDTH, workspace_dock::DOCK_HEIGHT];
    walk.aim(RIGHT, on_quad(pose, size, [at.x, at.y], pixels));
    walk.run(1_500);
    assert_eq!(walk.tour().workspace, 2);
    assert!(walk.done());
    assert!(walk.menu.workspace_dock_dwell, "learnt: it stays on");
    walk.until(Some(Phase::Lesson(Lesson::Typing)), 4_000);

    // 5. The pencil, and four letters with no trigger.
    walk.run(1_200);
    assert!(!walk.menu.keyboard.dwell_enabled());
    let stage = walk.tour();
    let (keys, keys_size) = stage.keyboard_quad();
    let on_keys = |at: Point| on_quad(keys, keys_size, [at.x, at.y], Tour::KEYBOARD_PX);
    let pencil = keyboard::top_bar_buttons(keyboard::KeyboardMode::Pc)
        .into_iter()
        .find(|(_, action)| *action == KeyboardTopAction::ToggleDwell)
        .map(|(rect, _)| on_keys(rect.center()))
        .unwrap();
    let letters = [
        keyboard::KEY_H,
        keyboard::KEY_O,
        keyboard::KEY_L,
        keyboard::KEY_A,
    ]
    .map(|code| {
        let layout = keyboard::build_layout_for(false);
        let key = layout
            .iter()
            .find(|key| key.kind == keyboard::KeyKind::Normal(code));
        on_keys(key.unwrap().rect.center())
    });
    walk.aim(RIGHT, pencil);
    walk.run(1_500);
    assert!(!walk.tour().second, "resting on the pencil does nothing");
    walk.pull(RIGHT);
    assert!(walk.tour().second);
    walk.run(1_500);
    assert!(walk.tour().second, "nor does it turn it off again");
    for letter in letters {
        walk.aim(RIGHT, letter);
        walk.run(1_000);
        if walk.done() {
            break;
        }
    }
    assert_eq!(walk.tour().text, "hola");
    assert!(walk.done());
    assert!(walk.menu.keyboard.dwell_enabled(), "learnt: it stays on");
    walk.until(Some(Phase::Lesson(Lesson::Space)), 4_000);

    // 6. The room moves with the left hand and comes back.
    walk.run(900);
    let still = walk.frame.aim[LEFT].unwrap();
    walk.hand(LEFT).buttons_pressed = buttons::MENU as u16;
    walk.run(600);
    walk.frame.aim[LEFT].as_mut().unwrap().position[0] += 0.3;
    walk.run(300);
    assert!((walk.tour().drag[0] - 0.3).abs() < 0.02);
    walk.hand(LEFT).buttons_pressed = 0;
    walk.run(300);
    assert!(walk.tour().second);
    walk.frame.aim[LEFT] = Some(still);
    walk.tap(LEFT, buttons::MENU);
    walk.run(100);
    walk.tap(LEFT, buttons::MENU);
    walk.run(30);
    assert!(walk.done());
    assert_eq!(walk.tour().drag, [0.0; 3]);
    walk.until(Some(Phase::Lesson(Lesson::Zen)), 2_000);

    // 7. Dark, and the painted sky from its bubble.
    walk.run(900);
    walk.tap(RIGHT, buttons::THUMBSTICK_CLICK);
    walk.run(1_500);
    assert!(walk.tour().dark && !walk.done());
    assert!(walk.out.sky.as_ref().unwrap().light < 0.1);
    let bubble = zen::bubble_beside(walk.tour().screen_shape()).0.position;
    walk.aim(RIGHT, bubble);
    walk.run(60);
    walk.pull(RIGHT);
    assert!(walk.done());
    walk.until(Some(Phase::End), 3_000);
    walk.run(400);

    // The end: closed from the card.
    walk.aim(RIGHT, Walk::on_card(art::SKIP));
    walk.run(60);
    walk.pull(RIGHT);
    walk.until(None, 1_500);
    assert!(!walk.menu.open);
    walk.run(3_000);
    assert_eq!(walk.phase(), None);
    assert!(!walk.menu.zen.is_active() && !walk.menu.desktop_mode);
}

#[test]
fn a_skips_one_part_and_a_held_leaves() {
    let mut walk = Walk::welcomed();
    walk.tap(RIGHT, buttons::A);
    assert_eq!(walk.phase(), Some(Phase::Leaving), "nothing to skip yet");

    let mut walk = Walk::at(Lesson::Menu);
    for lesson in Lesson::ALL {
        assert_eq!(walk.phase(), Some(Phase::Lesson(lesson)));
        walk.tap(RIGHT, buttons::A);
        walk.run(30);
    }
    assert_eq!(walk.phase(), Some(Phase::End));
    // Nothing learnt, nothing changed.
    assert!(!walk.menu.workspace_dock_dwell);
    assert!(!walk.menu.keyboard.dwell_enabled());

    for lesson in Lesson::ALL {
        let mut walk = Walk::at(lesson);
        walk.hand(RIGHT).buttons_pressed = buttons::A as u16;
        walk.run(700);
        assert_eq!(walk.phase(), Some(Phase::Leaving));
        // Still down: the guide waits, so the game never sees it.
        walk.run(2_000);
        assert_eq!(walk.phase(), Some(Phase::Leaving));
        walk.hand(RIGHT).buttons_pressed = 0;
        walk.until(None, 1_000);
        walk.step();
        assert!(walk.out.controllers.is_empty() && !walk.out.hide_desktop);
    }
}

#[test]
fn skipping_with_the_menu_open_closes_it() {
    let mut walk = Walk::at(Lesson::Menu);
    walk.press(RIGHT, buttons::THUMBSTICK_CLICK, 1_150);
    walk.run(300);
    assert!(walk.menu.open);
    walk.tap(RIGHT, buttons::A);
    assert!(!walk.menu.open);
    assert_eq!(walk.phase(), Some(Phase::Lesson(Lesson::Monitor)));
}

#[test]
fn an_alarm_takes_over_and_the_lesson_starts_again() {
    let mut walk = Walk::at(Lesson::Move);
    walk.menu.alarm.ringing = true;
    // Whatever closes it, the guide only comes back once it is over.
    walk.ms += FRAME_MS;
    walk.frame.display_time = TimestampNs::new(ClockDomain::Headset, walk.ms * 1_000_000);
    let mut out = OverlayFrameOutput::default();
    let taken = walk
        .menu
        .frame_tour(walk.ms * 1_000_000, 0.011, &walk.frame, &mut out);
    assert!(!taken && out.sky.is_none());
    walk.menu.alarm.ringing = false;
    walk.run(400);
    assert_eq!(walk.phase(), Some(Phase::Lesson(Lesson::Move)));
    assert!(walk.out.sky.is_some());
}

#[test]
fn losing_the_focus_freezes_it() {
    let mut walk = Walk::at(Lesson::Menu);
    walk.hand(RIGHT).buttons_pressed = buttons::THUMBSTICK_CLICK as u16;
    walk.run(600);
    let clock = walk.tour().clock;
    walk.frame.focused = false;
    walk.run(5_000);
    assert_eq!(walk.tour().clock, clock);
    walk.frame.focused = true;
    walk.run(1_500);
    assert!(!walk.menu.open, "held since before: it does not count");
}

#[test]
fn the_room_comes_round_when_the_user_turns() {
    let mut walk = Walk::at(Lesson::Monitor);
    let (before, _) = walk.tour().anchor.unwrap();
    let head = walk.frame.head.as_mut().unwrap();
    head.orientation = geometry::yaw_rotation(0.5);
    walk.run(3_000);
    assert_eq!(walk.tour().anchor.unwrap().0, before, "just looking around");
    walk.frame.head.as_mut().unwrap().orientation = geometry::yaw_rotation(2.4);
    walk.run(1_500);
    let (after, _) = walk.tour().anchor.unwrap();
    let ahead = geometry::rotate(after.orientation, [0.0, 0.0, -1.0]);
    let gaze = geometry::rotate(geometry::yaw_rotation(2.4), [0.0, 0.0, -1.0]);
    assert!(geometry::length(geometry::sub(ahead, gaze)) < 0.02);
}

#[test]
fn bare_hands_are_asked_to_take_the_controllers() {
    let mut walk = Walk::at(Lesson::Monitor);
    let hand = snail_core::HandTrackingHand::default();
    walk.frame.optical_hands = [Some(hand), None];
    walk.run(1_200);
    assert!(walk.tour().act.is_none());
    assert!(walk.out.controllers.is_empty());
}

#[test]
fn it_fits_the_layers_and_the_guide_is_see_through() {
    for lesson in Lesson::ALL {
        let mut walk = Walk::at(lesson);
        // With the user's own laser on the screen.
        walk.aim(RIGHT, [0.1, -0.1, -1.35]);
        let mut ghosts = 0;
        for _ in 0..400 {
            walk.step();
            let layers = walk.menu.layer_specs().len();
            for quad in walk.out.quads.iter().chain(&walk.out.foreground_quads) {
                assert!(quad.layer < layers);
            }
            let drawn = walk.out.quads.len() + walk.out.foreground_quads.len();
            assert!(drawn <= snail_openxr_client::MAX_OVERLAY_LAYERS, "{drawn}");
            // The headset takes 16 layers in all: here also go the room, what
            // is painted round it and the controllers.
            let room = 1 + walk.out.sky.as_ref().unwrap().scenery.len();
            assert!(drawn + room < 16, "{lesson:?}: {drawn} + {room}");
            assert!(walk.out.controllers.len() <= 4);
            for model in &walk.out.controllers {
                assert_eq!(model.ghost, model.scale > 1.0);
                ghosts += u32::from(model.ghost);
            }
            assert!(walk.out.hide_desktop);
            assert!(walk.out.sky.as_ref().unwrap().hide_projection);
        }
        assert!(ghosts > 300, "{lesson:?} shows how");
    }
}

/// Everything the line of the card may say.
fn all_texts(language: Language) -> Vec<String> {
    let mut texts = [Word::WelcomeLine, Word::EndLine, Word::TakeControllers]
        .map(|word| word.text(language).to_owned())
        .to_vec();
    for lesson in Lesson::ALL {
        let text = lesson_text(lesson, language);
        let then = text.then.map(|(_, line)| line);
        let lines = [Some(text.line), then, text.note, text.hint];
        texts.extend(
            lines
                .into_iter()
                .flatten()
                .map(|line| with_hold(line, 1.5, language)),
        );
    }
    texts
}

#[test]
fn the_words_fit_the_card() {
    for (appearance, language) in Appearance::ALL
        .into_iter()
        .flat_map(|look| [(look, Language::Spanish), (look, Language::English)])
    {
        let mut fonts = Fonts::with_set(appearance.font_category().set()).unwrap();
        for text in all_texts(language) {
            let lines = art::card_lines(&mut fonts, &text);
            assert!(
                lines <= 2,
                "{appearance:?} {language:?}: {lines} lines: {text}"
            );
        }
    }
}

/// Signs the fonts lack come out as an empty box: every letter must be there,
/// or be one that is drawn by hand.
#[test]
fn every_letter_can_be_written() {
    for appearance in Appearance::ALL {
        let fonts = Fonts::with_set(appearance.font_category().set()).unwrap();
        for language in [Language::Spanish, Language::English] {
            for text in all_texts(language) {
                for letter in text.chars().filter(|l| !matches!(l, '≡' | '›')) {
                    let known = fonts.covers(snail_ui::Weight::Medium, &letter.to_string());
                    assert!(known, "{appearance:?} lacks {letter:?}");
                }
            }
        }
    }
}

#[test]
fn the_hold_is_told_in_the_users_seconds() {
    let say = |seconds, language| with_hold("{hold}", seconds, language);
    assert_eq!(say(1.0, Language::Spanish), "1 segundo");
    assert_eq!(say(1.5, Language::Spanish), "1,5 segundos");
    assert_eq!(say(0.5, Language::English), "0.5 seconds");
    assert_eq!(say(1.0, Language::English), "1 second");
}

/// `SNAILXR_TOUR_PREVIEW=<folder>` writes every part of the guide as the
/// headset shows it. `SNAILXR_TOUR_LANGUAGE=en` for English.
#[cfg(target_os = "linux")]
#[test]
fn pictures_of_the_guide() {
    let Some(dir) = std::env::var_os("SNAILXR_TOUR_PREVIEW").map(std::path::PathBuf::from) else {
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    let language = match std::env::var("SNAILXR_TOUR_LANGUAGE").as_deref() {
        Ok("en") => crate::settings::Language::English,
        _ => crate::settings::Language::Spanish,
    };
    let mut walk = Walk::new(
        QuestSettings {
            controller_tour_pending: true,
            language,
            ..QuestSettings::default()
        },
        true,
    );
    walk.run(1_700);
    walk.wait_for_pictures();
    let snap = |walk: &mut Walk, name: &str| {
        // The painters have their own threads.
        for _ in 0..12 {
            walk.step();
            std::thread::sleep(Duration::from_millis(25));
        }
        let eye = walk.frame.head.unwrap();
        let path = dir.join(format!("{name}.ppm"));
        preview::save(&mut walk.menu, &walk.out, eye, &path);
    };
    walk.run(900);
    snap(&mut walk, "0_welcome");
    walk.aim(RIGHT, Walk::on_card(art::START));
    walk.run(60);
    walk.pull(RIGHT);
    let hand = |x: f32| RigidPose {
        position: [x, 1.40, -0.50],
        orientation: geometry::pitch_rotation(0.35),
    };
    walk.frame.aim = [Some(hand(-0.17)), Some(hand(0.17))];
    walk.run(900);
    snap(&mut walk, "1_menu_a");
    walk.press(RIGHT, buttons::THUMBSTICK_CLICK, 1_150);
    walk.run(1_300);
    snap(&mut walk, "1_menu_b");
    walk.press(RIGHT, buttons::THUMBSTICK_CLICK, 1_150);
    walk.run(100);
    snap(&mut walk, "1_menu_done");
    walk.until(Some(Phase::Lesson(Lesson::Monitor)), 2_000);
    walk.run(1_300);
    snap(&mut walk, "2_monitor");
    walk.tap(RIGHT, buttons::A);
    walk.run(2_000);
    snap(&mut walk, "3_move_a");
    walk.tour_mut().begin_second_half();
    walk.run(700);
    snap(&mut walk, "3_move_b");
    walk.tap(RIGHT, buttons::A);
    walk.run(2_300);
    snap(&mut walk, "4_workspaces");
    walk.tap(RIGHT, buttons::A);
    walk.run(1_900);
    snap(&mut walk, "5_typing_a");
    walk.tour_mut().begin_second_half();
    walk.tour_mut().keyboard.set_dwell_enabled(true);
    walk.run(1_300);
    snap(&mut walk, "5_typing_b");
    walk.tap(RIGHT, buttons::A);
    walk.run(1_300);
    snap(&mut walk, "6_space");
    walk.tap(RIGHT, buttons::A);
    walk.run(1_300);
    snap(&mut walk, "7_zen_a");
    walk.tap(RIGHT, buttons::THUMBSTICK_CLICK);
    walk.run(2_400);
    snap(&mut walk, "7_zen_b");
    walk.tap(RIGHT, buttons::A);
    for _ in 0..400 {
        walk.step();
        std::thread::sleep(Duration::from_millis(4));
    }
    snap(&mut walk, "8_end");
}

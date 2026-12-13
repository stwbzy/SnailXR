//! Clicks and keys on the real window, page by page and in both designs: what they change and what
//! they ask of the worker. No display and no pixels: the controls are found where they were laid
//! out.

use std::time::{Duration, Instant};

use snail_hub_core::daemon::DaemonStatus;
use snail_hub_core::preflight::Status;
use snail_ui::{Language, Point, Rect};

use crate::kit::{Input, Key};
use crate::model::{Design, Model, Page, Setup, Ssw};
use crate::pages::Action;
use crate::samples;
use crate::scene::Scene;
use crate::selftest::{model as full, still};
use crate::stage::{nav_name, Stage};

struct Desk {
    stage: Stage,
    model: Model,
    size: (u32, u32),
    /// How much later it is when looking.
    later: Duration,
}

impl Desk {
    fn new(design: Design, page: Page, status: DaemonStatus) -> Self {
        let mut desk = Self {
            stage: Stage::new(0).unwrap(),
            model: full(Language::Spanish, 0, page, status),
            size: (1100, 720),
            later: Duration::ZERO,
        };
        desk.model.design = design;
        desk.look();
        desk
    }

    fn look(&mut self) -> Scene {
        let now = Instant::now() + self.later;
        still(&mut self.stage, &mut self.model, self.size, now)
    }

    fn frame(&mut self, input: &Input) -> Vec<Action> {
        let now = Instant::now();
        self.stage
            .frame(&mut self.model, input, self.size, 0.016, false, now)
            .actions
    }

    fn place(&self, name: &str) -> Rect {
        self.stage
            .place(name)
            .unwrap_or_else(|| panic!("{name} is not on this page"))
    }

    /// Presses and releases at `fraction` of the control's width.
    fn click_at(&mut self, name: &str, fraction: f32) -> Vec<Action> {
        let rect = self.place(name);
        let at = Some(Point::new(rect.x + rect.w * fraction, rect.center().y));
        let mut asked = Vec::new();
        for (pressed, held, released) in [(true, true, false), (false, false, true)] {
            asked.extend(self.frame(&Input {
                pointer: at,
                pressed,
                held,
                released,
                ..Input::default()
            }));
        }
        self.look();
        asked
    }

    fn click(&mut self, name: &str) -> Vec<Action> {
        self.click_at(name, 0.5)
    }

    fn key(&mut self, key: Key) -> Vec<Action> {
        let asked = self.frame(&Input {
            keys: vec![key],
            ..Input::default()
        });
        self.look();
        asked
    }
}

fn set(name: &str, value: &str) -> Vec<Action> {
    vec![Action::Set(name.into(), value.into())]
}

#[test]
fn the_main_button_starts_or_stops_what_there_is() {
    for design in Design::ALL {
        let press = |status| Desk::new(design, Page::State, status).click("main");
        assert_eq!(press(samples::status("stopped")), [Action::Start]);
        assert_eq!(press(samples::failed()), [Action::Start]);
        for status in [
            samples::status("starting"),
            samples::waiting(),
            samples::playing(70.0, 2.0),
            samples::degraded(),
            samples::pairing(),
        ] {
            assert_eq!(press(status), [Action::Stop]);
        }
        assert!(press(samples::status("stopping")).is_empty(), "it waits");
        let desk = Desk::new(design, Page::State, samples::foreign());
        assert!(desk.stage.place("main").is_none(), "not ours to stop");
    }
}

#[test]
fn the_first_steps_are_one_button_each() {
    for design in Design::ALL {
        let mut desk = Desk::new(design, Page::State, samples::waiting());
        desk.model.setup = Setup::Missing;
        for setup in [Setup::Missing, Setup::Failed("no disk".into())] {
            desk.model.setup = setup;
            desk.look();
            assert_eq!(desk.click("main"), [Action::Install]);
        }
        desk.model.setup = Setup::Done;
        desk.model.paired = Some(Ok(Vec::new()));
        desk.look();
        assert_eq!(desk.click("copy-command"), [Action::CopyCommand]);
        assert_eq!(desk.click("main"), [Action::SkipPermits]);
    }
}

#[test]
fn steam_games_come_back_with_a_button() {
    let mut desk = Desk::new(Design::Rocio, Page::Pc, samples::waiting());
    assert!(desk.stage.place("register").is_none());
    let report = desk.model.report.as_mut().unwrap();
    for check in report.checks.iter_mut().filter(|c| c.id == "openvr") {
        check.status = Status::Warn;
    }
    desk.look();
    assert_eq!(desk.click("register"), [Action::Register]);
}

#[test]
fn every_drop_opens_its_page_with_the_mouse_and_the_keyboard() {
    for design in Design::ALL {
        let mut desk = Desk::new(design, Page::State, samples::playing(70.0, 2.0));
        for page in [
            Page::Options,
            Page::Headsets,
            Page::Log,
            Page::Pc,
            Page::State,
        ] {
            let asked = desk.click(nav_name(page));
            assert_eq!(desk.model.page, page);
            let refresh = page == Page::Headsets;
            assert_eq!(asked, vec![Action::RefreshPaired; usize::from(refresh)]);
        }
        desk.key(Key::Tab);
        desk.key(Key::Tab);
        desk.key(Key::Enter);
        assert_eq!(desk.model.page, Page::Options);
    }
}

#[test]
fn the_three_ssw_modes_are_chosen_on_their_drops() {
    let mut desk = Desk::new(Design::Rocio, Page::Options, samples::playing(70.0, 2.0));
    assert_eq!(desk.model.ssw(), Some(Ssw::Auto));
    assert_eq!(desk.click_at("ssw", 0.5), set("ssw_mode", "locked-half"));
    assert_eq!(desk.model.ssw(), Some(Ssw::Half), "shown at once");
    assert_eq!(desk.click_at("ssw", 0.1), set("ssw_mode", "off"));
    assert_eq!(desk.click_at("ssw", 0.9), set("ssw_mode", "auto"));
    assert!(desk.click_at("ssw", 0.9).is_empty(), "already chosen");
    let words = desk.look().words().join(" | ");
    for text in ["70 y 2 repetidos", "36 y 36 generados", "70 y 2 generados"] {
        assert!(words.contains(text), "{text} in {words}");
    }
}

#[test]
fn in_perla_the_drops_show_the_chosen_mode_with_its_numbers() {
    // Nothing to count: an example, and it says so.
    for status in [samples::waiting(), samples::status("stopped")] {
        let mut desk = Desk::new(Design::Perla, Page::Options, status);
        for (at, expected) in [
            (0.5, ["36", "del juego", "36", "de SSW"]),
            (0.1, ["70", "del juego", "2", "repetidos"]),
            (0.9, ["70", "del juego", "2", "de SSW"]),
        ] {
            desk.click_at("ssw", at);
            let words = desk.look().words();
            assert!(words.ends_with(&expected.map(str::to_owned)), "{words:?}");
            assert!(words.contains(&"Ejemplo a 72 Hz".to_owned()), "{words:?}");
        }
        desk.click(nav_name(Page::State));
        assert!(!desk.look().words().contains(&"de SSW".to_owned()));
    }
    // In a game, what is counted, with the drop of the mode there even if it makes nothing.
    let mut desk = Desk::new(Design::Perla, Page::Options, samples::playing(72.0, 0.0));
    let counted = |desk: &mut Desk| desk.look().words().join(" ");
    let words = counted(&mut desk);
    assert!(words.ends_with("72 del juego 0 de SSW"), "{words}");
    assert!(!words.contains("Ejemplo"), "{words}");
    // Those counts are not of the mode just chosen. A moment later they are.
    desk.click_at("ssw", 0.5);
    let words = counted(&mut desk);
    assert!(words.ends_with("36 del juego 36 de SSW"), "{words}");
    desk.later = Duration::from_secs(4);
    let words = counted(&mut desk);
    assert!(words.ends_with("72 del juego 0 de SSW"), "{words}");
}

#[test]
fn every_option_asks_the_server_for_its_value() {
    for design in Design::ALL {
        let mut desk = Desk::new(design, Page::Options, samples::playing(70.0, 2.0));
        assert_eq!(desk.click_at("hz", 0.6), set("refresh_hz", "90"));
        assert_eq!(desk.click_at("codec", 0.375), set("codec", "hevc"));
        assert_eq!(desk.click_at("codec", 0.625), set("codec", "avc"));
        assert_eq!(desk.click_at("codec", 0.875), set("codec", "av1"));
        assert_eq!(
            desk.click_at("foveated_encoding", 0.625),
            set("foveated_encoding", "balanced")
        );
        assert_eq!(desk.click("abr"), set("abr", "off"));
        assert_eq!(desk.click("abr"), set("abr", "on"));
        assert_eq!(desk.click("audio"), set("audio", "off"));
        assert_eq!(desk.click("mic"), set("mic", "on"));
        assert_eq!(desk.click("hand_tracking"), set("hand_tracking", "off"));
        assert_eq!(desk.click("hand_tracking"), set("hand_tracking", "on"));
        assert_eq!(desk.click("background"), [Action::SaveSettings]);
        assert!(!desk.model.background_on_close);
        let asked = desk.click_at("bitrate", 0.99);
        assert_eq!(asked, set("bitrate_mbps", "250"));
        let words = desk.look().words();
        assert!(words.contains(&"250 Mbps".to_owned()), "{words:?}");
    }
}

#[test]
fn a_rate_chosen_elsewhere_is_shown_too() {
    for design in Design::ALL {
        let mut desk = Desk::new(design, Page::Options, samples::playing(70.0, 2.0));
        desk.model.change("refresh_hz", "60");
        let words = desk.look().words();
        assert!(words.contains(&"60".to_owned()) && words.contains(&"120".to_owned()));
    }
}

#[test]
fn without_settings_the_page_says_why_and_offers_nothing_else() {
    for design in Design::ALL {
        let mut desk = Desk::new(design, Page::Options, samples::status("stopped"));
        desk.model.settings = Some(Err("unknown request".into()));
        let words = desk.look().words().join(" ");
        assert!(words.contains("versión anterior"), "{words}");
        assert!(desk.stage.place("ssw").is_none());
        assert_eq!(desk.click("background"), [Action::SaveSettings]);
    }
}

#[test]
fn the_switch_for_starting_with_the_pc_asks_and_shows_the_answer() {
    for design in Design::ALL {
        let mut desk = Desk::new(design, Page::Pc, samples::playing(70.0, 2.0));
        assert_eq!(desk.click("autostart"), [Action::Autostart(true)]);
        // It shows the new position at once; the worker confirms in a moment.
        assert!(desk.model.autostart.as_ref().unwrap().enabled);
        assert_eq!(desk.click("autostart"), [Action::Autostart(false)]);
    }
}

#[test]
fn starting_with_the_pc_is_not_offered_before_the_setup_or_over_a_foreign_file() {
    for design in Design::ALL {
        let mut desk = Desk::new(design, Page::Pc, samples::playing(70.0, 2.0));
        let mut status = samples::autostart(false);
        status.installed = false;
        desk.model.autostart = Some(status.clone());
        desk.look();
        assert!(desk.stage.place("autostart").is_none());
        status.installed = true;
        status.foreign = true;
        desk.model.autostart = Some(status);
        desk.look();
        assert!(desk.stage.place("autostart").is_none());
    }
}

#[test]
fn an_older_install_that_would_start_a_second_server_can_be_turned_off() {
    for design in Design::ALL {
        let mut desk = Desk::new(design, Page::Pc, samples::playing(70.0, 2.0));
        let mut status = samples::autostart(true);
        status.conflicts = vec!["snailxr.service".into()];
        desk.model.autostart = Some(status);
        desk.look();
        assert_eq!(desk.click("autostart-fix"), [Action::AutostartFix]);
    }
}

#[test]
fn a_desktop_with_no_autostart_gets_the_line_to_copy() {
    use snail_hub_core::autostart::{ManualLine, Method};
    for design in Design::ALL {
        let mut desk = Desk::new(design, Page::Pc, samples::playing(70.0, 2.0));
        let mut status = samples::autostart(false);
        status.method = Method::Manual;
        status.manual = vec![ManualLine {
            file: Some("~/.config/sway/config".into()),
            line: "exec snailxr-hub --daemon --idle-exit 0".into(),
        }];
        desk.model.autostart = Some(status);
        let words = desk.look().words().join(" ");
        assert!(words.contains("~/.config/sway/config"), "{words}");
        assert_eq!(
            desk.click("copy-autostart"),
            [Action::CopyAutostart(
                "exec snailxr-hub --daemon --idle-exit 0".into()
            )]
        );
        assert!(desk.stage.place("autostart").is_none());
    }
}

#[test]
fn pc_page_with_stacked_cards_never_overflows_or_overlaps() {
    use snail_hub_core::autostart::{manual_lines, Compositor, Method};
    use snail_hub_core::preflight::Status;
    for design in Design::ALL {
        for language in Language::ALL {
            for manual_hyprland in [true, false] {
                let mut model = full(language, 0, Page::Pc, samples::playing(70.0, 2.0));
                model.design = design;
                let mut report = model.report.take().unwrap();
                if let Some(openvr) = report.checks.iter_mut().find(|c| c.id == "openvr") {
                    openvr.status = Status::Warn;
                    openvr.message = "another runtime is active".into();
                }
                model.report = Some(report);
                let mut status = samples::autostart(true);
                if manual_hyprland {
                    status.method = Method::Manual;
                    status.enabled = false;
                    status.manual = manual_lines(
                        Some(Compositor::Hyprland),
                        std::path::Path::new(
                            "/home/test/.local/share/snailxr/current/bin/snailxr-hub",
                        ),
                    );
                } else {
                    status.conflicts = vec!["snailxr.service".into()];
                }
                model.autostart = Some(status);
                let mut stage = Stage::new(0).unwrap();
                let scene = still(&mut stage, &mut model, (1100, 720), Instant::now());
                let what = format!("pc-stacked {design:?} {language:?} manual={manual_hyprland}");
                if design == Design::Perla {
                    check_texts(&mut stage, &scene, &what);
                } else {
                    let lens = crate::liquid::Layout::new(Design::Rocio, scene.size).lens();
                    check_lens(&scene, lens, &what);
                }
            }
        }
    }
}

#[test]
fn forgetting_takes_two_clicks_on_the_same_button() {
    for design in Design::ALL {
        let mut desk = Desk::new(design, Page::Headsets, samples::playing(70.0, 2.0));
        let (quest, other) = ("forget-0a1b2c3d4e5f6071", "forget-4e5f6a7b8c9d0e1f");
        assert!(desk.click(quest).is_empty());
        assert!(desk.click(other).is_empty(), "another one: asks again");
        assert_eq!(
            desk.click(other),
            [Action::Forget("4e5f6a7b8c9d0e1f".into())]
        );
        assert!(desk.click("forget-all").is_empty());
        assert_eq!(desk.click("forget-all"), [Action::ForgetAll]);
        // Leaving the page forgets the question.
        desk.click(quest);
        desk.click("nav-log");
        desk.click("nav-headsets");
        assert!(desk.click(quest).is_empty());
    }
}

#[test]
fn the_log_is_filtered_and_copied() {
    for design in Design::ALL {
        let mut desk = Desk::new(design, Page::Log, samples::playing(70.0, 2.0));
        let words = desk.look().words().join(" ");
        assert!(
            words.contains("22:18:04") && words.contains("captura"),
            "{words}"
        );
        desk.click_at("log-filter", 0.9);
        assert!(desk.model.only_warnings);
        let words = desk.look().words().join(" ");
        assert!(
            words.contains("SO_SNDBUF") && !words.contains("22:18:04"),
            "{words}"
        );
        assert_eq!(desk.click("copy-log"), [Action::CopyLog]);
    }
}

#[test]
fn the_pc_page_changes_the_look_and_the_language_and_closes() {
    for design in Design::ALL {
        let mut desk = Desk::new(design, Page::Pc, samples::playing(70.0, 2.0));
        assert_eq!(desk.click_at("look", 0.9), [Action::SaveSettings]);
        assert_eq!(desk.model.appearance, 3);
        assert_eq!(desk.click_at("language", 0.2), [Action::SaveSettings]);
        assert_eq!(desk.model.language, Language::English);
        assert!(desk.look().words().contains(&"This PC".to_owned()));
        assert_eq!(desk.click("copy-report"), [Action::CopyReport]);
        let other = if design == Design::Perla {
            Design::Rocio
        } else {
            Design::Perla
        };
        let index = Design::ALL.iter().position(|&d| d == other).unwrap();
        let side = if index == 0 { 0.1 } else { 0.9 };
        assert_eq!(desk.click_at("design", side), [Action::SaveSettings]);
        assert_eq!(desk.model.design, other);
        assert!(desk.look().pool.is_some() == (other == Design::Perla));
        let asked = desk.click("recheck");
        assert!(asked.contains(&Action::Recheck), "{asked:?}");
        assert_eq!(desk.click("quit"), [Action::QuitAndStop]);
        assert!(desk.model.leaving);
        assert!(desk.look().words().contains(&"Closing".to_owned()));
    }
}

#[test]
fn the_missing_permission_offers_the_command_and_the_script_to_read() {
    let missing = snail_hub_core::daemon::DaemonStatus {
        headset: None,
        ..samples::degraded()
    };
    for design in Design::ALL {
        let mut desk = Desk::new(design, Page::State, missing.clone());
        let words = desk.look().words().join(" ");
        assert!(
            words.contains("sha256sum") && words.contains("bash"),
            "{words}"
        );
        assert_eq!(desk.click("copy-command"), [Action::CopyCommand]);
        desk.click("read-script");
        assert_eq!(
            (desk.model.page, desk.model.reading_script),
            (Page::Pc, true)
        );
        let words = desk.look().words().join(" ");
        assert!(
            words.contains("sudo setcap") || words.contains("set -euo"),
            "{words}"
        );
        desk.click("back");
        assert!(!desk.model.reading_script);
        // Asked for once per set of checks.
        desk.model.script_asked = false;
        assert_eq!(desk.frame(&Input::default()), [Action::PrepareScript]);
        assert!(desk.frame(&Input::default()).is_empty());

        // Dismissing keeps paired users out of the permission prompt.
        let mut paired = Desk::new(design, Page::State, samples::degraded());
        let words = paired.look().words().join(" ");
        assert!(words.contains("Quest 3"), "{words}");
    }
}

#[test]
fn the_code_is_four_drops_and_never_a_text_in_the_log() {
    for design in Design::ALL {
        let mut desk = Desk::new(design, Page::State, samples::pairing());
        let scene = desk.look();
        let digits: Vec<String> = scene.words().into_iter().filter(|w| w.len() == 1).collect();
        assert_eq!(digits.concat(), "4821");
        assert!(!desk.model.log_text().contains("4821"));
    }
}

#[test]
fn nothing_is_drawn_outside_the_lens_and_no_text_is_cut_in_spanish_or_english() {
    for size in [(1100, 720), (825, 540), (950, 1060), (2200, 1300)] {
        for language in Language::ALL {
            for look in 0..4 {
                for page in Page::ALL {
                    for status in [
                        samples::playing(70.0, 2.0),
                        samples::status("stopped"),
                        samples::degraded(),
                        samples::pairing(),
                        samples::failed(),
                        samples::foreign(),
                    ] {
                        let mut stage = Stage::new(look).unwrap();
                        let mut model = full(language, look, page, status);
                        model.design = Design::Rocio;
                        let scene = still(&mut stage, &mut model, size, Instant::now());
                        let lens = crate::liquid::Layout::new(Design::Rocio, scene.size).lens();
                        let cut: Vec<String> = scene
                            .words()
                            .into_iter()
                            .filter(|w| w.ends_with('…') && !w.contains("Preparando"))
                            .collect();
                        assert!(cut.is_empty(), "{size:?} {page:?} look {look}: {cut:?}");
                        check_lens(&scene, lens, &format!("{size:?} {page:?} look {look}"));
                    }
                }
            }
        }
    }
}

fn check_lens(scene: &Scene, lens: Rect, what: &str) {
    use crate::scene::{Finish, Item};
    for item in &scene.items {
        if let Item::Plate(plate) = item {
            if plate.finish == Finish::Ring {
                continue;
            }
            let seen = plate.rect.intersect(plate.clip);
            if seen.is_empty() {
                continue;
            }
            assert!(
                seen.x >= lens.x + 20.0
                    && seen.right() <= lens.right() - 20.0
                    && seen.y >= lens.y + 20.0
                    && seen.bottom() <= lens.bottom() - 20.0,
                "{what}: {:?} at {seen:?} leaves the lens {lens:?}",
                plate.finish
            );
        }
    }
}

#[test]
fn a_still_window_asks_for_no_more_frames() {
    for design in Design::ALL {
        let mut desk = Desk::new(design, Page::State, samples::playing(70.0, 2.0));
        let now = Instant::now();
        let input = Input::default();
        let mut first = None;
        for i in 0..400 {
            let out = desk.stage.frame(
                &mut desk.model,
                &input,
                desk.size,
                0.016,
                false,
                now + Duration::from_millis(16 * i),
            );
            if !out.moving && !out.drifting {
                let again = desk
                    .stage
                    .frame(&mut desk.model, &input, desk.size, 0.016, false, now);
                assert!(again.scene.looks_like(&out.scene), "still means equal");
                first = Some(i);
                break;
            }
        }
        assert!(first.is_some(), "it never rests");
    }
}

#[test]
fn over_the_water_no_text_is_cut_lies_on_another_or_leaves_the_window() {
    for size in [
        (1100, 720),
        (825, 540),
        (950, 1060),
        (2200, 1300),
        (2400, 720),
    ] {
        for language in Language::ALL {
            for look in 0..4 {
                for page in Page::ALL {
                    for status in [
                        samples::playing(70.0, 2.0),
                        samples::playing(36.0, 36.0),
                        samples::playing(58.0, 10.0),
                        samples::playing(20.0, 0.0),
                        samples::status("stopped"),
                        samples::degraded(),
                        samples::pairing(),
                        samples::failed(),
                        samples::foreign(),
                    ] {
                        let what = format!("{size:?} {page:?} look {look} {}", status.state);
                        let mut stage = Stage::new(look).unwrap();
                        let mut model = full(language, look, page, status);
                        model.design = Design::Perla;
                        let scene = still(&mut stage, &mut model, size, Instant::now());
                        check_texts(&mut stage, &scene, &what);
                    }
                }
            }
        }
    }
}

fn check_texts(stage: &mut Stage, scene: &Scene, what: &str) {
    use crate::scene::Item;
    let mut seen: Vec<(String, Rect)> = Vec::new();
    for item in &scene.items {
        let Item::Text(text) = item else { continue };
        let Some(words) = text.run.words().filter(|_| text.alpha > 0.5) else {
            continue;
        };
        let w = stage.glyphs.width(&text.run) / scene.scale;
        let cap = stage.glyphs.cap_height(&text.run) / scene.scale;
        let ink = Rect::new(text.at.x, text.at.y - cap, w, cap).intersect(text.clip);
        if ink.is_empty() || words.trim().is_empty() {
            continue;
        }
        assert!(
            !words.ends_with('…') || words.contains("repar"),
            "{what}: {words}"
        );
        assert!(
            ink.x >= 16.0
                && ink.y >= 16.0
                && ink.right() <= scene.size.0 - 16.0
                && ink.bottom() <= scene.size.1 - 16.0,
            "{what}: «{words}» leaves the window: {ink:?}"
        );
        for (other, at) in &seen {
            assert!(
                ink.intersect(*at).is_empty(),
                "{what}: «{words}» on «{other}»"
            );
        }
        seen.push((words.to_owned(), ink));
    }
}

#[test]
fn pressing_the_drop_moves_it_and_changes_nothing() {
    let mut desk = Desk::new(Design::Perla, Page::State, samples::playing(70.0, 2.0));
    let press = |x: f32, y: f32| Input {
        pointer: Some(Point::new(x, y)),
        pressed: true,
        held: true,
        ..Input::default()
    };
    assert!(desk.frame(&press(724.0, 300.0)).is_empty());
    let scene = desk.stage.frame(
        &mut desk.model,
        &Input::default(),
        desk.size,
        0.016,
        false,
        Instant::now(),
    );
    assert!(scene.moving && scene.scene.pool.unwrap().rings.len() == 1);
}

#[test]
fn behind_the_game_new_counts_cost_one_frame() {
    for design in Design::ALL {
        let mut desk = Desk::new(design, Page::State, samples::playing(70.0, 2.0));
        let update = |desk: &mut Desk, game, ssw, awake| {
            let now = Instant::now();
            let status = Box::new(samples::playing(game, ssw));
            desk.model
                .apply(crate::worker::Update::Status(status, now), now);
            let input = Input::default();
            desk.stage
                .frame(&mut desk.model, &input, desk.size, 0.016, awake, now)
        };
        // It comes to rest with nobody there...
        update(&mut desk, 70.0, 2.0, false);
        let out = update(&mut desk, 60.0, 12.0, false);
        assert!(
            !out.moving && !out.drifting,
            "{design:?} animates for nobody"
        );
        assert!(out.scene.words().contains(&"60".to_owned()));
        // ...and someone who looks sees the drops change.
        assert!(update(&mut desk, 40.0, 10.0, true).moving);
    }
}

#[test]
fn setup_steps_and_idle_degraded_fit_without_overlap_in_both_designs() {
    let idle_degraded = snail_hub_core::daemon::DaemonStatus {
        headset: None,
        ..samples::degraded()
    };
    for design in Design::ALL {
        for language in Language::ALL {
            for setup in [
                crate::model::Setup::Missing,
                crate::model::Setup::Failed("cannot load: libva.so.2".into()),
            ] {
                let mut model = Model::new(language, 0, true);
                model.design = design;
                model.setup = setup;
                let mut stage = Stage::new(0).unwrap();
                let scene = still(&mut stage, &mut model, (1100, 720), Instant::now());
                if design == Design::Perla {
                    check_texts(&mut stage, &scene, "setup");
                } else {
                    let lens = crate::liquid::Layout::new(Design::Rocio, scene.size).lens();
                    check_lens(&scene, lens, "setup");
                }
            }
            // Step 2 (permits) and idle degraded (fix + Continue) in both designs.
            for status in [samples::waiting(), idle_degraded.clone()] {
                let mut model = full(language, 0, Page::State, status);
                model.design = design;
                model.paired = Some(Ok(Vec::new()));
                let mut stage = Stage::new(0).unwrap();
                let scene = still(&mut stage, &mut model, (1100, 720), Instant::now());
                if design == Design::Perla {
                    check_texts(&mut stage, &scene, "permits");
                } else {
                    let lens = crate::liquid::Layout::new(Design::Rocio, scene.size).lens();
                    check_lens(&scene, lens, "permits");
                }
            }
        }
    }
}

#[test]
fn the_obs_plugin_is_installed_with_one_button_and_removed_with_another() {
    for design in Design::ALL {
        let mut desk = Desk::new(design, Page::Pc, samples::playing(70.0, 2.0));
        desk.model.obs = Some(samples::obs(false));
        desk.look();
        assert_eq!(desk.click("obs-install"), [Action::ObsPlugin(true)]);
        desk.model.obs = Some(samples::obs(true));
        desk.look();
        assert!(desk.stage.place("obs-install").is_none());
        assert_eq!(desk.click("obs-remove"), [Action::ObsPlugin(false)]);
    }
}

#[test]
fn the_obs_plugin_is_not_offered_without_obs_or_without_a_plugin() {
    for design in Design::ALL {
        let mut desk = Desk::new(design, Page::Pc, samples::playing(70.0, 2.0));
        let mut status = samples::obs(false);
        status.native.found = false;
        desk.model.obs = Some(status.clone());
        desk.look();
        assert!(desk.stage.place("obs-install").is_none());
        status.native.found = true;
        status.source = None;
        desk.model.obs = Some(status);
        desk.look();
        assert!(desk.stage.place("obs-install").is_none());
        assert!(desk.stage.place("obs-remove").is_none());
    }
}

#[test]
fn an_older_obs_plugin_offers_an_update() {
    let mut desk = Desk::new(Design::Rocio, Page::Pc, samples::playing(70.0, 2.0));
    let mut status = samples::obs(true);
    status.native.current = false;
    desk.model.obs = Some(status);
    desk.look();
    assert_eq!(desk.click("obs-install"), [Action::ObsPlugin(true)]);
}

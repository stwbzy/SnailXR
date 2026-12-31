//! Clicks and keys on the real panel, page by page: what they change and what they ask of the
//! worker. No display and no pixels: the controls are found where they were laid
//! out.

use std::time::{Duration, Instant};

use snail_hub_core::daemon::DaemonStatus;
use snail_hub_core::preflight::Status;
use snail_ui::{Language, Point, Rect};

use crate::kit::{Input, Key};
use crate::look::Theme;
use crate::model::{Model, Page, Setup, Ssw};
use crate::pages::{tile_name, Action};
use crate::samples;
use crate::scene::Scene;
use crate::selftest::{model as full, still, view};
use crate::stage::{Outcome, Stage, View, MOST};

struct Desk {
    stage: Stage,
    model: Model,
    view: View,
    /// How much later it is when looking.
    later: Duration,
}

impl Desk {
    fn new(page: Page, status: DaemonStatus) -> Self {
        let mut desk = Self {
            stage: Stage::new().unwrap(),
            model: full(Language::Spanish, Theme::Auto, page, status),
            view: view(1.0, MOST, false),
            later: Duration::ZERO,
        };
        desk.look();
        desk
    }

    fn look(&mut self) -> Scene {
        let now = Instant::now() + self.later;
        still(&mut self.stage, &mut self.model, self.view, now)
    }

    fn out(&mut self, input: &Input) -> Outcome {
        let now = Instant::now();
        self.stage
            .frame(&mut self.model, input, self.view, 0.016, now)
    }

    fn frame(&mut self, input: &Input) -> Vec<Action> {
        self.out(input).actions
    }

    /// Opens a page as a person does.
    fn go(&mut self, page: Page) -> Vec<Action> {
        while self.model.page != Page::Home {
            self.click("back");
        }
        if page == Page::Home {
            return Vec::new();
        }
        self.click(tile_name(page))
    }

    fn place(&self, name: &str) -> Rect {
        self.stage
            .place(name)
            .unwrap_or_else(|| panic!("{name} is not on this page"))
    }

    /// Turns the wheel until the control is well inside the panel.
    fn reach(&mut self, name: &str) {
        let mut last = None;
        for _ in 0..80 {
            let panel = self.look().panel;
            let y = self.place(name).center().y;
            if last.replace(y) == Some(y) {
                // The page ends here.
                assert!((panel.y..panel.bottom()).contains(&y), "{name} at {y}");
                return;
            }
            let by = if y > panel.bottom() - 60.0 {
                48.0
            } else if y < panel.y + 24.0 {
                -48.0
            } else {
                return;
            };
            self.frame(&Input {
                pointer: Some(panel.center()),
                wheel: by,
                ..Input::default()
            });
        }
        panic!("{name} cannot be reached");
    }

    /// Presses and releases at `fraction` of the control's width.
    fn click_at(&mut self, name: &str, fraction: f32) -> Vec<Action> {
        self.reach(name);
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
    let press = |status| Desk::new(Page::Home, status).click("main");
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
    let desk = Desk::new(Page::Home, samples::foreign());
    assert!(desk.stage.place("main").is_none(), "not ours to stop");
}

#[test]
fn the_first_steps_are_one_button_each() {
    let mut desk = Desk::new(Page::Home, samples::waiting());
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

#[test]
fn steam_games_come_back_with_a_button() {
    let mut desk = Desk::new(Page::Pc, samples::waiting());
    assert!(desk.stage.place("register").is_none());
    let report = desk.model.report.as_mut().unwrap();
    for check in report.checks.iter_mut().filter(|c| c.id == "openvr") {
        check.status = Status::Warn;
    }
    desk.look();
    assert_eq!(desk.click("register"), [Action::Register]);
}

#[test]
fn every_tile_opens_its_page_with_the_mouse_and_the_keyboard() {
    let mut desk = Desk::new(Page::Home, samples::playing(70.0, 2.0));
    for page in [Page::Video, Page::Headsets, Page::Pc, Page::Log, Page::Home] {
        let asked = desk.go(page);
        assert_eq!(desk.model.page, page);
        let refresh = page == Page::Headsets;
        assert_eq!(asked, vec![Action::RefreshPaired; usize::from(refresh)]);
    }
    desk.key(Key::BackTab);
    desk.key(Key::Enter);
    assert_eq!(desk.model.page, Page::Log, "the last one");
    desk.key(Key::Escape);
    assert_eq!(desk.model.page, Page::Home);
}

#[test]
fn escape_goes_one_step_back_and_then_puts_the_panel_away() {
    let mut desk = Desk::new(Page::Pc, samples::playing(70.0, 2.0));
    desk.model.reading_script = true;
    let escape = Input {
        keys: vec![Key::Escape],
        ..Input::default()
    };
    assert!(!desk.out(&escape).hide && !desk.model.reading_script);
    assert_eq!(desk.model.page, Page::Pc);
    assert!(!desk.out(&escape).hide && desk.model.page == Page::Home);
    assert!(desk.out(&escape).hide);
}

#[test]
fn it_goes_back_into_its_icon_and_can_be_stopped_on_the_way() {
    let mut desk = Desk::new(Page::Home, samples::playing(70.0, 2.0));
    let still = Input::default();
    desk.stage.hide();
    let sizes = |desk: &mut Desk, n: usize| -> Vec<f32> {
        (0..n).map(|_| desk.out(&still).scene.pop.scale).collect()
    };
    let down = sizes(&mut desk, 5);
    assert!(
        down.windows(2).all(|w| w[1] <= w[0]) && down[4] < 1.0,
        "{down:?}"
    );
    desk.stage.show();
    let up = sizes(&mut desk, 60);
    assert!(
        (up[0] - down[4]).abs() < 0.02,
        "from where it was: {down:?} {up:?}"
    );
    assert!((up[59] - 1.0).abs() < 1e-3);
    desk.stage.hide();
    let gone = (0..120).any(|_| desk.out(&still).gone);
    assert!(gone, "and it ends");
}

#[test]
fn a_panel_on_its_way_in_does_not_listen() {
    let mut desk = Desk::new(Page::Home, samples::waiting());
    let at = desk.place("main").center();
    desk.stage.hide();
    for (pressed, released) in [(true, false), (false, true)] {
        let asked = desk.frame(&Input {
            pointer: Some(at),
            pressed,
            held: pressed,
            released,
            ..Input::default()
        });
        assert!(asked.is_empty());
    }
}

#[test]
fn the_panel_grows_from_the_side_of_the_bar() {
    let mut desk = Desk::new(Page::Headsets, samples::waiting());
    let top = desk.look().panel.y;
    desk.model.page = Page::Pc;
    assert_eq!(desk.look().panel.y, top);
    desk.stage.anchor.under = true;
    let bottom = desk.look().panel.bottom();
    desk.model.page = Page::Headsets;
    let panel = desk.look().panel;
    assert_eq!(panel.bottom(), bottom);
    assert!(panel.y > top + 100.0);
}

#[test]
fn without_a_tray_it_is_a_window_that_closes_and_moves() {
    let mut desk = Desk::new(Page::Home, samples::waiting());
    assert!(desk.stage.place("close").is_none());
    desk.stage.windowed = Some("SnailXR".into());
    let words = desk.look().words();
    assert!(words.contains(&"SnailXR".to_owned()), "{words:?}");
    let press = |at: Point, pressed| Input {
        pointer: Some(at),
        pressed,
        held: pressed,
        released: !pressed,
        ..Input::default()
    };
    let close = desk.place("close").center();
    desk.frame(&press(close, true));
    assert!(desk.out(&press(close, false)).hide);
    let name = Point::new(close.x - 100.0, close.y);
    assert!(desk.out(&press(name, true)).grabbed);
    let main = desk.place("main").center();
    desk.frame(&press(name, false));
    assert!(!desk.out(&press(main, true)).grabbed, "a control is not");
}

#[test]
fn the_three_ssw_modes_are_chosen_and_shown() {
    let mut desk = Desk::new(Page::Home, samples::waiting());
    assert_eq!(desk.model.ssw(), Some(Ssw::Auto));
    assert_eq!(desk.click_at("ssw", 0.5), set("ssw_mode", "locked-half"));
    assert_eq!(desk.model.ssw(), Some(Ssw::Half), "shown at once");
    assert_eq!(desk.click_at("ssw", 0.1), set("ssw_mode", "off"));
    assert_eq!(desk.click_at("ssw", 0.9), set("ssw_mode", "auto"));
    assert!(desk.click_at("ssw", 0.9).is_empty(), "already chosen");
    let words = desk.look().words().join(" | ");
    assert!(words.contains("72 fps"), "{words}");
}

#[test]
fn every_option_asks_the_server_for_its_value() {
    let mut desk = Desk::new(Page::Video, samples::playing(70.0, 2.0));
    assert_eq!(desk.click_at("hz", 0.6), set("refresh_hz", "90"));
    assert_eq!(desk.click_at("codec", 0.375), set("codec", "hevc"));
    assert_eq!(desk.click_at("codec", 0.625), set("codec", "avc"));
    assert_eq!(desk.click_at("codec", 0.875), set("codec", "av1"));
    assert_eq!(desk.click("ten_bit_color"), set("ten_bit_color", "on"));
    let words = desk.look().words().join(" ");
    assert!(
        words.contains("Sin efecto") || words.contains("No effect"),
        "{words}"
    );
    assert_eq!(desk.click("ten_bit_color"), set("ten_bit_color", "off"));
    assert_eq!(
        desk.click_at("foveated_encoding", 0.5),
        set("foveated_encoding", "40")
    );
    assert_eq!(
        desk.click_at("foveated_encoding", 0.99),
        set("foveated_encoding", "80")
    );
    for page in [Page::Video, Page::Home] {
        desk.go(page);
        assert_eq!(desk.click("abr"), set("abr", "off"));
        assert_eq!(desk.click("abr"), set("abr", "on"));
        assert_eq!(desk.click_at("bitrate", 0.99), set("bitrate_mbps", "250"));
        let words = desk.look().words();
        assert!(words.contains(&"250 Mbps".to_owned()), "{words:?}");
        desk.click_at("bitrate", 0.3);
    }
    assert_eq!(desk.click("audio"), set("audio", "off"));
    assert_eq!(desk.click("mic"), set("mic", "on"));
    assert_eq!(desk.click("hand_tracking"), set("hand_tracking", "off"));
    assert_eq!(desk.click("hand_tracking"), set("hand_tracking", "on"));
    desk.go(Page::Pc);
    assert_eq!(desk.click("background"), [Action::SaveSettings]);
    assert!(!desk.model.background_on_close);
}

#[test]
fn until_the_settings_are_known_nothing_can_be_changed() {
    let mut desk = Desk::new(Page::Home, samples::playing(70.0, 2.0));
    desk.model.settings = None;
    desk.look();
    for name in ["audio", "mic", "hand_tracking", "abr"] {
        assert!(desk.click(name).is_empty(), "{name}");
    }
    assert!(desk.stage.place("ssw").is_none() && desk.stage.place("bitrate").is_none());
}

#[test]
fn the_look_is_chosen_and_follows_the_desktop_when_it_is_automatic() {
    let mut desk = Desk::new(Page::Pc, samples::waiting());
    desk.model.desktop_dark = false;
    let light = desk.look().inks;
    desk.model.desktop_dark = true;
    let dark = desk.look().inks;
    assert_ne!(light, dark);
    assert_eq!(desk.click_at("theme", 0.5), [Action::SaveSettings]);
    assert_eq!((desk.model.theme, desk.look().inks), (Theme::Light, light));
    desk.click_at("theme", 0.9);
    desk.model.desktop_dark = false;
    assert_eq!((desk.model.theme, desk.look().inks), (Theme::Dark, dark));
}

#[test]
fn a_rate_chosen_elsewhere_is_shown_too() {
    let mut desk = Desk::new(Page::Video, samples::playing(70.0, 2.0));
    desk.model.change("refresh_hz", "60");
    let words = desk.look().words();
    assert!(words.contains(&"60".to_owned()) && words.contains(&"120".to_owned()));
}

#[test]
fn without_settings_the_page_says_why_and_offers_nothing_else() {
    let mut desk = Desk::new(Page::Video, samples::status("stopped"));
    desk.model.settings = Some(Err("unknown request".into()));
    let words = desk.look().words().join(" ");
    assert!(words.contains("versión anterior"), "{words}");
    assert!(desk.stage.place("hz").is_none());
    desk.go(Page::Home);
    let words = desk.look().words().join(" ");
    assert!(words.contains("versión anterior"), "{words}");
    assert!(desk.stage.place("ssw").is_none());
}

#[test]
fn the_switch_for_starting_with_the_pc_asks_and_shows_the_answer() {
    let mut desk = Desk::new(Page::Pc, samples::playing(70.0, 2.0));
    assert_eq!(desk.click("autostart"), [Action::Autostart(true)]);
    // It shows the new position at once; the worker confirms in a moment.
    assert!(desk.model.autostart.as_ref().unwrap().enabled);
    assert_eq!(desk.click("autostart"), [Action::Autostart(false)]);
}

#[test]
fn starting_with_the_pc_is_not_offered_before_the_setup_or_over_a_foreign_file() {
    let mut desk = Desk::new(Page::Pc, samples::playing(70.0, 2.0));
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

#[test]
fn an_older_install_that_would_start_a_second_server_can_be_turned_off() {
    let mut desk = Desk::new(Page::Pc, samples::playing(70.0, 2.0));
    let mut status = samples::autostart(true);
    status.conflicts = vec!["snailxr.service".into()];
    desk.model.autostart = Some(status);
    desk.look();
    assert_eq!(desk.click("autostart-fix"), [Action::AutostartFix]);
}

#[test]
fn a_desktop_with_no_autostart_gets_the_line_to_copy() {
    use snail_hub_core::autostart::{ManualLine, Method};
    let mut desk = Desk::new(Page::Pc, samples::playing(70.0, 2.0));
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

#[test]
fn pc_page_with_stacked_cards_never_overflows_or_overlaps() {
    use snail_hub_core::autostart::{manual_lines, Compositor, Method};
    use snail_hub_core::preflight::Status;
    for language in Language::ALL {
        for manual_hyprland in [true, false] {
            let mut model = full(language, Theme::Auto, Page::Pc, samples::playing(70.0, 2.0));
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
                    std::path::Path::new("/home/test/.local/share/snailxr/current/bin/snailxr-hub"),
                );
            } else {
                status.conflicts = vec!["snailxr.service".into()];
            }
            model.autostart = Some(status);
            let mut stage = Stage::new().unwrap();
            let scene = still(
                &mut stage,
                &mut model,
                view(1.0, MOST, false),
                Instant::now(),
            );
            let what = format!("pc-stacked {language:?} manual={manual_hyprland}");
            check_texts(&mut stage, &scene, &what);
        }
    }
}

#[test]
fn forgetting_takes_two_clicks_on_the_same_button() {
    let mut desk = Desk::new(Page::Headsets, samples::playing(70.0, 2.0));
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
    desk.go(Page::Log);
    desk.go(Page::Headsets);
    assert!(desk.click(quest).is_empty());
}

#[test]
fn the_log_is_filtered_and_copied() {
    let mut desk = Desk::new(Page::Log, samples::playing(70.0, 2.0));
    let words = desk.look().words().join(" ");
    assert!(
        words.contains("22:18:04") && words.contains("snail-capture"),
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

#[test]
fn the_pc_page_changes_the_language_and_closes() {
    let mut desk = Desk::new(Page::Pc, samples::playing(70.0, 2.0));
    assert!(desk.click("language").is_empty());
    assert_eq!(desk.model.page, Page::Language);
    assert_eq!(desk.click("language-en"), [Action::SaveSettings]);
    assert_eq!(desk.model.language, Language::English);
    desk.click("back");
    assert_eq!(desk.model.page, Page::Pc);
    assert!(desk.look().words().contains(&"This PC".to_owned()));
    assert_eq!(desk.click("copy-report"), [Action::CopyReport]);
    let asked = desk.click("recheck");
    assert!(asked.contains(&Action::Recheck), "{asked:?}");
    assert_eq!(desk.click("quit"), [Action::QuitAndStop]);
    assert!(desk.model.leaving);
    assert!(desk.look().words().contains(&"Closing".to_owned()));
}

#[test]
fn every_language_is_in_the_list_by_its_own_name_and_can_be_chosen() {
    let mut desk = Desk::new(Page::Language, samples::playing(70.0, 2.0));
    desk.model.desktop_language = Language::German;
    let words = desk.look().words();
    for language in Language::ALL {
        let name = language.native_name().to_owned();
        assert!(words.contains(&name), "{name}");
    }
    assert!(desk.click("language-es").is_empty(), "already chosen");
    assert_eq!(desk.click("language-ja"), [Action::SaveSettings]);
    assert_eq!(desk.model.language, Language::Japanese);
    assert!(!desk.model.language_auto);
    assert_eq!(desk.click("language-auto"), [Action::SaveSettings]);
    assert_eq!(desk.model.language, Language::German);
    assert!(desk.model.language_auto);
    desk.key(Key::Escape);
    assert_eq!(desk.model.page, Page::Pc);
}

#[test]
fn the_list_opens_with_the_chosen_language_in_sight() {
    let mut desk = Desk::new(Page::Pc, samples::playing(70.0, 2.0));
    desk.model.language = Language::ChineseTraditional;
    desk.click("language");
    let panel = desk.look().panel;
    let place = desk.place("language-zh-Hant");
    assert!(
        place.y > panel.y && place.bottom() < panel.bottom(),
        "{place:?} in {panel:?}"
    );
}

#[test]
fn the_missing_permission_offers_the_command_and_the_script_to_read() {
    let missing = snail_hub_core::daemon::DaemonStatus {
        headset: None,
        ..samples::degraded()
    };
    let mut desk = Desk::new(Page::Home, missing.clone());
    let words = desk.look().words().join(" ");
    assert!(
        words.contains("sha256sum") && words.contains("bash"),
        "{words}"
    );
    assert_eq!(desk.click("copy-command"), [Action::CopyCommand]);
    desk.click("read-script");
    assert_eq!(
        (desk.model.page, desk.model.reading_script),
        (Page::Home, true)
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
    let mut paired = Desk::new(Page::Home, samples::degraded());
    let words = paired.look().words().join(" ");
    assert!(words.contains("Quest 3"), "{words}");
}

#[test]
fn the_code_is_four_digits_and_never_a_text_in_the_log() {
    let mut desk = Desk::new(Page::Home, samples::pairing());
    let scene = desk.look();
    let digits: Vec<String> = scene.words().into_iter().filter(|w| w.len() == 1).collect();
    assert_eq!(digits.concat(), "4821");
    assert!(!desk.model.log_text().contains("4821"));
}

/// Every text of every page: readable, whole and on nothing else.
fn pages_are_clean(view: View, windowed: bool) {
    for language in Language::ALL {
        for page in Page::ALL {
            let mut stage = Stage::new().unwrap();
            stage.windowed = windowed.then(|| "SnailXR Server".to_owned());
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
                let what = format!("{view:?} {language:?} {page:?} {}", status.state);
                let mut model = full(language, Theme::Auto, page, status);
                let scene = still(&mut stage, &mut model, view, Instant::now());
                check_texts(&mut stage, &scene, &what);
            }
        }
    }
}

#[test]
fn every_page_is_clean_at_the_usual_size() {
    pages_are_clean(view(1.0, MOST, false), false);
}

#[test]
fn every_page_is_clean_in_a_window_of_its_own() {
    pages_are_clean(view(1.0, MOST, false), true);
    pages_are_clean(view(1.0, MOST, true), true);
}

#[test]
fn every_page_is_clean_on_dense_and_on_low_monitors() {
    pages_are_clean(view(1.25, 600.0, false), false);
    pages_are_clean(view(2.0, 420.0, false), false);
}

#[test]
fn every_page_is_clean_in_a_window_the_desktop_chose() {
    // A tiling desktop gives what it has.
    for (width, height) in [(330, 500), (1200, 900)] {
        let view = View {
            width,
            height,
            factor: 1.0,
            plain: false,
        };
        pages_are_clean(view, true);
    }
}

#[test]
fn a_still_panel_asks_for_no_more_frames() {
    for page in Page::ALL {
        let mut desk = Desk::new(page, samples::playing(70.0, 2.0));
        desk.stage.forget();
        desk.stage.show();
        let rest = (0..400).find_map(|_| {
            let out = desk.out(&Input::default());
            (!out.moving).then_some(out.scene)
        });
        let rest = rest.expect("it never rests");
        assert_eq!(desk.out(&Input::default()).scene, rest, "still means equal");
    }
}

#[test]
fn setup_steps_and_idle_degraded_fit_without_overlap() {
    let idle_degraded = snail_hub_core::daemon::DaemonStatus {
        headset: None,
        ..samples::degraded()
    };
    for language in Language::ALL {
        for setup in [
            crate::model::Setup::Missing,
            crate::model::Setup::Failed("cannot load: libva.so.2".into()),
        ] {
            let mut model = Model::new(language, Theme::Auto, true);
            model.setup = setup;
            let mut stage = Stage::new().unwrap();
            let scene = still(
                &mut stage,
                &mut model,
                view(1.0, MOST, false),
                Instant::now(),
            );
            check_texts(&mut stage, &scene, "setup");
        }
        for status in [samples::waiting(), idle_degraded.clone()] {
            let mut model = full(language, Theme::Auto, Page::Home, status);
            model.paired = Some(Ok(Vec::new()));
            let mut stage = Stage::new().unwrap();
            let scene = still(
                &mut stage,
                &mut model,
                view(1.0, MOST, false),
                Instant::now(),
            );
            check_texts(&mut stage, &scene, "permits");
        }
    }
}

#[test]
fn the_obs_plugin_is_installed_with_one_button_and_removed_with_another() {
    let mut desk = Desk::new(Page::Pc, samples::playing(70.0, 2.0));
    desk.model.obs = Some(samples::obs(false));
    desk.look();
    assert_eq!(desk.click("obs-install"), [Action::ObsPlugin(true)]);
    desk.model.obs = Some(samples::obs(true));
    desk.look();
    assert!(desk.stage.place("obs-install").is_none());
    assert_eq!(desk.click("obs-remove"), [Action::ObsPlugin(false)]);
}

#[test]
fn the_obs_plugin_is_not_offered_without_obs_or_without_a_plugin() {
    let mut desk = Desk::new(Page::Pc, samples::playing(70.0, 2.0));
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

#[test]
fn an_older_obs_plugin_offers_an_update() {
    let mut desk = Desk::new(Page::Pc, samples::playing(70.0, 2.0));
    let mut status = samples::obs(true);
    status.native.current = false;
    desk.model.obs = Some(status);
    desk.look();
    assert_eq!(desk.click("obs-install"), [Action::ObsPlugin(true)]);
}

#[test]
fn obs_plugin_card_shows_mirror_toggle_and_missing_bridge_notice() {
    use snail_hub_core::server_link::{Apply, Setting};

    for language in [Language::English, Language::Spanish] {
        let mut desk = Desk::new(Page::Pc, samples::playing(70.0, 2.0));
        desk.model.language = language;
        desk.model.obs = Some(samples::obs(true));
        desk.model
            .settings
            .as_mut()
            .unwrap()
            .as_mut()
            .unwrap()
            .list
            .push(Setting {
                name: "mirror".into(),
                value: "off".into(),
                apply: Apply::Live,
            });
        desk.look();
        desk.reach("mirror");
        let scene = desk.look();
        check_texts(&mut desk.stage, &scene, "obs-card-with-mirror");
        let joined = scene.words().join(" ");
        assert!(
            joined.contains("snail-spout-bridge") && joined.contains("snail-spout-helper.exe"),
            "missing bridge notice ({language:?}): {joined}"
        );
        assert_eq!(desk.click("mirror"), set("mirror", "on"));
        assert_eq!(desk.click("mirror"), set("mirror", "off"));

        // Stale/broken Spout camera units without a bridge must offer Update/Repair.
        let mut broken = samples::obs(true);
        broken.camera.systemd = true;
        broken.camera.broken = true;
        desk.model.obs = Some(broken);
        desk.look();
        assert_eq!(desk.click("obs-install"), [Action::ObsPlugin(true)]);
    }
}

#[test]
fn roblox_vr_card_guides_install_update_launch_and_remove() {
    use snail_hub_core::roblox_vr::SetupStage;

    for language in [Language::Spanish, Language::English] {
        // 1. Not installed (even without Sober!) -> single 1-click Install button.
        let mut fresh = samples::roblox(false);
        fresh.sober_installed = false;
        fresh.sober_apks_found = false;
        let mut desk = Desk::new(Page::Pc, samples::waiting());
        desk.model.language = language;
        desk.model.roblox = Some(fresh);
        desk.look();
        desk.reach("roblox-setup");
        let scene = desk.look();
        check_texts(&mut desk.stage, &scene, "roblox-card-install");
        assert_eq!(desk.click("roblox-setup"), [Action::SetupRobloxVr]);

        // 2. While setup is running -> disabled progress button.
        desk.model.roblox_busy = true;
        desk.model.roblox_stage = Some(SetupStage::PreparingRoblox);
        desk.look();
        desk.reach("roblox-setup");
        let scene = desk.look();
        check_texts(&mut desk.stage, &scene, "roblox-card-installing");
        assert!(desk.click("roblox-setup").is_empty());
        desk.model.roblox_busy = false;
        desk.model.roblox_stage = None;

        // 3. Ready -> Launch + Remove buttons.
        desk.model.roblox = Some(samples::roblox(true));
        desk.look();
        desk.reach("roblox-launch");
        let scene = desk.look();
        check_texts(&mut desk.stage, &scene, "roblox-card-ready");
        assert_eq!(desk.click("roblox-launch"), [Action::LaunchRobloxVr]);
        desk.reach("roblox-remove");
        assert_eq!(desk.click("roblox-remove"), [Action::UninstallRobloxVr]);

        // 4. Ready with bridge update waiting -> Update + Launch side by side.
        let mut outdated = samples::roblox(true);
        outdated.bridge_stale = true;
        desk.model.roblox = Some(outdated);
        desk.look();
        desk.reach("roblox-setup");
        let scene = desk.look();
        check_texts(&mut desk.stage, &scene, "roblox-card-update");
        assert_eq!(desk.click("roblox-setup"), [Action::SetupRobloxVr]);
        assert_eq!(desk.click("roblox-launch"), [Action::LaunchRobloxVr]);
    }
}

#[test]
fn usb_ready_offers_one_click_connect_button() {
    use snail_hub_core::usb::{UsbInfo, UsbState};

    let usb_ready = UsbInfo {
        state: UsbState::Ready,
        model: Some("Quest 3".into()),
        speed_mbps: Some(5_000),
    };
    let mut waiting = samples::waiting();
    waiting.usb = Some(usb_ready.clone());

    for language in [Language::Spanish, Language::English] {
        let mut desk = Desk::new(Page::Home, waiting.clone());
        desk.model.language = language;
        let scene = desk.look();
        check_texts(&mut desk.stage, &scene, "usb ready home");
        assert_eq!(desk.click("usb-connect"), [Action::ConnectUsb]);

        // While connecting, the button stays visible but disabled.
        desk.model.usb_busy = true;
        desk.look();
        assert!(desk.click("usb-connect").is_empty());
        desk.model.usb_busy = false;
    }

    // Hidden when USB is not ready (unauthorized, no adb, absent) or headset is already connected.
    for state in [UsbState::Unauthorized, UsbState::NoAdb] {
        let mut status = samples::waiting();
        status.usb = Some(UsbInfo {
            state,
            model: Some("Quest 3".into()),
            speed_mbps: Some(5_000),
        });
        let desk = Desk::new(Page::Home, status);
        assert!(desk.stage.place("usb-connect").is_none());
    }
    let mut playing = samples::playing(70.0, 2.0);
    playing.usb = Some(usb_ready);
    let desk = Desk::new(Page::Home, playing);
    assert!(desk.stage.place("usb-connect").is_none());
}

#[test]
fn performance_details_disclosure_expands_cleanly_in_both_languages() {
    for language in [Language::English, Language::Spanish] {
        let mut desk = Desk::new(Page::Home, samples::playing(70.0, 2.0));
        desk.model.language = language;
        let collapsed = desk.look();
        check_texts(&mut desk.stage, &collapsed, "perf-collapsed");
        assert!(!desk.model.show_perf_details);

        desk.click("perf-details");
        assert!(desk.model.show_perf_details);
        let expanded = desk.look();
        check_texts(&mut desk.stage, &expanded, "perf-expanded");

        let joined = expanded
            .items
            .iter()
            .filter_map(|item| match item {
                crate::scene::Item::Text(t) => t.run.words(),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(" ");
        assert!(joined.contains("Vulkan"), "{joined}");
        assert!(joined.contains("Wi-Fi"), "{joined}");
        assert!(joined.contains("Quest"), "{joined}");
        assert!(joined.contains("61.4 / 65 Mbps"), "{joined}");
        assert!(joined.contains("1600 × 1792"), "{joined}");
        assert!(joined.contains("84%"), "{joined}");

        desk.click("perf-details");
        assert!(!desk.model.show_perf_details);
    }
}

#[test]
fn capture_method_indicators_render_cleanly_for_kms_and_portal_in_both_languages() {
    use snail_hub_core::daemon::DesktopInfo;
    use snail_hub_core::server_link::CaptureMethod;

    let cases = [
        (
            CaptureMethod::Kms,
            Language::English,
            "KMS (zero-overhead)",
            "Capture",
        ),
        (
            CaptureMethod::Kms,
            Language::Spanish,
            "KMS (sin sobrecarga)",
            "Captura",
        ),
        (
            CaptureMethod::PortalPipeWire,
            Language::English,
            "Portal PipeWire (no root)",
            "Capture",
        ),
        (
            CaptureMethod::PortalPipeWire,
            Language::Spanish,
            "Portal PipeWire (sin root)",
            "Captura",
        ),
    ];

    for (method, language, expected_val, expected_label) in cases {
        let mut status = samples::playing(70.0, 2.0);
        status.desktop = Some(DesktopInfo {
            active: true,
            output: Some(if method == CaptureMethod::PortalPipeWire {
                "PipeWire-42".into()
            } else {
                "DP-1".into()
            }),
            outputs: vec!["DP-1".into()],
            capture_method: Some(method),
        });
        if let Some(video) = status.video.as_mut() {
            video.capture_method = Some(method);
        }

        // Verify on Home page inside expanded telemetry details.
        let mut home = Desk::new(Page::Home, status.clone());
        home.model.language = language;
        home.click("perf-details");
        let expanded = home.look();
        check_texts(&mut home.stage, &expanded, "capture-home");
        let home_words = expanded.words().join(" ");
        assert!(
            home_words.contains(expected_label) && home_words.contains(expected_val),
            "Home ({language:?}, {method:?}) missing indicator: {home_words}"
        );

        // Verify on This PC page after expanding the checks & PC info bar.
        let mut pc = Desk::new(Page::Pc, status);
        pc.model.language = language;
        pc.click("pc-checks-more");
        assert!(pc.model.show_pc_checks);
        let pc_scene = pc.look();
        check_texts(&mut pc.stage, &pc_scene, "capture-pc");
        let pc_words = pc_scene.words().join(" ");
        assert!(
            pc_words.contains(expected_label) && pc_words.contains(expected_val),
            "Pc ({language:?}, {method:?}) missing indicator: {pc_words}"
        );
    }
}

#[test]
fn pc_checks_and_info_collapse_behind_show_more_bar() {
    for language in [Language::Spanish, Language::English] {
        let mut desk = Desk::new(Page::Pc, samples::playing(70.0, 2.0));
        desk.model.language = language;
        desk.model.roblox = Some(samples::roblox(true));
        // Make every check healthy so there is no warning/admin card above it.
        if let Some(report) = desk.model.report.as_mut() {
            for check in &mut report.checks {
                check.status = Status::Ok;
            }
        }
        assert!(!desk.model.show_pc_checks);
        let collapsed = desk.look();
        check_texts(&mut desk.stage, &collapsed, "pc-checks-collapsed");
        let collapsed_words = collapsed.words().join(" ");
        let show_more = match language {
            Language::Spanish => "Ver más",
            _ => "Show more",
        };
        assert!(collapsed_words.contains(show_more), "{collapsed_words}");
        // Roblox VR should now sit right in the first viewport instead of ~600px lower.
        let collapsed_roblox_y = desk.place("roblox-launch").y;
        assert!(
            collapsed_roblox_y < 800.0,
            "Roblox VR should sit near the top when checks are collapsed: y={collapsed_roblox_y}"
        );

        desk.click("pc-checks-more");
        assert!(desk.model.show_pc_checks);
        let expanded = desk.look();
        check_texts(&mut desk.stage, &expanded, "pc-checks-expanded");
        let expanded_words = expanded.words().join(" ");
        let show_less = match language {
            Language::Spanish => "Ver menos",
            _ => "Show less",
        };
        assert!(expanded_words.contains(show_less), "{expanded_words}");
        assert!(expanded_words.contains("DP-1"), "{expanded_words}");
        let expanded_roblox_y = desk.place("roblox-launch").y;
        assert!(
            expanded_roblox_y > collapsed_roblox_y + 300.0,
            "expanding checks and info should reveal significant hidden content: collapsed={collapsed_roblox_y}, expanded={expanded_roblox_y}"
        );

        desk.click("pc-checks-more");
        assert!(!desk.model.show_pc_checks);
    }
}

/// Stops the test at the first text that does not fit; with `SNAIL_LIST_TEXTS` set it only prints
/// them, to see at once those of every language.
fn check_or_list(good: bool, what: impl Fn() -> String) {
    if !good && std::env::var_os("SNAIL_LIST_TEXTS").is_some() {
        println!("TEXT {}", what());
    } else {
        assert!(good, "{}", what());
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
        let whole =
            !words.ends_with('…') || words.contains("repar") || crate::lang::ends_a_text(words);
        check_or_list(whole, || format!("{what}: {words}"));
        let panel = scene.panel;
        check_or_list(
            ink.x >= panel.x + 14.0 && ink.right() <= panel.right() - 14.0,
            || format!("{what}: «{words}» leaves the panel: {ink:?}"),
        );
        for (other, at) in &seen {
            check_or_list(ink.intersect(*at).is_empty(), || {
                format!("{what}: «{words}» on «{other}»")
            });
        }
        seen.push((words.to_owned(), ink));
    }
}
